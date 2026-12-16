//! RFC 822 / MIME e-mail: headers with the lines they are on, a text body (plain
//! preferred, else HTML stripped) and every attachment with its decoded bytes
//! (base64 or quoted-printable; RFC 2231 and RFC 2047 file names).

use base64::Engine;
use tracing::{debug, info, warn};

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

/// MIME parts nested deeper than this are not opened.
const MAX_MIME_DEPTH: usize = 16;
/// Attachments kept from one message, at most.
const MAX_ATTACHMENTS: usize = 1_000;

/// One header as written: its name, its unfolded value (not yet RFC 2047-decoded) and
/// the line of its first physical line in the message, so a folded header points at
/// the line it starts on.
#[derive(Debug, Clone)]
pub(crate) struct Header {
    pub(crate) name: String,
    pub(crate) value: String,
    pub(crate) line: u32,
}

struct Part<'a> {
    headers: Vec<Header>,
    body: &'a [u8],
    /// Line of the part's first header in the message (1-based).
    line: u32,
    /// Line of `body`'s first byte in the message.
    body_line: u32,
}

fn newlines(b: &[u8]) -> u32 {
    b.iter().filter(|&&c| c == b'\n').count() as u32
}

impl Part<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
            .map(|h| h.value.as_str())
    }

    /// `(type/subtype, params)` from Content-Type, defaulting to text/plain.
    fn content_type(&self) -> (String, Vec<(String, String)>) {
        let raw = self.header("content-type").unwrap_or("text/plain");
        let ty = raw
            .split(';')
            .next()
            .unwrap_or("text/plain")
            .trim()
            .to_ascii_lowercase();
        let ty = if ty.contains('/') {
            ty
        } else {
            "text/plain".to_string()
        };
        (ty, params(raw))
    }

    fn param(&self, header: &str, key: &str) -> Option<String> {
        params(self.header(header)?)
            .into_iter()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    /// The attachment's file name (`filename` of Content-Disposition, else `name` of
    /// Content-Type), RFC 2231 and RFC 2047 decoded, without any folder part.
    fn filename(&self, ct_params: &[(String, String)]) -> Option<String> {
        let raw = self.param("content-disposition", "filename").or_else(|| {
            ct_params
                .iter()
                .find(|(k, _)| k == "name")
                .map(|(_, v)| v.clone())
        })?;
        let decoded = decode_words(&raw);
        let base = decoded
            .rsplit(['/', '\\'])
            .find(|s| !s.trim().is_empty())
            .unwrap_or("")
            .trim()
            .to_string();
        (!base.is_empty()).then_some(base)
    }

    /// The body with its Content-Transfer-Encoding undone, or why it could not be.
    fn decoded_body(&self) -> Result<Vec<u8>, String> {
        match self
            .header("content-transfer-encoding")
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("base64") => decode_base64(self.body),
            Some("quoted-printable") => Ok(quoted_printable(self.body, false)),
            _ => Ok(self.body.to_vec()),
        }
    }

    fn text_body(&self) -> String {
        let bytes = self.decoded_body().unwrap_or_else(|e| {
            debug!(error = %e, line = self.line, "body could not be decoded; kept raw");
            self.body.to_vec()
        });
        let charset = self.param("content-type", "charset");
        decode_charset(&bytes, charset.as_deref())
    }
}

/// Base64 with line breaks and other whitespace ignored, padded or not.
fn decode_base64(body: &[u8]) -> Result<Vec<u8>, String> {
    let clean: Vec<u8> = body
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    base64::engine::general_purpose::STANDARD
        .decode(&clean)
        .or_else(|e| {
            let trimmed = clean
                .iter()
                .rposition(|&b| b != b'=')
                .map_or(&clean[..0], |i| &clean[..=i]);
            base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(trimmed)
                .map_err(|_| e)
        })
        .map_err(|e| format!("bad base64 ({e})"))
}

/// Splits on `sep` outside double quotes.
fn split_unquoted(raw: &str, sep: char) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut quoted, mut escaped, mut start) = (false, false, 0);
    for (i, c) in raw.char_indices() {
        match c {
            _ if escaped => escaped = false,
            '\\' if quoted => escaped = true,
            '"' => quoted = !quoted,
            c if c == sep && !quoted => {
                out.push(&raw[start..i]);
                start = i + c.len_utf8();
            }
            _ => {}
        }
    }
    out.push(&raw[start..]);
    out
}

fn percent_decode(s: &str) -> Vec<u8> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = |c: u8| (c as char).to_digit(16);
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push((h * 16 + l) as u8);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    out
}

/// The `key=value` parameters of a header after its first `;`, keys lowercase. RFC 2231
/// forms are joined and decoded: `filename*=UTF-8''%ED%95%9C.csv` and continuations
/// `name*0*=...; name*1*=...`; they win over a plain value of the same key.
fn params(raw: &str) -> Vec<(String, String)> {
    let mut plain: Vec<(String, String)> = Vec::new();
    let mut ext: std::collections::BTreeMap<String, Vec<(u32, bool, String)>> =
        std::collections::BTreeMap::new();
    for p in split_unquoted(raw, ';').into_iter().skip(1) {
        let Some((k, v)) = p.split_once('=') else {
            continue;
        };
        let k = k.trim().to_ascii_lowercase();
        let v = v.trim();
        let v = v
            .strip_prefix('"')
            .and_then(|v| v.strip_suffix('"'))
            .map(|v| v.replace("\\\"", "\"").replace("\\\\", "\\"))
            .unwrap_or_else(|| v.to_string());
        let encoded = k.ends_with('*');
        let k = k.trim_end_matches('*');
        match k.split_once('*') {
            Some((base, n)) if n.parse::<u32>().is_ok() => ext
                .entry(base.to_string())
                .or_default()
                .push((n.parse().unwrap_or(0), encoded, v)),
            _ if encoded => ext.entry(k.to_string()).or_default().push((0, true, v)),
            _ => plain.push((k.to_string(), v)),
        }
    }
    for (base, mut segs) in ext {
        segs.sort_by_key(|s| s.0);
        let mut charset: Option<String> = None;
        let mut bytes = Vec::new();
        for (i, (_, encoded, v)) in segs.iter().enumerate() {
            if !*encoded {
                bytes.extend_from_slice(v.as_bytes());
                continue;
            }
            let mut v = v.as_str();
            if i == 0 {
                if let Some((cs, rest)) = v.split_once('\'') {
                    if let Some((_lang, value)) = rest.split_once('\'') {
                        charset = Some(cs.to_string()).filter(|c| !c.is_empty());
                        v = value;
                    }
                }
            }
            bytes.extend(percent_decode(v));
        }
        plain.retain(|(k, _)| *k != base);
        plain.push((base, decode_charset(&bytes, charset.as_deref())));
    }
    plain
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
        (None, None) => (data, &data[data.len()..]),
    }
}

/// Parses a header block and keeps the body as a slice; `first_line` is the line the
/// part starts on in the whole message.
fn parse_part(data: &[u8], first_line: u32) -> Part<'_> {
    let (head, body) = split_header_body(data);
    let head = String::from_utf8_lossy(head);
    let mut headers: Vec<Header> = Vec::new();
    for (i, line) in head.lines().enumerate() {
        if line.starts_with([' ', '\t']) {
            if let Some(h) = headers.last_mut() {
                h.value.push(' ');
                h.value.push_str(line.trim());
            }
        } else if let Some((k, v)) = line.split_once(':') {
            headers.push(Header {
                name: k.trim().to_string(),
                value: v.trim().to_string(),
                line: first_line + i as u32,
            });
        }
    }
    let body_off = data.len() - body.len();
    Part {
        headers,
        body,
        line: first_line,
        body_line: first_line + newlines(&data[..body_off]),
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

/// An attached file or forwarded message, with its bytes decoded.
#[derive(Debug, Clone)]
pub(crate) struct Attached {
    pub(crate) name: String,
    pub(crate) mime: String,
    /// `None` when its transfer encoding could not be undone.
    pub(crate) data: Option<Vec<u8>>,
    /// Line of the part's first header in the message, when the message is text.
    pub(crate) line: Option<u32>,
}

/// A name for an attachment that has none, with the extension its type suggests.
fn unnamed(ty: &str, n: usize) -> String {
    let ext = match ty {
        "text/csv" => "csv",
        "text/tab-separated-values" => "tsv",
        "text/plain" => "txt",
        "text/html" => "html",
        "text/calendar" => "ics",
        "text/vcard" | "text/x-vcard" => "vcf",
        "application/json" => "json",
        "application/pdf" => "pdf",
        "application/zip" => "zip",
        "message/rfc822" => "eml",
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet" => "xlsx",
        "application/vnd.openxmlformats-officedocument.wordprocessingml.document" => "docx",
        _ => "",
    };
    if ext.is_empty() {
        format!("attachment-{n}")
    } else {
        format!("attachment-{n}.{ext}")
    }
}

#[derive(Default)]
struct Found {
    plain: Option<String>,
    html: Option<String>,
    attachments: Vec<Attached>,
    warnings: Vec<String>,
}

impl Found {
    fn attach(&mut self, part: &Part, name: Option<String>, ty: &str) {
        if self.attachments.len() >= MAX_ATTACHMENTS {
            if self.attachments.len() == MAX_ATTACHMENTS {
                self.warnings.push(format!(
                    "more than {MAX_ATTACHMENTS} attachments; the rest were skipped"
                ));
            }
            return;
        }
        let name = name.unwrap_or_else(|| unnamed(ty, self.attachments.len() + 1));
        let data = match part.decoded_body() {
            Ok(d) => Some(d),
            Err(e) => {
                warn!(attachment = %name, line = part.line, error = %e, "attachment not decoded");
                self.warnings.push(format!(
                    "attachment {name} (line {}) not read: {e}",
                    part.line
                ));
                None
            }
        };
        self.attachments.push(Attached {
            name,
            mime: ty.to_string(),
            data,
            line: Some(part.line),
        });
    }
}

fn visit(part: &Part, found: &mut Found, depth: usize) {
    let (ty, ps) = part.content_type();
    let filename = part.filename(&ps);
    let attachment = part
        .header("content-disposition")
        .map(|d| {
            d.trim_start()
                .to_ascii_lowercase()
                .starts_with("attachment")
        })
        .unwrap_or(false);

    if ty.starts_with("multipart/") {
        if depth >= MAX_MIME_DEPTH {
            found.warnings.push(format!(
                "MIME parts nested deeper than {MAX_MIME_DEPTH} levels (line {}) skipped",
                part.line
            ));
            return;
        }
        let Some(boundary) = ps
            .iter()
            .find(|(k, _)| k == "boundary")
            .map(|(_, v)| v.clone())
            .filter(|b| !b.is_empty())
        else {
            warn!(
                line = part.line,
                "multipart part without a boundary skipped"
            );
            found.warnings.push(format!(
                "{ty} part (line {}) has no boundary; its contents were not read",
                part.line
            ));
            return;
        };
        let chunks = split_multipart(part.body, &boundary);
        if chunks.is_empty() && !part.body.iter().all(u8::is_ascii_whitespace) {
            warn!(line = part.line, boundary = %boundary, "multipart boundary never found");
            found.warnings.push(format!(
                "{ty} part (line {}) never uses its boundary \"{boundary}\"; its contents were not read",
                part.line
            ));
            return;
        }
        let base = part.body.as_ptr() as usize;
        for chunk in chunks {
            let off = chunk.as_ptr() as usize - base;
            let line = part.body_line + newlines(&part.body[..off]);
            visit(&parse_part(chunk, line), found, depth + 1);
        }
        return;
    }
    if ty == "message/rfc822" {
        let name = filename
            .map(|n| {
                if n.to_ascii_lowercase().ends_with(".eml") {
                    n
                } else {
                    format!("{n}.eml")
                }
            })
            .unwrap_or_else(|| "forwarded message.eml".to_string());
        found.attach(part, Some(name), &ty);
        return;
    }
    if attachment || (filename.is_some() && !ty.starts_with("text/")) {
        found.attach(part, filename, &ty);
        return;
    }
    match ty.as_str() {
        "text/plain" if found.plain.is_none() => found.plain = Some(part.text_body()),
        "text/html" if found.html.is_none() => found.html = Some(part.text_body()),
        _ if filename.is_some() => found.attach(part, filename, &ty),
        _ => debug!(content_type = %ty, "MIME part ignored"),
    }
}

/// A message read: its top-level headers with their lines, its text body, every
/// attachment with its bytes, and what could not be read.
pub(crate) struct Parsed {
    pub(crate) headers: Vec<Header>,
    pub(crate) body: Option<String>,
    pub(crate) attachments: Vec<Attached>,
    pub(crate) warnings: Vec<String>,
}

impl Parsed {
    pub(crate) fn header(&self, name: &str) -> Option<&Header> {
        self.headers
            .iter()
            .find(|h| h.name.eq_ignore_ascii_case(name))
    }
}

/// Reads a message whose first line is line `first_line` of its file (an mbox holds
/// many).
pub(crate) fn parse(data: &[u8], first_line: u32) -> crate::Result<Parsed> {
    let root = parse_part(data, first_line);
    if root.headers.is_empty() {
        return Err(crate::malformed("eml", "no header block"));
    }
    let mut found = Found::default();
    visit(&root, &mut found, 0);
    let body = match (found.plain.filter(|p| !p.trim().is_empty()), found.html) {
        (Some(p), _) => Some(p.replace("\r\n", "\n").trim().to_string()),
        (None, Some(h)) => Some(html_text(&h)),
        (None, None) => None,
    };
    debug!(
        headers = root.headers.len(),
        attachments = found.attachments.len(),
        warnings = found.warnings.len(),
        "mime parsed"
    );
    Ok(Parsed {
        headers: root.headers,
        body,
        attachments: found.attachments,
        warnings: found.warnings,
    })
}

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let p = parse(data, 1)?;
    let headers = ["From", "To", "Cc", "Date", "Subject"]
        .into_iter()
        .filter_map(|name| p.header(name).map(|h| (name, decode_words(&h.value))))
        .collect();
    let mut doc = mail_document(
        Format::Eml,
        Mail {
            headers,
            subject: p.header("subject").map(|h| decode_words(&h.value)),
            body: p.body,
            attachments: p.attachments.into_iter().map(|a| a.name).collect(),
        },
    );
    doc.warnings.extend(p.warnings);
    Ok(doc)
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

    fn mail(parts: &str) -> String {
        format!(
            "From: Alice Park <alice@acme.example>\r\n\
To: Bob Lee <bob@acme.example>,\r\n Carol Diaz <carol@acme.example>\r\n\
Subject: Orders\r\n\
Content-Type: multipart/mixed; boundary=\"b1\"\r\n\
\r\n\
--b1\r\n\
Content-Type: text/plain\r\n\
\r\n\
See attached.\r\n\
{parts}--b1--\r\n"
        )
    }

    #[test]
    fn eml_attachment_bytes_are_decoded_from_base64_and_quoted_printable() {
        let csv = "id,item\n1,Bolt\n2,Nut\n";
        let b64 = base64::engine::general_purpose::STANDARD.encode(csv);
        let raw = mail(&format!(
            "--b1\r\n\
Content-Type: text/csv; name=\"orders.csv\"\r\n\
Content-Disposition: attachment; filename=\"orders.csv\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
{}\r\n{}\r\n\
--b1\r\n\
Content-Type: text/plain; charset=utf-8\r\n\
Content-Disposition: attachment; filename=\"notes.txt\"\r\n\
Content-Transfer-Encoding: quoted-printable\r\n\
\r\n\
caf=C3=A9 =3D ok=\r\n!\r\n",
            &b64[..8],
            &b64[8..]
        ));
        let p = parse(raw.as_bytes(), 1).unwrap();
        assert!(p.warnings.is_empty(), "{:?}", p.warnings);
        assert_eq!(p.body.as_deref(), Some("See attached."));
        let names: Vec<&str> = p.attachments.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(names, ["orders.csv", "notes.txt"]);
        assert_eq!(p.attachments[0].data.as_deref(), Some(csv.as_bytes()));
        assert_eq!(p.attachments[0].mime, "text/csv");
        // The part's first header is the line after its boundary.
        assert_eq!(p.attachments[0].line, Some(12));
        assert_eq!(
            p.attachments[1].data.as_deref(),
            Some("café = ok!".as_bytes())
        );
        // A folded To header is cited at the line it starts on.
        assert_eq!(p.header("to").unwrap().line, 2);
        assert!(p.header("to").unwrap().value.contains("Carol Diaz"));
    }

    #[test]
    fn eml_attachment_names_decode_rfc2231_and_rfc2047() {
        let raw = mail(
            "--b1\r\n\
Content-Type: text/csv\r\n\
Content-Disposition: attachment; filename*=UTF-8''%ED%95%9C%EA%B8%80.csv\r\n\
\r\n\
a,b\r\n\
--b1\r\n\
Content-Type: text/csv\r\n\
Content-Disposition: attachment;\r\n filename*0*=UTF-8''%EB%B6%84%EA%B8%B0;\r\n filename*1=\" report.csv\"\r\n\
\r\n\
a,b\r\n\
--b1\r\n\
Content-Type: application/pdf; name=\"=?UTF-8?B?6rKs7KCB7IScLnBkZg==?=\"\r\n\
\r\n\
%PDF-1.4\r\n\
--b1\r\n\
Content-Type: text/csv; name=\"C:\\\\Users\\\\me\\\\q.csv\"\r\n\
Content-Disposition: attachment\r\n\
\r\n\
a,b\r\n",
        );
        let p = parse(raw.as_bytes(), 1).unwrap();
        let names: Vec<&str> = p.attachments.iter().map(|a| a.name.as_str()).collect();
        assert_eq!(
            names,
            ["한글.csv", "분기 report.csv", "견적서.pdf", "q.csv"]
        );
        assert_eq!(p.attachments[2].data.as_deref(), Some(&b"%PDF-1.4"[..]));
    }

    #[test]
    fn eml_broken_attachments_warn_instead_of_failing() {
        let raw = mail(
            "--b1\r\n\
Content-Type: text/csv; name=\"bad.csv\"\r\n\
Content-Disposition: attachment; filename=\"bad.csv\"\r\n\
Content-Transfer-Encoding: base64\r\n\
\r\n\
!!!not*base64###\r\n\
--b1\r\n\
Content-Type: multipart/mixed\r\n\
\r\n\
lost\r\n\
--b1\r\n\
Content-Type: multipart/mixed; boundary=\"gone\"\r\n\
\r\n\
never delimited\r\n",
        );
        let p = parse(raw.as_bytes(), 1).unwrap();
        assert_eq!(p.attachments.len(), 1);
        assert!(p.attachments[0].data.is_none());
        assert_eq!(p.warnings.len(), 3, "{:?}", p.warnings);
        assert!(p.warnings[0].contains("bad.csv") && p.warnings[0].contains("base64"));
        assert!(p.warnings[1].contains("no boundary"));
        assert!(p.warnings[2].contains("\"gone\""));
        assert_eq!(p.body.as_deref(), Some("See attached."));
    }

    #[test]
    fn eml_forwarded_message_is_kept_as_an_eml_attachment() {
        let inner = "From: Dan <dan@acme.example>\r\nSubject: Inner\r\n\r\nHi\r\n";
        let raw = mail(&format!(
            "--b1\r\nContent-Type: message/rfc822\r\n\r\n{inner}"
        ));
        let p = parse(raw.as_bytes(), 1).unwrap();
        assert_eq!(p.attachments.len(), 1);
        assert_eq!(p.attachments[0].name, "forwarded message.eml");
        assert_eq!(p.attachments[0].mime, "message/rfc822");
        assert_eq!(
            p.attachments[0].data.as_deref(),
            Some(inner.trim_end().as_bytes())
        );
        assert!(looks_like_email(p.attachments[0].data.as_deref().unwrap()));
    }

    #[test]
    fn plain_text_is_not_mail() {
        assert!(!looks_like_email(
            b"Subject: notes\nThis is just a text file."
        ));
        assert!(looks_like_email(b"From: a@b.c\nSubject: hi\n\nbody"));
    }
}
