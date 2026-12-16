//! RFC 822 / MIME e-mail: headers, a text body (plain preferred, else HTML stripped)
//! and the names of any attachments.

use base64::Engine;
use tracing::{debug, info};

use crate::html::html_to_blocks;
use crate::{Document, Format, Locator, Role, Segment};

const KNOWN: &[&str] = &[
    "from",
    "to",
    "cc",
    "bcc",
    "subject",
    "date",
    "received",
    "return-path",
    "message-id",
    "mime-version",
    "delivered-to",
    "reply-to",
    "sender",
    "in-reply-to",
    "references",
    "content-type",
];

/// True when the bytes open with an RFC 822 header block naming at least two of the
/// usual headers, one of them `From`, `Subject`, `Received` or `Message-ID`.
pub(crate) fn looks_like_email(data: &[u8]) -> bool {
    let head = &data[..data.len().min(8192)];
    let Ok(text) =
        std::str::from_utf8(head).or_else(|e| std::str::from_utf8(&head[..e.valid_up_to()]))
    else {
        return false;
    };
    let mut seen = 0usize;
    let mut strong = false;
    for (i, line) in text.lines().enumerate() {
        if line.is_empty() {
            break;
        }
        if line.starts_with([' ', '\t']) {
            continue;
        }
        let Some((name, _)) = line.split_once(':') else {
            return false;
        };
        if name.is_empty() || name.contains(' ') || !name.is_ascii() {
            return false;
        }
        let n = name.to_ascii_lowercase();
        if KNOWN.contains(&n.as_str()) {
            seen += 1;
            strong |= matches!(n.as_str(), "from" | "subject" | "received" | "message-id");
        }
        if i > 200 {
            break;
        }
    }
    seen >= 2 && strong
}

struct Part {
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Part {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// `(type/subtype, params)` from Content-Type, defaulting to text/plain.
    fn content_type(&self) -> (String, Vec<(String, String)>) {
        let raw = self.header("content-type").unwrap_or("text/plain");
        let mut it = raw.split(';');
        let ty = it
            .next()
            .unwrap_or("text/plain")
            .trim()
            .to_ascii_lowercase();
        (ty, params(it))
    }

    fn param(&self, header: &str, key: &str) -> Option<String> {
        let raw = self.header(header)?;
        params(raw.split(';').skip(1))
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    fn decoded_body(&self) -> Vec<u8> {
        match self
            .header("content-transfer-encoding")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("base64") => {
                let clean: Vec<u8> = self
                    .body
                    .iter()
                    .copied()
                    .filter(|b| !b.is_ascii_whitespace())
                    .collect();
                base64::engine::general_purpose::STANDARD
                    .decode(&clean)
                    .or_else(|_| {
                        base64::engine::general_purpose::STANDARD_NO_PAD
                            .decode(clean.strip_suffix(b"=").unwrap_or(&clean))
                    })
                    .unwrap_or_else(|e| {
                        debug!(error = %e, "base64 body could not be decoded; kept raw");
                        self.body.clone()
                    })
            }
            Some("quoted-printable") => quoted_printable(&self.body, false),
            _ => self.body.clone(),
        }
    }

    fn text_body(&self) -> String {
        let charset = self.param("content-type", "charset");
        decode_charset(&self.decoded_body(), charset.as_deref())
    }
}

fn params<'a>(it: impl Iterator<Item = &'a str>) -> Vec<(String, String)> {
    it.filter_map(|p| {
        let (k, v) = p.split_once('=')?;
        let v = v.trim().trim_matches('"').to_string();
        Some((
            k.trim()
                .to_ascii_lowercase()
                .trim_end_matches('*')
                .to_string(),
            v,
        ))
    })
    .collect()
}

fn split_header_body(data: &[u8]) -> (&[u8], &[u8]) {
    let crlf = data
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|p| (p, p + 4));
    let lf = data
        .windows(2)
        .position(|w| w == b"\n\n")
        .map(|p| (p, p + 2));
    match (crlf, lf) {
        (Some(a), Some(b)) => {
            let (h, b) = if a.0 < b.0 { a } else { b };
            (&data[..h], &data[b..])
        }
        (Some((h, b)), None) | (None, Some((h, b))) => (&data[..h], &data[b..]),
        (None, None) => (data, &[]),
    }
}

fn parse_part(data: &[u8]) -> Part {
    let (head, body) = split_header_body(data);
    let head = String::from_utf8_lossy(head);
    let mut headers: Vec<(String, String)> = Vec::new();
    for line in head.lines() {
        if line.starts_with([' ', '\t']) {
            if let Some((_, v)) = headers.last_mut() {
                v.push(' ');
                v.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            headers.push((k.trim().to_string(), v.trim().to_string()));
        }
    }
    Part {
        headers,
        body: body.to_vec(),
    }
}

/// Splits a multipart body on its boundary, dropping the preamble and epilogue.
fn split_multipart<'a>(body: &'a [u8], boundary: &str) -> Vec<&'a [u8]> {
    let delim = format!("--{boundary}");
    let d = delim.as_bytes();
    let mut starts: Vec<usize> = Vec::new();
    let mut i = 0;
    while i + d.len() <= body.len() {
        if &body[i..i + d.len()] == d && (i == 0 || body[i - 1] == b'\n') {
            starts.push(i);
            i += d.len();
        } else {
            i += 1;
        }
    }
    let mut parts = Vec::new();
    for w in 0..starts.len() {
        let s = starts[w] + d.len();
        if body[s..].starts_with(b"--") {
            break;
        }
        let e = starts.get(w + 1).copied().unwrap_or(body.len());
        let mut chunk = &body[s..e];
        // Drop the line break after the boundary and the one before the next.
        while let Some(rest) = chunk
            .strip_prefix(b"\r")
            .or_else(|| chunk.strip_prefix(b"\n"))
            .or_else(|| chunk.strip_prefix(b" "))
        {
            chunk = rest;
        }
        let chunk = chunk.strip_suffix(b"\n").unwrap_or(chunk);
        let chunk = chunk.strip_suffix(b"\r").unwrap_or(chunk);
        parts.push(chunk);
    }
    parts
}

#[derive(Default)]
struct Found {
    plain: Option<String>,
    html: Option<String>,
    attachments: Vec<String>,
}

fn visit(part: &Part, found: &mut Found, depth: usize) {
    let (ty, ps) = part.content_type();
    let filename = part
        .param("content-disposition", "filename")
        .or_else(|| ps.iter().find(|(k, _)| k == "name").map(|(_, v)| v.clone()))
        .map(|n| decode_words(&n));
    let attachment = part
        .header("content-disposition")
        .map(|d| {
            d.trim_start()
                .to_ascii_lowercase()
                .starts_with("attachment")
        })
        .unwrap_or(false);

    if ty.starts_with("multipart/") && depth < 16 {
        let Some(boundary) = ps
            .iter()
            .find(|(k, _)| k == "boundary")
            .map(|(_, v)| v.clone())
        else {
            debug!("multipart part without a boundary skipped");
            return;
        };
        for raw in split_multipart(&part.body, &boundary) {
            visit(&parse_part(raw), found, depth + 1);
        }
        return;
    }
    if attachment || (filename.is_some() && !ty.starts_with("text/")) {
        found
            .attachments
            .push(filename.unwrap_or_else(|| format!("unnamed {ty}")));
        return;
    }
    match ty.as_str() {
        "text/plain" if found.plain.is_none() => found.plain = Some(part.text_body()),
        "text/html" if found.html.is_none() => found.html = Some(part.text_body()),
        "message/rfc822" => found
            .attachments
            .push(filename.unwrap_or_else(|| "forwarded message".to_string())),
        _ if filename.is_some() => found.attachments.extend(filename),
        _ => debug!(content_type = %ty, "MIME part ignored"),
    }
}

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let root = parse_part(data);
    if root.headers.is_empty() {
        return Err(crate::malformed("eml", "no header block"));
    }

    let headers = ["From", "To", "Cc", "Date", "Subject"]
        .into_iter()
        .filter_map(|name| root.header(name).map(|v| (name, decode_words(v))))
        .collect();
    let mut found = Found::default();
    visit(&root, &mut found, 0);
    let body = match (found.plain.filter(|p| !p.trim().is_empty()), found.html) {
        (Some(p), _) => Some(p.replace("\r\n", "\n").trim().to_string()),
        (None, Some(h)) => Some(html_text(&h)),
        (None, None) => None,
    };
    Ok(mail_document(
        Format::Eml,
        Mail {
            headers,
            subject: root.header("subject").map(decode_words),
            body,
            attachments: found.attachments,
        },
    ))
}

/// The parts of a message that become segments, whatever file it came from.
pub(crate) struct Mail {
    /// `(name, value)` in display order: `From`, `To`, `Cc`, `Date`, `Subject`.
    pub(crate) headers: Vec<(&'static str, String)>,
    pub(crate) subject: Option<String>,
    pub(crate) body: Option<String>,
    pub(crate) attachments: Vec<String>,
}

/// HTML mail body as plain text blocks, one per line.
pub(crate) fn html_text(html: &str) -> String {
    html_to_blocks(html)
        .into_iter()
        .map(|b| b.text)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Builds the e-mail segments shared by EML and Outlook MSG: a `headers` block, the
/// `body`, and the `attachments` list, with the subject as the title.
pub(crate) fn mail_document(format: Format, mail: Mail) -> Document {
    let mut doc = Document::new(format);
    let header_lines: Vec<String> = mail
        .headers
        .iter()
        .filter(|(_, v)| !v.trim().is_empty())
        .map(|(k, v)| format!("{k}: {}", v.trim()))
        .collect();
    doc.title = mail.subject.filter(|s| !s.trim().is_empty());
    if !header_lines.is_empty() {
        doc.segments.push(Segment::text(
            Role::Headers,
            Locator {
                section: Some("headers".into()),
                ..Locator::default()
            },
            header_lines.join("\n"),
        ));
    }
    if let Some(b) = mail.body.filter(|b| !b.is_empty()) {
        doc.segments.push(Segment::text(
            Role::Body,
            Locator {
                section: Some("body".into()),
                ..Locator::default()
            },
            b,
        ));
    }
    if !mail.attachments.is_empty() {
        doc.segments.push(Segment::text(
            Role::Attachments,
            Locator {
                section: Some("attachments".into()),
                ..Locator::default()
            },
            format!("Attachments: {}", mail.attachments.join(", ")),
        ));
    }
    info!(
        format = format.extension(),
        headers = header_lines.len(),
        attachments = mail.attachments.len(),
        segments = doc.segments.len(),
        "mail read"
    );
    doc
}

/// Quoted-printable decoding. `header` mode also turns `_` into a space (RFC 2047 Q).
fn quoted_printable(input: &[u8], header: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len());
    let mut i = 0;
    while i < input.len() {
        let b = input[i];
        if b == b'=' {
            // Soft line break.
            if input.get(i + 1) == Some(&b'\n') {
                i += 2;
                continue;
            }
            if input.get(i + 1) == Some(&b'\r') && input.get(i + 2) == Some(&b'\n') {
                i += 3;
                continue;
            }
            if let (Some(&h), Some(&l)) = (input.get(i + 1), input.get(i + 2)) {
                if let Ok(v) = u8::from_str_radix(&format!("{}{}", h as char, l as char), 16) {
                    out.push(v);
                    i += 3;
                    continue;
                }
            }
            out.push(b);
        } else if header && b == b'_' {
            out.push(b' ');
        } else {
            out.push(b);
        }
        i += 1;
    }
    out
}

/// Decodes bytes using the declared charset (UTF-8, EUC-KR/CP949, Shift_JIS, ISO-2022-JP,
/// GBK, Big5, Windows-125x, Latin-1, etc.) via `encoding_rs`.
pub(crate) fn decode_charset(bytes: &[u8], charset: Option<&str>) -> String {
    let cs = charset.unwrap_or("utf-8").trim().to_ascii_lowercase();
    if cs.is_empty() || cs == "utf-8" || cs == "utf8" || cs == "us-ascii" || cs == "ascii" {
        if let Ok(s) = std::str::from_utf8(bytes) {
            return s.to_string();
        }
    }
    let mapped = match cs.as_str() {
        "ks_c_5601-1987" | "ksc5601" | "cp949" | "ms949" | "x-windows-949" => "euc-kr",
        "cp932" | "ms932" | "x-sjis" => "shift_jis",
        "cp936" | "gb2312" => "gbk",
        "cp950" => "big5",
        other => other,
    };
    if let Some(enc) = encoding_rs::Encoding::for_label(mapped.as_bytes()) {
        let (decoded, _, _) = enc.decode(bytes);
        return decoded.into_owned();
    }
    String::from_utf8_lossy(bytes).into_owned()
}

/// Decodes RFC 2047 encoded words such as `=?UTF-8?B?7ZWc6riA?=`.
pub(crate) fn decode_header_words(s: &str) -> String {
    decode_words(s)
}

/// Decodes RFC 2047 encoded words such as `=?UTF-8?B?7ZWc6riA?=`.
fn decode_words(s: &str) -> String {
    if !s.contains("=?") {
        return s.to_string();
    }
    let mut out = String::new();
    let mut rest = s;
    let mut last_was_word = false;
    while let Some(start) = rest.find("=?") {
        let before = &rest[..start];
        if !(last_was_word && before.trim().is_empty()) {
            out.push_str(before);
        }
        let after = &rest[start + 2..];
        let parsed = (|| {
            let (charset, r) = after.split_once('?')?;
            let (enc, r) = r.split_once('?')?;
            let (text, r) = r.split_once("?=")?;
            let bytes = match enc.to_ascii_uppercase().as_str() {
                "B" => base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .ok()?,
                "Q" => quoted_printable(text.as_bytes(), true),
                _ => return None,
            };
            Some((decode_charset(&bytes, Some(charset)), r))
        })();
        match parsed {
            Some((word, r)) => {
                out.push_str(&word);
                rest = r;
                last_was_word = true;
            }
            None => {
                out.push_str("=?");
                rest = after;
                last_was_word = false;
            }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_encoded_words_and_qp() {
        assert_eq!(
            decode_words("=?UTF-8?B?7ZWc6riA?= =?UTF-8?Q?caf=C3=A9_ok?="),
            "한글café ok"
        );
        assert_eq!(quoted_printable(b"a=3Db=\r\nc", false), b"a=bc");
    }

    #[test]
    fn plain_text_is_not_mail() {
        assert!(!looks_like_email(
            b"Subject: notes\nThis is just a text file."
        ));
        assert!(looks_like_email(b"From: a@b.c\nSubject: hi\n\nbody"));
    }
}
