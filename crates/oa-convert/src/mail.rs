//! One communication graph for e-mail, whatever file it came in: a single `.eml`, an
//! Outlook `.msg` or an mbox archive. Each message becomes an `Email` node; the people
//! in its `From`, `To` and `Cc` headers become `Person` nodes linked by `SENT`,
//! `SENT_TO` and `CC`; `In-Reply-To` links replies with `REPLIES_TO`; each attachment
//! becomes a `Document` node linked by `HAS_ATTACHMENT` and is handed back with its
//! bytes, so the caller can read it like a file of its own.
//!
//! Every fact cites the header it comes from: the line that header starts on (a folded
//! header points at its first line) and the header as the quote.

use tracing::info;

use crate::eml::{decode_header_words, Attached};
use crate::graph::{clip_chars, Graph};
use crate::Locator;

/// An attachment of a message, with the key of its `Document` node.
#[derive(Debug, Clone)]
pub struct Attachment {
    /// File name, without any folder part.
    pub name: String,
    /// MIME type the message declared (`text/csv`, `message/rfc822`).
    pub mime: String,
    /// Decoded bytes; `None` when they could not be read (a warning says why).
    pub data: Option<Vec<u8>>,
    /// Key of the attachment's `Document` node in [`MailGraph::graph`].
    pub node: String,
}

/// Messages read into a graph, plus their attachments.
#[derive(Debug, Clone, Default)]
pub struct MailGraph {
    pub graph: Graph,
    pub attachments: Vec<Attachment>,
    /// The subject of a single message.
    pub title: Option<String>,
}

/// One address header (`From`, `To`, `Cc`) as written.
#[derive(Debug, Clone)]
pub(crate) struct Field {
    /// Line the header starts on, when the message is text.
    pub(crate) line: Option<u32>,
    /// The header, unfolded and decoded: `To: Bob Lee <bob@x.io>`.
    pub(crate) quote: String,
    pub(crate) people: Vec<(String, Option<String>)>,
}

impl Field {
    pub(crate) fn new(name: &str, raw: &str, line: Option<u32>) -> Self {
        Field {
            line,
            quote: format!("{name}: {}", decode_header_words(raw).trim()),
            people: parse_addresses(raw),
        }
    }
}

/// What the graph needs from one message.
#[derive(Debug, Clone, Default)]
pub(crate) struct Envelope {
    /// Line the message starts on in its file.
    pub(crate) line: Option<u32>,
    pub(crate) subject: Option<String>,
    pub(crate) subject_line: Option<u32>,
    pub(crate) date: Option<String>,
    pub(crate) message_id: Option<String>,
    pub(crate) in_reply_to: Option<String>,
    pub(crate) from: Vec<Field>,
    pub(crate) to: Vec<Field>,
    pub(crate) cc: Vec<Field>,
    pub(crate) body: Option<String>,
    pub(crate) attachments: Vec<Attached>,
    pub(crate) warnings: Vec<String>,
}

pub(crate) fn clean_msg_id(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_string()
}

/// The envelope of an RFC 822 message whose first line is `first_line` of its file.
pub(crate) fn envelope(data: &[u8], first_line: u32) -> crate::Result<Envelope> {
    let p = crate::eml::parse(data, first_line)?;
    let fields = |name: &str| -> Vec<Field> {
        p.headers
            .iter()
            .filter(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| Field::new(name, &h.value, Some(h.line)))
            .collect()
    };
    let subject = p.header("subject");
    Ok(Envelope {
        line: Some(first_line),
        subject: subject
            .map(|h| decode_header_words(&h.value).trim().to_string())
            .filter(|s| !s.is_empty()),
        subject_line: subject.map(|h| h.line),
        date: p
            .header("date")
            .map(|h| h.value.trim().to_string())
            .filter(|d| !d.is_empty()),
        message_id: p
            .header("message-id")
            .map(|h| clean_msg_id(&h.value))
            .filter(|s| !s.is_empty()),
        in_reply_to: p
            .header("in-reply-to")
            .map(|h| h.value.clone())
            .or_else(|| {
                p.header("references")
                    .and_then(|h| h.value.split_whitespace().last().map(str::to_string))
            })
            .map(|v| clean_msg_id(&v))
            .filter(|s| !s.is_empty()),
        from: fields("From"),
        to: fields("To"),
        cc: fields("Cc"),
        body: p.body,
        attachments: p.attachments,
        warnings: p.warnings,
    })
}

/// Parses a comma-separated RFC 5322 address list into `(display_name, Option<email>)` pairs.
pub(crate) fn parse_addresses(raw: &str) -> Vec<(String, Option<String>)> {
    let decoded = decode_header_words(raw);
    let mut parts = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut angle = 0usize;
    for c in decoded.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                cur.push(c);
            }
            '<' if !quoted => {
                angle += 1;
                cur.push(c);
            }
            '>' if !quoted => {
                angle = angle.saturating_sub(1);
                cur.push(c);
            }
            ',' | ';' if !quoted && angle == 0 => {
                parts.push(std::mem::take(&mut cur));
            }
            _ => cur.push(c),
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }

    let mut out = Vec::new();
    for p in parts {
        let s = p.trim();
        if s.is_empty() {
            continue;
        }
        if let (Some(l), Some(r)) = (s.find('<'), s.rfind('>')) {
            if r > l {
                let email = s[l + 1..r].trim().to_string();
                let name = s[..l].trim().trim_matches('"').trim().to_string();
                let display = if name.is_empty() { email.clone() } else { name };
                if !display.is_empty() {
                    out.push((display, email.contains('@').then_some(email)));
                }
                continue;
            }
        }
        let email = s.contains('@').then(|| s.to_string());
        out.push((s.trim_matches('"').to_string(), email));
    }
    out
}

/// The quote for one person of an address header: the whole header when it is short
/// enough to keep, else the header name with that person alone.
fn person_quote(f: &Field, name: &str, email: Option<&str>) -> String {
    if f.quote.chars().count() <= 300 {
        return f.quote.clone();
    }
    let head = f.quote.split(':').next().unwrap_or("To");
    match email {
        Some(e) if e != name => format!("{head}: {name} <{e}>"),
        Some(e) => format!("{head}: {e}"),
        None => format!("{head}: {name}"),
    }
}

/// Builds the graph of `messages`. `prefix_warnings` names each message's line in its
/// warnings (an mbox holds many).
pub(crate) fn build(messages: Vec<Envelope>, prefix_warnings: bool) -> MailGraph {
    let mut g = Graph::default();
    let mut attachments: Vec<Attachment> = Vec::new();
    let mut by_msg_id: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut replies: Vec<(String, String, Locator, String)> = Vec::new();
    let section = |s: &str| Some(s.to_string());
    let title = match messages.as_slice() {
        [one] => one.subject.clone(),
        _ => None,
    };

    for (i, m) in messages.into_iter().enumerate() {
        let at = |line: Option<u32>, sec: &str| Locator {
            line,
            section: section(sec),
            timestamp: m.date.clone(),
            ..Locator::default()
        };
        let subject = m.subject.clone().unwrap_or_else(|| match m.line {
            Some(l) => format!("Email at line {l}"),
            None => "Email".to_string(),
        });
        let key = format!(
            "email:{}",
            m.message_id
                .clone()
                .unwrap_or_else(|| format!("msg-{i}@L{}", m.line.unwrap_or(0)))
        );
        let email_at = at(m.subject_line.or(m.line), "headers");
        let quote = format!("Subject: {}", clip_chars(&subject, 180));
        let ek = g.node(key, "Email", &subject, &email_at, &quote);
        if let Some(d) = &m.date {
            g.prop(&ek, "date", d.as_str());
        }
        if let Some(mid) = &m.message_id {
            g.prop(&ek, "message_id", mid.as_str());
            by_msg_id.insert(mid.clone(), ek.clone());
        }
        if let Some(b) = m.body.as_deref().map(str::trim).filter(|b| !b.is_empty()) {
            g.prop(&ek, "snippet", clip_chars(b, 300));
        }

        for (kind, fields) in [("SENT", &m.from), ("SENT_TO", &m.to), ("CC", &m.cc)] {
            for f in fields {
                let fat = at(f.line, "headers");
                for (name, email) in &f.people {
                    let q = person_quote(f, name, email.as_deref());
                    let pk = match email {
                        Some(em) => {
                            let low = em.to_ascii_lowercase();
                            let pk = g.node(format!("person:{low}"), "Person", name, &fat, &q);
                            g.prop(&pk, "email", em.as_str());
                            pk
                        }
                        None => g.node(
                            format!("person:{}", name.to_ascii_lowercase()),
                            "Person",
                            name,
                            &fat,
                            &q,
                        ),
                    };
                    if kind == "SENT" {
                        g.edge(kind, &pk, &ek, &fat, &q);
                    } else {
                        g.edge(kind, &ek, &pk, &fat, &q);
                    }
                }
            }
        }

        for a in m.attachments {
            let aat = at(a.line.or(m.line), "attachments");
            let q = format!("Attachment: {}", a.name);
            let dk = g.node(
                format!("attachment:{i}:{}", a.name.to_ascii_lowercase()),
                "Document",
                &a.name,
                &aat,
                &q,
            );
            g.prop(&dk, "media_type", a.mime.as_str());
            if let Some(d) = &a.data {
                g.prop(&dk, "bytes", d.len() as u64);
            }
            g.edge("HAS_ATTACHMENT", &ek, &dk, &aat, &q);
            attachments.push(Attachment {
                name: a.name,
                mime: a.mime,
                data: a.data,
                node: dk,
            });
        }
        for w in m.warnings {
            g.warnings.push(match (prefix_warnings, m.line) {
                (true, Some(l)) => format!("message at line {l}: {w}"),
                _ => w,
            });
        }
        if let Some(parent) = m.in_reply_to {
            replies.push((ek, parent, email_at, quote));
        }
    }

    for (ek, parent_id, at, quote) in replies {
        if let Some(parent) = by_msg_id.get(&parent_id) {
            g.edge("REPLIES_TO", &ek, parent, &at, &quote);
        }
    }
    MailGraph {
        graph: g,
        attachments,
        title,
    }
}

fn log(format: &str, m: &MailGraph, messages: usize) {
    info!(
        format,
        messages,
        nodes = m.graph.nodes.len(),
        edges = m.graph.edges.len(),
        attachments = m.attachments.len(),
        warnings = m.graph.warnings.len(),
        "mail graph read"
    );
}

/// Reads one RFC 822 message (`.eml`).
pub fn eml(data: &[u8]) -> crate::Result<MailGraph> {
    let env = envelope(data, 1)?;
    let m = build(vec![env], false);
    log("eml", &m, 1);
    Ok(m)
}

/// Reads one Outlook message (`.msg`). Its people cite the `headers` section, since the
/// file has no lines.
pub fn msg(data: &[u8]) -> crate::Result<MailGraph> {
    let env = crate::msg::envelope(data)?;
    let m = build(vec![env], false);
    log("msg", &m, 1);
    Ok(m)
}

/// Reads every message of an mbox archive.
pub fn mbox(text: &str) -> crate::Result<MailGraph> {
    let envs = crate::mbox::envelopes(text);
    if envs.is_empty() {
        return Err(crate::Error::Empty("mbox"));
    }
    let n = envs.len();
    let m = build(envs, true);
    log("mbox", &m, n);
    Ok(m)
}
