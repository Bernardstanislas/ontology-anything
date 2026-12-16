//! Outlook messages (`.msg`), written from the public [MS-OXMSG] layout.
//!
//! A message is a compound file whose properties are streams named
//! `__substg1.0_<id><type>` (type `001F` is UTF-16, `001E` is text in the message's
//! code page, `0102` is binary) plus a `__properties_version1.0` table of fixed-size
//! values such as the sent time. Each recipient and each attachment has its own
//! storage; an attachment's bytes are its `PR_ATTACH_DATA_BIN` (`0x3701`) stream, and
//! an embedded message (`PR_ATTACH_DATA_OBJ`) is read as a message again and handed
//! on as an `.eml`. The result has the same `headers`, `body` and `attachments`
//! segments as an `.eml` file, built by the same code.

use std::time::Instant;

use tracing::debug;

use crate::cfb::Cfb;
use crate::eml::{decode_charset, html_text, mail_document, Attached, Mail};
use crate::mail::{Envelope, Field};
use crate::ole::{self, u16_at, u32_at, utf16le};
use crate::{Document, Format};

const FMT: &str = "msg";

const PT_LONG: u16 = 0x0003;
const PT_SYSTIME: u16 = 0x0040;

const SUBJECT: u16 = 0x0037;
const SENT_TIME: u16 = 0x0039;
const DELIVERY_TIME: u16 = 0x0E06;
const SENDER_NAME: u16 = 0x0C1A;
const SENDER_EMAIL: u16 = 0x0C1F;
const SENDER_SMTP: u16 = 0x5D01;
const SENT_REPR_NAME: u16 = 0x0042;
const SENT_REPR_EMAIL: u16 = 0x0065;
const DISPLAY_TO: u16 = 0x0E04;
const DISPLAY_CC: u16 = 0x0E03;
const BODY: u16 = 0x1000;
const BODY_HTML: u16 = 0x1013;
const DISPLAY_NAME: u16 = 0x3001;
const EMAIL_ADDRESS: u16 = 0x3003;
const SMTP_ADDRESS: u16 = 0x39FE;
const RECIPIENT_TYPE: u16 = 0x0C15;
const ATTACH_LONG_FILENAME: u16 = 0x3707;
const ATTACH_FILENAME: u16 = 0x3704;
/// `PR_ATTACH_DATA_BIN` (`0102`) or, for an embedded message, `PR_ATTACH_DATA_OBJ`
/// (a `000D` storage).
const ATTACH_DATA: u16 = 0x3701;
const ATTACH_METHOD: u16 = 0x3705;
const ATTACH_MIME_TAG: u16 = 0x370E;
const INTERNET_MESSAGE_ID: u16 = 0x1035;
const IN_REPLY_TO_ID: u16 = 0x1042;
const MESSAGE_CODEPAGE: u16 = 0x3FFD;
const INTERNET_CPID: u16 = 0x3FDE;

/// Recipients and attachments read from one message, at most.
const MAX_PARTS: usize = 10_000;

struct Props<'c, 'a> {
    cfb: &'c Cfb<'a>,
    /// Storage path prefix with a trailing `/`, or empty for the message itself.
    prefix: String,
    /// The `__properties_version1.0` table, after its header.
    fixed: Vec<u8>,
    codepage: u16,
}

impl<'c, 'a> Props<'c, 'a> {
    fn new(cfb: &'c Cfb<'a>, prefix: String, header: usize, codepage: u16) -> Self {
        let fixed = cfb
            .read(&format!("{prefix}__properties_version1.0"))
            .ok()
            .and_then(|b| b.get(header..).map(<[u8]>::to_vec))
            .unwrap_or_default();
        Props {
            cfb,
            prefix,
            fixed,
            codepage,
        }
    }

    /// The 8-byte value of a fixed-size property of type `ty`.
    fn fixed(&self, id: u16, ty: u16) -> Option<&[u8]> {
        self.fixed
            .as_chunks::<16>()
            .0
            .iter()
            .find_map(|e| (u16_at(e, 0) == Some(ty) && u16_at(e, 2) == Some(id)).then(|| &e[8..16]))
    }

    fn long(&self, id: u16) -> Option<u32> {
        self.fixed(id, PT_LONG).and_then(|v| u32_at(v, 0))
    }

    fn raw(&self, id: u16, ty: u16) -> Option<Vec<u8>> {
        self.cfb
            .read(&format!("{}__substg1.0_{id:04X}{ty:04X}", self.prefix))
            .ok()
    }

    /// A string property, stored as UTF-16 (`001F`) or code page text (`001E`).
    fn text(&self, id: u16) -> Option<String> {
        let s = if let Some(b) = self.raw(id, 0x001F) {
            utf16le(&b)
        } else {
            ole::decode_codepage(&self.raw(id, 0x001E)?, self.codepage)
        };
        let s = s.trim_end_matches('\0').trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// `YYYY-MM-DDTHH:MM:SSZ` from a Windows FILETIME (100 ns ticks since 1601).
fn filetime_iso(ft: u64) -> Option<String> {
    let secs = (ft / 10_000_000).checked_sub(11_644_473_600)? as i64;
    if ft == 0 || secs > 253_402_300_799 {
        return None;
    }
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    Some(format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        (rem % 3600) / 60,
        rem % 60
    ))
}

/// `Name <address>`, or whichever of the two is known. An Exchange (X.500) address
/// is dropped when there is a name, since it is no e-mail address.
fn person(name: Option<String>, addr: Option<String>) -> Option<String> {
    let addr = addr.filter(|a| a.contains('@'));
    match (name, addr) {
        (Some(n), Some(a)) if n != a => Some(format!("{n} <{a}>")),
        (_, Some(a)) => Some(a),
        (Some(n), None) => Some(n),
        (None, None) => None,
    }
}

/// Storage prefixes (`__recip_version1.0_#00000000/`) of one kind directly under
/// `prefix`, sorted.
fn storages(cfb: &Cfb, prefix: &str, kind: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in cfb.streams() {
        let Some(rest) = strip_prefix_ci(path, prefix) else {
            continue;
        };
        let Some((dir, _)) = rest.split_once('/') else {
            continue;
        };
        if dir.len() >= kind.len()
            && dir.is_char_boundary(kind.len())
            && dir[..kind.len()].eq_ignore_ascii_case(kind)
        {
            let full = format!("{prefix}{dir}/");
            if out.last() != Some(&full) {
                out.push(full);
            }
        }
    }
    out.dedup();
    out.truncate(MAX_PARTS);
    out
}

fn strip_prefix_ci<'p>(path: &'p str, prefix: &str) -> Option<&'p str> {
    (path.len() >= prefix.len()
        && path.is_char_boundary(prefix.len())
        && path[..prefix.len()].eq_ignore_ascii_case(prefix))
    .then(|| &path[prefix.len()..])
}

/// One message read from its storage: the message itself, or one embedded in an
/// attachment.
struct Message {
    from: Option<String>,
    to: Option<String>,
    cc: Option<String>,
    date: Option<String>,
    subject: Option<String>,
    message_id: Option<String>,
    in_reply_to: Option<String>,
    body: Option<String>,
    attachments: Vec<Attached>,
    warnings: Vec<String>,
}

impl Message {
    fn headers(&self) -> Vec<(&'static str, String)> {
        [
            ("From", &self.from),
            ("To", &self.to),
            ("Cc", &self.cc),
            ("Date", &self.date),
            ("Subject", &self.subject),
        ]
        .into_iter()
        .filter_map(|(k, v)| v.clone().map(|v| (k, v)))
        .collect()
    }

    /// The message as RFC 822 bytes, attachments base64-encoded, so an embedded message
    /// is read again like any forwarded `.eml`.
    fn to_eml(&self) -> Vec<u8> {
        use base64::Engine;
        let mut out = String::new();
        for (k, v) in self.headers() {
            out.push_str(&format!("{k}: {}\r\n", v.replace(['\r', '\n'], " ")));
        }
        if let Some(id) = &self.message_id {
            out.push_str(&format!("Message-ID: <{id}>\r\n"));
        }
        if let Some(id) = &self.in_reply_to {
            out.push_str(&format!("In-Reply-To: <{id}>\r\n"));
        }
        out.push_str("MIME-Version: 1.0\r\n");
        let boundary = "=_oa_embedded_message";
        out.push_str(&format!(
            "Content-Type: multipart/mixed; boundary=\"{boundary}\"\r\n\r\n"
        ));
        out.push_str(&format!(
            "--{boundary}\r\nContent-Type: text/plain; charset=utf-8\r\n\r\n{}\r\n",
            self.body.as_deref().unwrap_or("")
        ));
        for a in &self.attachments {
            let Some(data) = &a.data else {
                continue;
            };
            let name = a.name.replace('"', "'");
            out.push_str(&format!(
                "--{boundary}\r\nContent-Type: {}; name=\"{name}\"\r\nContent-Disposition: attachment; filename=\"{name}\"\r\nContent-Transfer-Encoding: base64\r\n\r\n",
                a.mime
            ));
            let b64 = base64::engine::general_purpose::STANDARD.encode(data);
            for chunk in b64.as_bytes().chunks(76) {
                out.push_str(std::str::from_utf8(chunk).unwrap_or(""));
                out.push_str("\r\n");
            }
        }
        out.push_str(&format!("--{boundary}--\r\n"));
        out.into_bytes()
    }
}

/// Embedded messages inside embedded messages are opened this many levels deep; the
/// file walk that reads them as attachments has its own, lower limit.
const MAX_EMBED_DEPTH: usize = 8;

/// Reads the message stored under `prefix` (empty for the file's own message), whose
/// property table header is `header` bytes long (32 top level, 24 embedded).
fn read(cfb: &Cfb, prefix: &str, header: usize, depth: usize) -> Message {
    let mut msg = Props::new(cfb, prefix.to_string(), header, 1252);
    msg.codepage = msg
        .long(MESSAGE_CODEPAGE)
        .or_else(|| msg.long(INTERNET_CPID))
        .and_then(|c| u16::try_from(c).ok())
        .unwrap_or(1252);

    let from = person(
        msg.text(SENDER_NAME).or_else(|| msg.text(SENT_REPR_NAME)),
        msg.text(SENDER_SMTP)
            .or_else(|| msg.text(SENDER_EMAIL))
            .or_else(|| msg.text(SENT_REPR_EMAIL)),
    );

    let (mut to, mut cc) = (Vec::new(), Vec::new());
    for p in storages(cfb, prefix, "__recip_version1.0_#") {
        let r = Props::new(cfb, p, 8, msg.codepage);
        let Some(p) = person(
            r.text(DISPLAY_NAME),
            r.text(SMTP_ADDRESS).or_else(|| r.text(EMAIL_ADDRESS)),
        ) else {
            continue;
        };
        match r.long(RECIPIENT_TYPE).unwrap_or(1) {
            2 => cc.push(p),
            3 => debug!("bcc recipient left out of the headers"),
            _ => to.push(p),
        }
    }
    let to = if to.is_empty() {
        msg.text(DISPLAY_TO)
    } else {
        Some(to.join(", "))
    };
    let cc = if cc.is_empty() {
        msg.text(DISPLAY_CC)
    } else {
        Some(cc.join(", "))
    };

    let date = [SENT_TIME, DELIVERY_TIME].into_iter().find_map(|id| {
        let v = msg.fixed(id, PT_SYSTIME)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(v);
        filetime_iso(u64::from_le_bytes(a))
    });

    let body = msg.text(BODY).or_else(|| {
        let html = msg
            .raw(BODY_HTML, 0x0102)
            .map(|b| {
                let cs = (msg.codepage == 65001).then_some("utf-8");
                decode_charset(&b, cs)
            })
            .or_else(|| msg.text(BODY_HTML))?;
        let t = html_text(&html);
        (!t.trim().is_empty()).then_some(t)
    });
    let body = body.map(|b| b.replace("\r\n", "\n").trim().to_string());

    let mut warnings = Vec::new();
    let mut attachments = Vec::new();
    for (n, p) in storages(cfb, prefix, "__attach_version1.0_#")
        .into_iter()
        .enumerate()
    {
        let a = Props::new(cfb, p.clone(), 8, msg.codepage);
        let embedded = format!("{p}__substg1.0_{ATTACH_DATA:04X}000D/");
        let is_embedded = a.long(ATTACH_METHOD) == Some(5)
            || cfb
                .streams()
                .iter()
                .any(|s| strip_prefix_ci(s, &embedded).is_some());
        let name = a
            .text(ATTACH_LONG_FILENAME)
            .or_else(|| a.text(ATTACH_FILENAME))
            .or_else(|| a.text(DISPLAY_NAME));
        if is_embedded {
            let name = match name {
                Some(n) if n.to_ascii_lowercase().ends_with(".eml") => n,
                Some(n) => format!("{n}.eml"),
                None => format!("embedded message {}.eml", n + 1),
            };
            if depth >= MAX_EMBED_DEPTH {
                warnings.push(format!(
                    "embedded message {name} nested deeper than {MAX_EMBED_DEPTH} levels; not read"
                ));
                attachments.push(Attached {
                    name,
                    mime: "message/rfc822".into(),
                    data: None,
                    line: None,
                });
                continue;
            }
            let inner = read(cfb, &embedded, 24, depth + 1);
            debug!(attachment = %name, depth, "embedded message read");
            attachments.push(Attached {
                name,
                mime: "message/rfc822".into(),
                data: Some(inner.to_eml()),
                line: None,
            });
            continue;
        }
        let name = name.unwrap_or_else(|| format!("attachment-{}", n + 1));
        let mime = a
            .text(ATTACH_MIME_TAG)
            .map(|m| m.to_ascii_lowercase())
            .unwrap_or_else(|| "application/octet-stream".into());
        let data = a.raw(ATTACH_DATA, 0x0102);
        if data.is_none() {
            warnings.push(format!("attachment {name} has no data stream; not read"));
        }
        attachments.push(Attached {
            name,
            mime,
            data,
            line: None,
        });
    }

    Message {
        from,
        to,
        cc,
        date,
        subject: msg.text(SUBJECT),
        message_id: msg
            .text(INTERNET_MESSAGE_ID)
            .map(|s| crate::mail::clean_msg_id(&s))
            .filter(|s| !s.is_empty()),
        in_reply_to: msg
            .text(IN_REPLY_TO_ID)
            .map(|s| crate::mail::clean_msg_id(&s))
            .filter(|s| !s.is_empty()),
        body,
        attachments,
        warnings,
    }
}

fn open(data: &[u8]) -> crate::Result<Cfb<'_>> {
    let cfb = Cfb::open_as(data, FMT)?;
    if !cfb.streams().iter().any(|p| {
        !p.contains('/')
            && p.len() > 12
            && p.is_char_boundary(12)
            && p[..12].eq_ignore_ascii_case("__substg1.0_")
    }) {
        return Err(crate::malformed(FMT, "no message property streams"));
    }
    Ok(cfb)
}

/// The message as the mail graph needs it; its people cite the `headers` section.
pub(crate) fn envelope(data: &[u8]) -> crate::Result<Envelope> {
    let cfb = open(data)?;
    let m = read(&cfb, "", 32, 0);
    let field = |name: &str, v: &Option<String>| -> Vec<Field> {
        v.as_deref()
            .map(|v| vec![Field::new(name, v, None)])
            .unwrap_or_default()
    };
    Ok(Envelope {
        line: None,
        from: field("From", &m.from),
        to: field("To", &m.to),
        cc: field("Cc", &m.cc),
        subject: m.subject,
        subject_line: None,
        date: m.date,
        message_id: m.message_id,
        in_reply_to: m.in_reply_to,
        body: m.body,
        attachments: m.attachments,
        warnings: m.warnings,
    })
}

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let started = Instant::now();
    let cfb = open(data)?;
    let m = read(&cfb, "", 32, 0);
    let headers = m.headers();
    let mut doc = mail_document(
        Format::Msg,
        Mail {
            headers,
            subject: m.subject,
            body: m.body,
            attachments: m.attachments.into_iter().map(|a| a.name).collect(),
        },
    );
    doc.warnings.extend(m.warnings);
    tracing::info!(
        format = FMT,
        bytes = data.len(),
        segments = doc.segments.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "msg read"
    );
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filetimes_become_utc_iso() {
        // 2026-12-16T09:30:00Z
        let unix = 1_797_413_400u64;
        let ft = (unix + 11_644_473_600) * 10_000_000;
        assert_eq!(filetime_iso(ft).as_deref(), Some("2026-12-16T09:30:00Z"));
        assert_eq!(filetime_iso(0), None);
    }

    fn utf16(s: &str) -> Vec<u8> {
        s.encode_utf16().flat_map(u16::to_le_bytes).collect()
    }

    #[test]
    fn msg_attachment_bytes_and_embedded_messages_are_read() {
        use crate::test_fixtures::{msg, MsgSpec};
        let csv = b"id,item\n1,Bolt\n".to_vec();
        let at = "__attach_version1.0_#00000000/";
        let emb = "__attach_version1.0_#00000001/";
        let inner = format!("{emb}__substg1.0_3701000D/");
        let mut method = vec![0u8; 8];
        method.extend_from_slice(&0x0003u16.to_le_bytes());
        method.extend_from_slice(&0x3705u16.to_le_bytes());
        method.extend_from_slice(&6u32.to_le_bytes());
        method.extend_from_slice(&[5, 0, 0, 0, 0, 0, 0, 0]);
        let data = msg(&MsgSpec {
            subject: Some("Quote"),
            from: Some(("Alice Park", "alice@acme.example")),
            recipients: &[("Bob Lee", "bob@acme.example", 1)],
            body: Some("See attached."),
            html: None,
            attachments: &[],
            sent_unix: None,
            string8: false,
            codepage: None,
            extra: vec![
                (format!("{at}__properties_version1.0"), vec![0u8; 8]),
                (format!("{at}__substg1.0_3707001F"), utf16("orders.csv")),
                (format!("{at}__substg1.0_370E001F"), utf16("text/csv")),
                (format!("{at}__substg1.0_37010102"), csv.clone()),
                (format!("{emb}__properties_version1.0"), method),
                (format!("{emb}__substg1.0_3001001F"), utf16("Fwd")),
                (format!("{inner}__properties_version1.0"), vec![0u8; 24]),
                (format!("{inner}__substg1.0_0037001F"), utf16("Inner deal")),
                (format!("{inner}__substg1.0_0C1A001F"), utf16("Dan")),
                (
                    format!("{inner}__substg1.0_0C1F001F"),
                    utf16("dan@acme.example"),
                ),
                (
                    format!("{inner}__substg1.0_1000001F"),
                    utf16("Price agreed."),
                ),
            ],
        });
        let env = envelope(&data).unwrap();
        assert!(env.warnings.is_empty(), "{:?}", env.warnings);
        assert_eq!(env.attachments.len(), 2);
        let a = &env.attachments[0];
        assert_eq!(
            (a.name.as_str(), a.mime.as_str()),
            ("orders.csv", "text/csv")
        );
        assert_eq!(a.data.as_deref(), Some(&csv[..]));
        let e = &env.attachments[1];
        assert_eq!(
            (e.name.as_str(), e.mime.as_str()),
            ("Fwd.eml", "message/rfc822")
        );
        let eml = crate::eml::parse(e.data.as_deref().unwrap(), 1).unwrap();
        assert_eq!(eml.header("subject").unwrap().value, "Inner deal");
        assert_eq!(eml.header("from").unwrap().value, "Dan <dan@acme.example>");
        assert_eq!(eml.body.as_deref(), Some("Price agreed."));
        assert_eq!(env.to[0].quote, "To: Bob Lee <bob@acme.example>");
        // The document view still lists both names.
        let doc = convert(&data).unwrap();
        let atts = doc
            .segments
            .iter()
            .find_map(|s| (s.role == crate::Role::Attachments).then(|| s.as_text()))
            .flatten()
            .unwrap();
        assert_eq!(atts, "Attachments: orders.csv, Fwd.eml");
    }

    #[test]
    fn people_print_like_mail_headers() {
        assert_eq!(
            person(Some("Alice Park".into()), Some("alice@x.io".into())).as_deref(),
            Some("Alice Park <alice@x.io>")
        );
        assert_eq!(
            person(Some("Bob".into()), Some("/O=EXCH/CN=BOB".into())).as_deref(),
            Some("Bob")
        );
    }
}
