//! Outlook messages (`.msg`), written from the public [MS-OXMSG] layout.
//!
//! A message is a compound file whose properties are streams named
//! `__substg1.0_<id><type>` (type `001F` is UTF-16, `001E` is text in the message's
//! code page, `0102` is binary) plus a `__properties_version1.0` table of fixed-size
//! values such as the sent time. Each recipient and each attachment has its own
//! storage. The result has the same `headers`, `body` and `attachments` segments as
//! an `.eml` file, built by the same code.

use std::time::Instant;

use tracing::debug;

use crate::cfb::Cfb;
use crate::eml::{decode_charset, html_text, mail_document, Mail};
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

/// Storage prefixes (`__recip_version1.0_#00000000/`) of one kind, sorted.
fn storages(cfb: &Cfb, kind: &str) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for path in cfb.streams() {
        let Some((dir, _)) = path.split_once('/') else {
            continue;
        };
        if dir.len() >= kind.len()
            && dir.is_char_boundary(kind.len())
            && dir[..kind.len()].eq_ignore_ascii_case(kind)
            && out.last().is_none_or(|l| l.trim_end_matches('/') != dir)
        {
            out.push(format!("{dir}/"));
        }
    }
    out.dedup();
    out.truncate(MAX_PARTS);
    out
}

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let started = Instant::now();
    let cfb = Cfb::open_as(data, FMT)?;
    if !cfb.streams().iter().any(|p| {
        !p.contains('/')
            && p.len() > 12
            && p.is_char_boundary(12)
            && p[..12].eq_ignore_ascii_case("__substg1.0_")
    }) {
        return Err(crate::malformed(FMT, "no message property streams"));
    }
    let mut msg = Props::new(&cfb, String::new(), 32, 1252);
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
    for prefix in storages(&cfb, "__recip_version1.0_#") {
        let r = Props::new(&cfb, prefix, 8, msg.codepage);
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

    let attachments: Vec<String> = storages(&cfb, "__attach_version1.0_#")
        .into_iter()
        .map(|prefix| {
            let a = Props::new(&cfb, prefix, 8, msg.codepage);
            a.text(ATTACH_LONG_FILENAME)
                .or_else(|| a.text(ATTACH_FILENAME))
                .or_else(|| a.text(DISPLAY_NAME))
                .unwrap_or_else(|| "embedded message".to_string())
        })
        .collect();

    let subject = msg.text(SUBJECT);
    let mut headers: Vec<(&'static str, String)> = Vec::new();
    for (k, v) in [
        ("From", from),
        ("To", to),
        ("Cc", cc),
        ("Date", date),
        ("Subject", subject.clone()),
    ] {
        if let Some(v) = v {
            headers.push((k, v));
        }
    }
    let doc = mail_document(
        Format::Msg,
        Mail {
            headers,
            subject,
            body,
            attachments,
        },
    );
    tracing::info!(
        format = FMT,
        bytes = data.len(),
        codepage = msg.codepage,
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
