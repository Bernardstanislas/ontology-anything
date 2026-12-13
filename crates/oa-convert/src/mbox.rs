//! MBOX mailbox archives (`.mbox`, Gmail Takeout / Thunderbird / Apple Mail): splits
//! RFC 4155 `From ` message boundaries and builds a deterministic communication [`Graph`]
//! of `Person`, `Email` and attachment `Document` nodes with `SENT`, `SENT_TO`, `CC`,
//! `REPLIES_TO` (via `In-Reply-To` / `Message-ID`) and `HAS_ATTACHMENT` relations.

use std::collections::HashMap;
use tracing::info;

use crate::graph::{clip_chars, Graph};
use crate::structured::Extracted;
use crate::Locator;

/// True when the text opens with an mbox `From <sender> <date>` envelope line followed
/// by RFC 822 headers.
pub(crate) fn sniff_mbox(head: &str) -> bool {
    let mut lines = head.lines();
    let Some(first) = lines.next() else {
        return false;
    };
    if !is_from_separator(first) {
        return false;
    }
    let mut header_hits = 0usize;
    for l in lines.take(25) {
        let t = l.trim();
        if t.is_empty() {
            break;
        }
        let low = t.to_ascii_lowercase();
        if low.starts_with("from:")
            || low.starts_with("to:")
            || low.starts_with("subject:")
            || low.starts_with("date:")
            || low.starts_with("message-id:")
            || low.starts_with("received:")
        {
            header_hits += 1;
        }
    }
    header_hits >= 2
}

fn is_from_separator(line: &str) -> bool {
    let l = line.trim_end_matches('\r');
    let Some(rest) = l.strip_prefix("From ") else {
        return false;
    };
    // Must have at least `<sender> <timestamp...>` (e.g. `From alice@x.io Mon Dec 14 09:00:00 2026`).
    let mut parts = rest.split_whitespace();
    let Some(sender) = parts.next() else {
        return false;
    };
    let rest_count = parts.count();
    !sender.is_empty() && !sender.ends_with(':') && rest_count >= 3
}

/// Parses a comma-separated RFC 5322 address list into `(display_name, Option<email>)` pairs.
fn parse_addresses(raw: &str) -> Vec<(String, Option<String>)> {
    let decoded = crate::eml::decode_header_words(raw);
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
            ',' if !quoted && angle == 0 => {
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

fn clean_msg_id(raw: &str) -> String {
    raw.trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim()
        .to_string()
}

struct ParsedMail {
    line: u32,
    subject: String,
    date: Option<String>,
    message_id: Option<String>,
    in_reply_to: Option<String>,
    from: Vec<(String, Option<String>)>,
    to: Vec<(String, Option<String>)>,
    cc: Vec<(String, Option<String>)>,
    snippet: String,
    attachments: Vec<String>,
}

fn parse_one_message(raw: &str, start_line: u32) -> Option<ParsedMail> {
    // Parse raw headers directly for Message-ID / In-Reply-To / References, and let
    // `eml::convert` decode MIME body + attachments cleanly.
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in raw.lines() {
        let l = line.trim_end_matches('\r');
        if l.is_empty() {
            break;
        }
        if l.starts_with([' ', '\t']) {
            if let Some((_, v)) = headers.last_mut() {
                v.push(' ');
                v.push_str(l.trim());
            }
        } else if let Some((k, v)) = l.split_once(':') {
            headers.push((k.trim().to_ascii_lowercase(), v.trim().to_string()));
        }
    }
    if headers.is_empty() {
        return None;
    }
    let hdr = |name: &str| {
        headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    };
    let subject = hdr("subject")
        .map(crate::eml::decode_header_words)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| format!("Email at line {start_line}"));
    let date = hdr("date").map(|s| s.trim().to_string());
    let message_id = hdr("message-id")
        .map(clean_msg_id)
        .filter(|s| !s.is_empty());
    let in_reply_to = hdr("in-reply-to")
        .or_else(|| hdr("references").and_then(|r| r.split_whitespace().last()))
        .map(clean_msg_id)
        .filter(|s| !s.is_empty());
    let from = hdr("from").map(parse_addresses).unwrap_or_default();
    let to = hdr("to").map(parse_addresses).unwrap_or_default();
    let cc = hdr("cc").map(parse_addresses).unwrap_or_default();

    let (snippet, attachments) = match crate::eml::convert(raw.as_bytes()) {
        Ok(doc) => {
            let body = doc
                .segments
                .iter()
                .find(|s| s.role == crate::Role::Body)
                .and_then(|s| s.as_text())
                .unwrap_or("")
                .trim();
            let atts: Vec<String> = doc
                .segments
                .iter()
                .find(|s| s.role == crate::Role::Attachments)
                .and_then(|s| s.as_text())
                .and_then(|t| t.strip_prefix("Attachments:"))
                .map(|s| {
                    s.split(',')
                        .map(|a| a.trim().to_string())
                        .filter(|a| !a.is_empty())
                        .collect()
                })
                .unwrap_or_default();
            (clip_chars(body, 300), atts)
        }
        Err(_) => (String::new(), Vec::new()),
    };

    Some(ParsedMail {
        line: start_line,
        subject,
        date,
        message_id,
        in_reply_to,
        from,
        to,
        cc,
        snippet,
        attachments,
    })
}

pub(crate) fn convert(text: &str) -> crate::Result<Extracted> {
    let mut raw_messages: Vec<(u32, String)> = Vec::new();
    let mut cur_line = 1u32;
    let mut cur_buf = String::new();
    let mut in_msg = false;

    for (idx, line) in text.lines().enumerate() {
        let ln = idx as u32 + 1;
        if is_from_separator(line) {
            if in_msg && !cur_buf.trim().is_empty() {
                raw_messages.push((cur_line, std::mem::take(&mut cur_buf)));
            }
            in_msg = true;
            cur_line = ln + 1;
            continue;
        }
        if in_msg {
            // Unescape `>From ` mboxrd/mboxo quoting.
            if let Some(rest) = line.strip_prefix(">From ") {
                cur_buf.push_str("From ");
                cur_buf.push_str(rest);
            } else {
                cur_buf.push_str(line);
            }
            cur_buf.push('\n');
        }
    }
    if in_msg && !cur_buf.trim().is_empty() {
        raw_messages.push((cur_line, cur_buf));
    }

    let mails: Vec<ParsedMail> = raw_messages
        .iter()
        .filter_map(|(ln, raw)| parse_one_message(raw, *ln))
        .collect();
    if mails.is_empty() {
        return Err(crate::Error::Empty("mbox"));
    }

    let mut g = Graph::default();
    let mut by_msg_id: HashMap<String, String> = HashMap::new();
    let mut by_email: HashMap<String, String> = HashMap::new();
    let mut mail_keys: Vec<(String, Option<String>, Locator, String)> = Vec::new();

    for (i, m) in mails.iter().enumerate() {
        let at = Locator {
            line: Some(m.line),
            timestamp: m.date.clone(),
            ..Locator::default()
        };
        let key = format!(
            "email:{}",
            m.message_id
                .clone()
                .unwrap_or_else(|| format!("msg-{i}@L{}", m.line))
        );
        let quote = format!("Subject: {}", clip_chars(&m.subject, 180));
        let ek = g.node(key, "Email", &m.subject, &at, &quote);
        if let Some(d) = &m.date {
            g.prop(&ek, "date", d.as_str());
        }
        if let Some(mid) = &m.message_id {
            g.prop(&ek, "message_id", mid.as_str());
            by_msg_id.insert(mid.clone(), ek.clone());
        }
        if !m.snippet.is_empty() {
            g.prop(&ek, "snippet", m.snippet.as_str());
        }

        let mut add_person = |g: &mut Graph, name: &str, email: Option<&str>| -> String {
            if let Some(em) = email {
                let em_low = em.to_ascii_lowercase();
                if let Some(existing) = by_email.get(&em_low) {
                    return existing.clone();
                }
                let pk = g.node(
                    format!("person:{em_low}"),
                    "Person",
                    name,
                    &at,
                    &format!("{name} <{em}>"),
                );
                g.prop(&pk, "email", em);
                by_email.insert(em_low, pk.clone());
                pk
            } else {
                g.node(
                    format!("person:{}", name.to_ascii_lowercase()),
                    "Person",
                    name,
                    &at,
                    name,
                )
            }
        };

        for (name, email) in &m.from {
            let pk = add_person(&mut g, name, email.as_deref());
            g.edge("SENT", &pk, &ek, &at, &quote);
        }
        for (name, email) in &m.to {
            let pk = add_person(&mut g, name, email.as_deref());
            g.edge("SENT_TO", &ek, &pk, &at, &quote);
        }
        for (name, email) in &m.cc {
            let pk = add_person(&mut g, name, email.as_deref());
            g.edge("CC", &ek, &pk, &at, &quote);
        }
        for att in &m.attachments {
            let dk = g.node(
                format!("attachment:{}:{}", i, att.to_ascii_lowercase()),
                "Document",
                att,
                &at,
                &format!("Attachment: {att}"),
            );
            g.edge(
                "HAS_ATTACHMENT",
                &ek,
                &dk,
                &at,
                &format!("Attachment: {att}"),
            );
        }
        mail_keys.push((ek, m.in_reply_to.clone(), at, quote));
    }

    for (ek, reply_to, at, quote) in mail_keys {
        if let Some(parent_id) = reply_to {
            if let Some(parent_k) = by_msg_id.get(&parent_id) {
                g.edge("REPLIES_TO", &ek, parent_k, &at, &quote);
            }
        }
    }

    info!(
        messages = mails.len(),
        nodes = g.nodes.len(),
        edges = g.edges.len(),
        "mbox read"
    );
    Ok(Extracted {
        graph: g,
        prose: Vec::new(),
        title: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mbox_threads_and_people() {
        let mbox = "From alice@acme.example Mon Dec 14 09:00:00 2026\n\
From: Alice Park <alice@acme.example>\n\
To: Priya Natarajan <priya@acme.example>\n\
Subject: Launch Plan\n\
Date: Mon, 14 Dec 2026 09:00:00 +0000\n\
Message-ID: <m1@acme.example>\n\
\n\
Ready for launch.\n\
\n\
From priya@acme.example Mon Dec 14 09:15:00 2026\n\
From: Priya Natarajan <priya@acme.example>\n\
To: Alice Park <alice@acme.example>\n\
Subject: Re: Launch Plan\n\
Date: Mon, 14 Dec 2026 09:15:00 +0000\n\
Message-ID: <m2@acme.example>\n\
In-Reply-To: <m1@acme.example>\n\
\n\
Confirmed!\n";
        assert!(sniff_mbox(mbox));
        let ex = convert(mbox).unwrap();
        assert_eq!(
            ex.graph.nodes.iter().filter(|n| n.kind == "Email").count(),
            2
        );
        assert_eq!(
            ex.graph.nodes.iter().filter(|n| n.kind == "Person").count(),
            2
        );
        assert!(ex.graph.edges.iter().any(|e| e.kind == "REPLIES_TO"));
        assert!(ex.graph.edges.iter().any(|e| e.kind == "SENT"));
        assert!(ex.graph.edges.iter().any(|e| e.kind == "SENT_TO"));
    }
}
