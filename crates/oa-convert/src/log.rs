//! Operational logs read without a model: web server access logs (Apache and nginx
//! Common and Combined), syslog (RFC 3164 `Oct 10 13:55:36 host prog[pid]: msg`, RFC 5424
//! and the ISO-timestamped rsyslog form) and logfmt (`key=value key="quoted value"`).
//!
//! Access logs and syslog become a graph here, line by line, each fact citing its file,
//! line and the log's own time:
//!
//! - access: `Client -SENT-> Request -REQUESTED-> Endpoint`, `Request -MADE_BY-> User`,
//!   `Request -USED-> UserAgent`; `status` and `bytes` are integers and `time` keeps the
//!   log's UTC offset (`2000-10-10T13:55:36-07:00`).
//! - syslog: `LogEntry -LOGGED_BY-> Process -RUNS_ON-> Host`, with `severity`, `pid` and
//!   `message`. An RFC 3164 time has no year: it is kept as written (`time_text`), never
//!   turned into a date with a made-up year.
//!
//! logfmt lines are rows of a table; the engine reads them with its table schema
//! induction ([`logfmt_pairs`] splits a line), so repeated short values become entities
//! and types are inferred the way a CSV's are.
//!
//! Secrets never reach the output: URL query values of `token`, `api_key`, `password`,
//! `secret`, `sig`, `session` and the like, `Bearer`/`Basic` credentials, JWTs and URL
//! passwords are replaced with `REDACTED` before a line is parsed ([`redact`]).

use std::borrow::Cow;
use std::collections::HashSet;

use tracing::info;

use crate::graph::{clip_chars, Graph};
use crate::structured::Extracted;
use crate::Locator;

/// Most entries read from one file; the rest are counted in a warning.
pub const MAX_ENTRIES: usize = 500_000;
/// Longest message or request kept as a property, in characters.
const MAX_TEXT: usize = 2_000;
/// Longest name (a user agent, an endpoint), in characters.
const MAX_NAME: usize = 300;
/// Non-empty lines looked at to tell a log from prose.
const SNIFF_LINES: usize = 20;
/// What replaces a secret.
pub const REDACTED: &str = "REDACTED";

/// The line grammar of a log file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Grammar {
    /// Apache or nginx Common or Combined log format.
    Access,
    /// RFC 3164, RFC 5424 or ISO-timestamped syslog.
    Syslog,
    /// `key=value` pairs.
    Logfmt,
}

impl Grammar {
    pub fn name(self) -> &'static str {
        match self {
            Grammar::Access => "access",
            Grammar::Syslog => "syslog",
            Grammar::Logfmt => "logfmt",
        }
    }
}

/// Splits `text` into lines without a copy: `\n`, `\r\n` (and a lone trailing `\r`).
fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l))
}

/// A stack trace or wrapped message line that belongs to the entry above it.
fn is_continuation(l: &str) -> bool {
    l.starts_with([' ', '\t'])
        || l.starts_with("Caused by")
        || l.starts_with("Traceback")
        || l.starts_with("...")
}

/// The grammar of a log, when at least 80% of its first 20 non-empty lines (stack trace
/// lines aside) match one; `None` keeps the text on the prose path.
pub fn grammar(text: &str) -> Option<Grammar> {
    let text = text.trim_start_matches('\u{feff}');
    let (mut n, mut access, mut syslog, mut logfmt) = (0usize, 0usize, 0usize, 0usize);
    for l in lines(text) {
        if l.trim().is_empty() {
            continue;
        }
        if n > 0 && is_continuation(l) {
            continue;
        }
        n += 1;
        if parse_access(l).is_some() {
            access += 1;
        } else if parse_syslog(l).is_some() {
            syslog += 1;
        } else if logfmt_pairs(l).is_some_and(|p| p.len() >= 2) {
            logfmt += 1;
        }
        if n == SNIFF_LINES {
            break;
        }
    }
    let (best, g) = [
        (access, Grammar::Access),
        (syslog, Grammar::Syslog),
        (logfmt, Grammar::Logfmt),
    ]
    .into_iter()
    .max_by_key(|(c, _)| *c)?;
    (n > 0 && best * 5 >= n * 4).then_some(g)
}

/// True when `head` (a decoded text, BOM and leading blanks removed) is a log.
pub(crate) fn sniff(head: &str) -> bool {
    grammar(head).is_some()
}

// ---------------------------------------------------------------------------------------
// Secrets
// ---------------------------------------------------------------------------------------

/// True for a key whose value is a credential. `in_query` widens it to the short names
/// that mean a credential in a URL query (`key`, `sig`) but often not elsewhere.
fn sensitive(key: &str, in_query: bool) -> bool {
    // Keys are ASCII and at most 64 bytes ([`secrets`]): folded on the stack.
    let mut buf = [0u8; 64];
    let kb = key.as_bytes();
    if kb.len() > buf.len() {
        return false;
    }
    for (d, &c) in buf.iter_mut().zip(kb) {
        *d = if c == b'-' {
            b'_'
        } else {
            c.to_ascii_lowercase()
        };
    }
    let k = std::str::from_utf8(&buf[..kb.len()]).unwrap_or("");
    let k = k.strip_prefix("x_").unwrap_or(k);
    matches!(
        k,
        "token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "auth_token"
            | "api_key"
            | "apikey"
            | "password"
            | "passwd"
            | "pwd"
            | "secret"
            | "client_secret"
            | "authorization"
            | "auth"
            | "sig"
            | "signature"
            | "session"
            | "session_id"
            | "sessionid"
            | "private_key"
            | "credentials"
    ) || k.ends_with("_token")
        || k.ends_with("_secret")
        || k.ends_with("_password")
        || k.ends_with("_api_key")
        || k.ends_with("apikey")
        || (in_query && matches!(k, "key" | "code_verifier" | "x_amz_signature"))
}

fn is_key_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.')
}

/// End of a value starting at `i`: a quoted value runs to its closing quote, a bare one
/// to a space, a line break, `&`, `#`, `"`, `,` or `;`. A backslash escapes the byte after it.
fn value_end(b: &[u8], i: usize) -> (usize, usize) {
    if b.get(i) == Some(&b'"') {
        let mut j = i + 1;
        while j < b.len() && b[j] != b'"' {
            j += if b[j] == b'\\' { 2 } else { 1 };
        }
        return (i + 1, j.min(b.len()));
    }
    let mut j = i;
    while j < b.len()
        && !matches!(
            b[j],
            b' ' | b'\t' | b'\n' | b'\r' | b'&' | b'#' | b'"' | b',' | b';' | b'\''
        )
    {
        j += if b[j] == b'\\' { 2 } else { 1 };
    }
    (i, j.min(b.len()))
}

/// The byte ranges of every secret in `s`, in order.
fn secrets(s: &str) -> Vec<(usize, usize)> {
    let b = s.as_bytes();
    let mut out: Vec<(usize, usize)> = Vec::new();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            // `key=value`: the key ends here.
            b'=' => {
                let mut k = i;
                while k > 0 && i - k < 64 && is_key_byte(b[k - 1]) {
                    k -= 1;
                }
                let at_boundary = k == 0 || !is_key_byte(b[k - 1]);
                if k < i && at_boundary {
                    let in_query = k > 0 && matches!(b[k - 1], b'?' | b'&' | b';');
                    if sensitive(&s[k..i], in_query) {
                        let (vs, ve) = value_end(b, i + 1);
                        if ve > vs && &s[vs..ve] != "-" && &s[vs..ve] != REDACTED {
                            out.push((vs, ve));
                            i = ve;
                            continue;
                        }
                    }
                }
            }
            // `Bearer <token>`, `Basic <base64>`.
            b'B' | b'b' if k_word(b, i, b"bearer ") || k_word(b, i, b"basic ") => {
                let start = i + if b[i + 1].eq_ignore_ascii_case(&b'e') {
                    7
                } else {
                    6
                };
                let mut j = start;
                while j < b.len()
                    && (b[j].is_ascii_alphanumeric()
                        || matches!(b[j], b'-' | b'_' | b'.' | b'~' | b'+' | b'/' | b'='))
                {
                    j += 1;
                }
                if j - start >= 8 {
                    out.push((start, j));
                    i = j;
                    continue;
                }
            }
            // A JWT: `eyJ...`.`...`.`...`
            b'e' if b[i..].starts_with(b"eyJ") && (i == 0 || !is_key_byte(b[i - 1])) => {
                let mut j = i;
                let mut dots = 0;
                while j < b.len()
                    && (b[j].is_ascii_alphanumeric() || matches!(b[j], b'-' | b'_' | b'.'))
                {
                    dots += usize::from(b[j] == b'.');
                    j += 1;
                }
                if dots >= 2 && j - i >= 20 {
                    out.push((i, j));
                    i = j;
                    continue;
                }
            }
            // `scheme://user:password@host`.
            b':' if b[i..].starts_with(b"://") => {
                let auth_start = i + 3;
                let mut j = auth_start;
                let mut colon = None;
                while j < b.len() && !matches!(b[j], b'/' | b' ' | b'"' | b'?' | b'#' | b'@') {
                    if b[j] == b':' && colon.is_none() {
                        colon = Some(j);
                    }
                    j += 1;
                }
                if let (Some(c), Some(b'@')) = (colon, b.get(j)) {
                    if j > c + 1 {
                        out.push((c + 1, j));
                    }
                    i = j;
                    continue;
                }
                i += 3;
                continue;
            }
            _ => {}
        }
        i += 1;
    }
    out
}

/// `b[i..]` starts with the lowercase `word`, case-insensitively, at a word boundary.
fn k_word(b: &[u8], i: usize, word: &[u8]) -> bool {
    (i == 0 || !b[i - 1].is_ascii_alphanumeric())
        && b.len() >= i + word.len()
        && b[i..i + word.len()].eq_ignore_ascii_case(word)
}

/// `s` with every secret value replaced by [`REDACTED`], and how many were replaced.
/// Borrows `s` when it holds none.
pub fn redact(s: &str) -> (Cow<'_, str>, usize) {
    // Cheap first: a line without `=`, `Bearer`/`Basic`, a JWT or a URL has no secret.
    let b = s.as_bytes();
    if !b
        .iter()
        .any(|&c| matches!(c, b'=' | b'B' | b'b' | b'e' | b':'))
    {
        return (Cow::Borrowed(s), 0);
    }
    let found = secrets(s);
    if found.is_empty() {
        return (Cow::Borrowed(s), 0);
    }
    let mut out = String::with_capacity(s.len());
    let mut at = 0;
    for &(a, z) in &found {
        out.push_str(&s[at..a]);
        out.push_str(REDACTED);
        at = z;
    }
    out.push_str(&s[at..]);
    (Cow::Owned(out), found.len())
}

// ---------------------------------------------------------------------------------------
// Access logs
// ---------------------------------------------------------------------------------------

/// One access log line, borrowed from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Access<'a> {
    pub client: &'a str,
    pub ident: &'a str,
    pub user: &'a str,
    /// `2000-10-10T13:55:36-07:00`.
    pub time: String,
    /// As written: `10/Oct/2000:13:55:36 -0700`.
    pub time_raw: &'a str,
    /// The request line inside its quotes: `GET /a?b=1 HTTP/1.1`.
    pub request: &'a str,
    pub status: u16,
    pub bytes: Option<u64>,
    pub referrer: Option<&'a str>,
    pub agent: Option<&'a str>,
}

/// The next space-separated token of `s` and the rest after one space.
fn token(s: &str) -> Option<(&str, &str)> {
    let i = s.find(' ')?;
    Some((&s[..i], &s[i + 1..]))
}

/// A quoted field (`"..."`, `\"` escapes) and the rest after it.
fn quoted(s: &str) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    if b.first() != Some(&b'"') {
        return None;
    }
    let mut j = 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'"' => return Some((&s[1..j], &s[j + 1..])),
            _ => j += 1,
        }
    }
    None
}

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

fn month(s: &str) -> Option<u32> {
    MONTHS
        .iter()
        .position(|m| m.eq_ignore_ascii_case(s))
        .map(|i| i as u32 + 1)
}

fn digits(s: &str, n: usize) -> Option<u32> {
    (s.len() == n && s.bytes().all(|b| b.is_ascii_digit()))
        .then(|| s.parse().ok())
        .flatten()
}

/// `10/Oct/2000:13:55:36 -0700` as `2000-10-10T13:55:36-07:00`.
pub fn access_time(s: &str) -> Option<String> {
    let (date, zone) = s.split_once(' ')?;
    let mut p = date.splitn(4, [':', '/']);
    let (d, mo, y, rest) = (p.next()?, p.next()?, p.next()?, p.next()?);
    let mut t = rest.split(':');
    let (h, mi, se) = (t.next()?, t.next()?, t.next()?);
    if t.next().is_some() {
        return None;
    }
    let (d, mo, y) = (digits(d, 2)?, month(mo)?, digits(y, 4)?);
    let (h, mi) = (digits(h, 2)?, digits(mi, 2)?);
    // Seconds may carry a fraction (`36.123`).
    let (s_int, frac) = se.split_once('.').unwrap_or((se, ""));
    let s_int = digits(s_int, 2)?;
    if !(1..=31).contains(&d) || h > 23 || mi > 59 || s_int > 60 {
        return None;
    }
    if !frac.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let zb = zone.as_bytes();
    let offset = if zone == "Z" {
        "Z".to_string()
    } else if zb.len() == 5
        && matches!(zb[0], b'+' | b'-')
        && zone[1..].bytes().all(|b| b.is_ascii_digit())
    {
        format!("{}{}:{}", &zone[..1], &zone[1..3], &zone[3..])
    } else {
        return None;
    };
    let frac = if frac.is_empty() {
        String::new()
    } else {
        format!(".{frac}")
    };
    Some(format!(
        "{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s_int:02}{frac}{offset}"
    ))
}

/// A client address or host name: letters, digits, `.`, `:`, `-`, `_`, `%`.
fn is_host(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 255
        && s.bytes().all(|b| {
            b.is_ascii_alphanumeric() || matches!(b, b'.' | b':' | b'-' | b'_' | b'%' | b'[' | b']')
        })
}

/// Parses an Apache/nginx Common or Combined log line.
pub fn parse_access(l: &str) -> Option<Access<'_>> {
    let (client, rest) = token(l)?;
    if !is_host(client) {
        return None;
    }
    let (ident, rest) = token(rest)?;
    let (user, rest) = token(rest)?;
    if ident.is_empty() || user.is_empty() {
        return None;
    }
    let rest = rest.strip_prefix('[')?;
    let close = rest.find(']')?;
    let time_raw = &rest[..close];
    let time = access_time(time_raw)?;
    let rest = rest[close + 1..].strip_prefix(' ')?;
    let (request, rest) = quoted(rest)?;
    let rest = rest.strip_prefix(' ')?;
    let (status, rest) = match rest.find(' ') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let status: u16 = digits(status, 3)?.try_into().ok()?;
    let (bytes, rest) = match rest.find(' ') {
        Some(i) => (&rest[..i], &rest[i + 1..]),
        None => (rest, ""),
    };
    let bytes = match bytes {
        "-" => None,
        b if !b.is_empty() && b.len() <= 20 && b.bytes().all(|c| c.is_ascii_digit()) => {
            b.parse().ok()
        }
        _ => return None,
    };
    let (referrer, agent) = match quoted(rest) {
        Some((r, rest)) => {
            let agent = rest.strip_prefix(' ').and_then(quoted).map(|(a, _)| a);
            (Some(r), agent)
        }
        None => (None, None),
    };
    fn dash(s: Option<&str>) -> Option<&str> {
        s.filter(|s| !s.is_empty() && *s != "-")
    }
    Some(Access {
        client,
        ident,
        user,
        time,
        time_raw,
        request,
        status,
        bytes,
        referrer: dash(referrer),
        agent: dash(agent),
    })
}

/// `GET /a/b?c=1 HTTP/1.1` as method, path without the query, query and protocol.
fn split_request(r: &str) -> Option<(&str, &str, Option<&str>, Option<&str>)> {
    let mut p = r.split(' ').filter(|s| !s.is_empty());
    let method = p.next()?;
    let target = p.next()?;
    let proto = p.next();
    if p.next().is_some()
        || method.len() > 16
        || !method
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b == b'-' || b == b'_')
    {
        return None;
    }
    let target = target.split('#').next().unwrap_or(target);
    let (path, query) = match target.split_once('?') {
        Some((p, q)) => (p, (!q.is_empty()).then_some(q)),
        None => (target, None),
    };
    Some((method, path, query, proto))
}

// ---------------------------------------------------------------------------------------
// Syslog
// ---------------------------------------------------------------------------------------

/// One syslog line, borrowed from it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Syslog<'a> {
    pub pri: Option<u8>,
    /// The time as written.
    pub time: Option<&'a str>,
    /// True when `time` is an ISO 8601 date and time (RFC 5424, rsyslog); false for an
    /// RFC 3164 time, which has no year.
    pub dated: bool,
    pub host: Option<&'a str>,
    pub app: Option<&'a str>,
    pub pid: Option<&'a str>,
    pub msgid: Option<&'a str>,
    pub structured: Option<&'a str>,
    pub message: &'a str,
}

/// `<PRI>` at the start of a line, 0 to 191.
fn pri(l: &str) -> (Option<u8>, &str) {
    if let Some(r) = l.strip_prefix('<') {
        if let Some(i) = r.find('>') {
            if (1..=3).contains(&i) {
                if let Ok(p) = r[..i].parse::<u8>() {
                    if p <= 191 {
                        return (Some(p), &r[i + 1..]);
                    }
                }
            }
        }
    }
    (None, l)
}

/// `2003-10-11T22:14:15.003Z`, `2003-08-24T05:14:15.000003-07:00` or without an offset.
pub fn is_iso_datetime(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() < 19 || !matches!(b[10], b'T' | b't' | b' ') {
        return false;
    }
    let d = |r: std::ops::Range<usize>| b[r].iter().all(u8::is_ascii_digit);
    if !(d(0..4) && b[4] == b'-' && d(5..7) && b[7] == b'-' && d(8..10)) {
        return false;
    }
    if !(d(11..13) && b[13] == b':' && d(14..16) && b[16] == b':' && d(17..19)) {
        return false;
    }
    let mut rest = &s[19..];
    if let Some(f) = rest.strip_prefix('.') {
        let n = f.bytes().take_while(u8::is_ascii_digit).count();
        if n == 0 {
            return false;
        }
        rest = &f[n..];
    }
    let rb = rest.as_bytes();
    rest.is_empty()
        || rest == "Z"
        || rest == "z"
        || (rb.len() == 6
            && matches!(rb[0], b'+' | b'-')
            && rb[1..3].iter().all(u8::is_ascii_digit)
            && rb[3] == b':'
            && rb[4..6].iter().all(u8::is_ascii_digit))
}

/// An RFC 3164 time at the start of `s`: `Oct 10 13:55:36` or `Oct  1 13:55:36`.
fn bsd_time(s: &str) -> Option<(&str, &str)> {
    let b = s.as_bytes();
    if b.len() < 15 || !b[..15].is_ascii() {
        return None;
    }
    month(&s[..3])?;
    let day = s[4..6].trim_start();
    if b[3] != b' ' || day.is_empty() || !day.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let ok = b[6] == b' '
        && b[7..9].iter().all(u8::is_ascii_digit)
        && b[9] == b':'
        && b[10..12].iter().all(u8::is_ascii_digit)
        && b[12] == b':'
        && b[13..15].iter().all(u8::is_ascii_digit);
    if !ok {
        return None;
    }
    let mut end = 15;
    // `.123` milliseconds some daemons add.
    if b.get(15) == Some(&b'.') {
        end = 16 + b[16..].iter().take_while(|c| c.is_ascii_digit()).count();
    }
    Some((&s[..end], s[end..].strip_prefix(' ')?))
}

/// A tag (`sshd[123]:`, `kernel:`, `CRON[9]:`) at the start of `s`: program, pid, message.
fn tag(s: &str) -> Option<(&str, Option<&str>, &str)> {
    let end = s.find([':', '[', ' '])?;
    let app = &s[..end];
    if app.is_empty()
        || app.len() > 64
        || !app
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'/' | b'@'))
    {
        return None;
    }
    let rest = &s[end..];
    let (pid, rest) = match rest.strip_prefix('[') {
        Some(r) => {
            let j = r.find(']')?;
            (Some(&r[..j]), &r[j + 1..])
        }
        None => (None, rest),
    };
    let msg = rest.strip_prefix(':')?;
    Some((app, pid, msg.strip_prefix(' ').unwrap_or(msg)))
}

fn nil(s: &str) -> Option<&str> {
    (s != "-" && !s.is_empty()).then_some(s)
}

/// RFC 5424 structured data: `-` or `[id k="v"]...`, and the rest after it.
fn structured_data(s: &str) -> Option<(Option<&str>, &str)> {
    if let Some(r) = s.strip_prefix('-') {
        return Some((None, r.strip_prefix(' ').unwrap_or(r)));
    }
    let b = s.as_bytes();
    if b.first() != Some(&b'[') {
        return None;
    }
    let (mut j, mut in_q, mut depth) = (0usize, false, 0i32);
    while j < b.len() {
        match b[j] {
            b'\\' if in_q => j += 1,
            b'"' => in_q = !in_q,
            b'[' if !in_q => depth += 1,
            b']' if !in_q => {
                depth -= 1;
                if depth == 0 && b.get(j + 1) != Some(&b'[') {
                    let rest = &s[j + 1..];
                    return Some((Some(&s[..=j]), rest.strip_prefix(' ').unwrap_or(rest)));
                }
            }
            _ => {}
        }
        j += 1;
    }
    None
}

/// Parses an RFC 5424, RFC 3164 or ISO-timestamped syslog line.
pub fn parse_syslog(l: &str) -> Option<Syslog<'_>> {
    let (pri, rest) = pri(l);
    // RFC 5424: `<PRI>1 TIMESTAMP HOST APP PROCID MSGID SD MSG`.
    if pri.is_some() {
        if let Some(r) = rest.strip_prefix("1 ") {
            let (time, r) = token(r)?;
            let (host, r) = token(r)?;
            let (app, r) = token(r)?;
            let (procid, r) = token(r)?;
            let (msgid, r) = match token(r) {
                Some(x) => x,
                None => (r, ""),
            };
            if time != "-" && !is_iso_datetime(time) {
                return None;
            }
            let (sd, msg) = structured_data(r).unwrap_or((None, r));
            let msg = msg.strip_prefix('\u{feff}').unwrap_or(msg);
            return Some(Syslog {
                pri,
                time: nil(time),
                dated: time != "-",
                host: nil(host),
                app: nil(app),
                pid: nil(procid),
                msgid: nil(msgid),
                structured: sd,
                message: msg,
            });
        }
    }
    // RFC 3164 (`Oct 10 13:55:36`) or ISO (`2024-01-05T10:00:00+09:00`) time, then host.
    let (time, dated, r) = match bsd_time(rest) {
        Some((t, r)) => (t, false, r),
        None => {
            let (t, r) = token(rest)?;
            if !is_iso_datetime(t) {
                return None;
            }
            (t, true, r)
        }
    };
    let (host, r) = token(r)?;
    if !is_host(host) {
        return None;
    }
    let (app, pid, message) = match tag(r) {
        Some(x) => (Some(x.0), x.1, x.2),
        None => (None, None, r),
    };
    Some(Syslog {
        pri,
        time: Some(time),
        dated,
        host: Some(host),
        app,
        pid,
        msgid: None,
        structured: None,
        message,
    })
}

const SEVERITIES: [&str; 8] = [
    "emergency",
    "alert",
    "critical",
    "error",
    "warning",
    "notice",
    "info",
    "debug",
];

const FACILITIES: [&str; 24] = [
    "kern",
    "user",
    "mail",
    "daemon",
    "auth",
    "syslog",
    "lpr",
    "news",
    "uucp",
    "cron",
    "authpriv",
    "ftp",
    "ntp",
    "security",
    "console",
    "solaris-cron",
    "local0",
    "local1",
    "local2",
    "local3",
    "local4",
    "local5",
    "local6",
    "local7",
];

/// The severity a message states with its first word (`ERROR`, `[WARN]`, `info:`).
fn message_severity(m: &str) -> Option<&'static str> {
    let m = m.trim_start_matches(['[', '<', '(', ' ']);
    let n = m.bytes().take_while(u8::is_ascii_alphabetic).count();
    if n == 0 || n > 9 {
        return None;
    }
    let after = m.as_bytes().get(n).copied();
    if !matches!(
        after,
        None | Some(b':' | b']' | b' ' | b'>' | b')' | b'|' | b'-')
    ) {
        return None;
    }
    let w = &m[..n];
    // `Error` and `ERROR` name a level; a lowercase word only when a colon follows.
    let lower = w.bytes().all(|b| b.is_ascii_lowercase());
    if lower && after != Some(b':') {
        return None;
    }
    Some(match w.to_ascii_uppercase().as_str() {
        "EMERG" | "EMERGENCY" | "PANIC" => "emergency",
        "ALERT" => "alert",
        "FATAL" | "CRIT" | "CRITICAL" | "SEVERE" => "critical",
        "ERROR" | "ERR" => "error",
        "WARN" | "WARNING" => "warning",
        "NOTICE" => "notice",
        "INFO" => "info",
        "DEBUG" | "TRACE" => "debug",
        _ => return None,
    })
}

// ---------------------------------------------------------------------------------------
// logfmt
// ---------------------------------------------------------------------------------------

/// One `key=value` pair of a logfmt line, as byte ranges of the line. `value` excludes the
/// quotes of a quoted value; `quoted` says it had them (its `\"` escapes are kept).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pair {
    pub key: (usize, usize),
    pub value: (usize, usize),
    pub quoted: bool,
}

/// The pairs of a logfmt line, or `None` when anything in it is not `key=value`.
pub fn logfmt_pairs(l: &str) -> Option<Vec<Pair>> {
    let b = l.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    loop {
        while i < b.len() && (b[i] == b' ' || b[i] == b'\t') {
            i += 1;
        }
        if i >= b.len() {
            break;
        }
        let ks = i;
        if !(b[i].is_ascii_alphabetic() || b[i] == b'_' || b[i] == b'@') {
            return None;
        }
        while i < b.len() && !matches!(b[i], b'=' | b' ' | b'\t' | b'"') {
            i += 1;
        }
        if i >= b.len() || b[i] != b'=' || i - ks > 64 {
            return None;
        }
        let key = (ks, i);
        i += 1;
        let (value, quoted) = if b.get(i) == Some(&b'"') {
            let vs = i + 1;
            let mut j = vs;
            while j < b.len() && b[j] != b'"' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            if j >= b.len() {
                return None;
            }
            i = j + 1;
            ((vs, j), true)
        } else {
            let vs = i;
            while i < b.len() && b[i] != b' ' && b[i] != b'\t' {
                if b[i] == b'"' || b[i] == b'=' && i == vs {
                    return None;
                }
                i += 1;
            }
            ((vs, i), false)
        };
        if i < b.len() && b[i] != b' ' && b[i] != b'\t' {
            return None;
        }
        out.push(Pair { key, value, quoted });
    }
    (!out.is_empty()).then_some(out)
}

/// The value of a quoted logfmt value with its `\"` and `\\` escapes undone.
pub fn unescape(v: &str) -> Cow<'_, str> {
    if !v.contains('\\') {
        return Cow::Borrowed(v);
    }
    let mut out = String::with_capacity(v.len());
    let mut it = v.chars();
    while let Some(c) = it.next() {
        if c == '\\' {
            match it.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    Cow::Owned(out)
}

/// Keys that hold a logfmt line's time.
pub const TIME_KEYS: &[&str] = &[
    "time",
    "ts",
    "timestamp",
    "@timestamp",
    "t",
    "datetime",
    "date",
    "when",
];

// ---------------------------------------------------------------------------------------
// Graph
// ---------------------------------------------------------------------------------------

/// What reading a log file met besides its entries.
#[derive(Debug, Default)]
struct Tally {
    entries: usize,
    unmatched: usize,
    first_unmatched: Option<u32>,
    joined: usize,
    redacted: usize,
    undated: usize,
    truncated: usize,
}

impl Tally {
    fn miss(&mut self, line: u32) {
        self.unmatched += 1;
        self.first_unmatched.get_or_insert(line);
    }
}

fn line_no(i: usize) -> u32 {
    u32::try_from(i + 1).unwrap_or(u32::MAX)
}

/// Reads an access log or syslog file into a graph, each fact citing its file, line and
/// time. Fails with [`crate::Error::Empty`] when no line is a log entry (or the file is
/// logfmt, which the engine reads as a table), so the caller reads it as plain text.
pub(crate) fn convert(text: &str, file: Option<&str>) -> crate::Result<Extracted> {
    let text = text.trim_start_matches('\u{feff}');
    let Some(g) = grammar(text).filter(|g| *g != Grammar::Logfmt) else {
        return Err(crate::Error::Empty("log"));
    };
    let name = file.filter(|f| !f.is_empty()).unwrap_or("log");
    let mut t = Tally::default();
    let graph = match g {
        Grammar::Access => access_graph(text, name, &mut t),
        _ => syslog_graph(text, name, &mut t),
    };
    let mut graph = graph;
    if graph.is_empty() {
        return Err(crate::Error::Empty("log"));
    }
    if t.unmatched > 0 {
        graph.warn(format!(
            "{} log lines did not match the {} format and were not read (first at line {})",
            t.unmatched,
            g.name(),
            t.first_unmatched.unwrap_or(0)
        ));
    }
    if t.truncated > 0 {
        graph.warn(format!(
            "{} log entries dropped past the limit of {MAX_ENTRIES}",
            t.truncated
        ));
    }
    if t.undated > 0 {
        graph.note(format!(
            "{} syslog lines (RFC 3164) have no year: their time is kept as written in `time_text`, not as a datetime",
            t.undated
        ));
    }
    if t.redacted > 0 {
        graph.note(format!(
            "{} secret values (tokens, keys, passwords, signatures, sessions, credentials) replaced with {REDACTED}",
            t.redacted
        ));
    }
    if t.joined > 0 {
        graph.note(format!(
            "{} continuation lines (stack traces, wrapped messages) joined to the message of the entry above",
            t.joined
        ));
    }
    info!(
        file = name,
        grammar = g.name(),
        entries = t.entries,
        unmatched = t.unmatched,
        joined = t.joined,
        redacted = t.redacted,
        undated = t.undated,
        truncated = t.truncated,
        nodes = graph.nodes.len(),
        edges = graph.edges.len(),
        "log read"
    );
    Ok(Extracted {
        graph,
        prose: Vec::new(),
        title: Some(name.rsplit(['/', '\\']).next().unwrap_or(name).to_string()),
    })
}

fn access_graph(text: &str, file: &str, t: &mut Tally) -> Graph {
    let mut g = Graph::default();
    // Shared nodes (a client, an endpoint) cite the line where they first appear; each
    // request has its own edges. Citing every line would rescan up to 64 citations each.
    let mut seen: HashSet<String> = HashSet::new();
    for (i, raw) in lines(text).enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let n = line_no(i);
        let (line, hidden) = redact(raw);
        let Some(a) = parse_access(&line) else {
            t.miss(n);
            continue;
        };
        if t.entries >= MAX_ENTRIES {
            t.truncated += 1;
            continue;
        }
        t.entries += 1;
        t.redacted += hidden;
        let at = Locator {
            line: Some(n),
            timestamp: Some(a.time.clone()),
            ..Locator::default()
        };
        let q: &str = &line;
        let rk = format!("req:{n}");
        let req = g.node(rk, "Request", &format!("{file}:{n}"), &at, q);
        g.prop(&req, "time", a.time.as_str());
        g.prop(&req, "status", u64::from(a.status));
        if let Some(b) = a.bytes {
            g.prop(&req, "bytes", b);
        }
        g.prop(&req, "client", a.client);
        if let Some(r) = a.referrer {
            g.prop(&req, "referrer", clip_chars(r, MAX_TEXT));
        }
        match split_request(a.request) {
            Some((method, path, query, proto)) => {
                g.prop(&req, "method", method);
                g.prop(&req, "path", clip_chars(path, MAX_TEXT));
                if let Some(qs) = query {
                    g.prop(&req, "query", clip_chars(qs, MAX_TEXT));
                }
                if let Some(p) = proto {
                    g.prop(&req, "protocol", p);
                }
                let ep_name = clip_chars(&format!("{method} {path}"), MAX_NAME);
                let ek = format!("ep:{ep_name}");
                if seen.insert(ek.clone()) {
                    g.node(ek.as_str(), "Endpoint", &ep_name, &at, q);
                    g.prop(&ek, "method", method);
                    g.prop(&ek, "path", clip_chars(path, MAX_TEXT));
                }
                g.edge("REQUESTED", &req, &ek, &at, q);
            }
            None => g.prop(&req, "request", clip_chars(a.request, MAX_TEXT)),
        }
        let ck = format!("client:{}", a.client);
        if seen.insert(ck.clone()) {
            g.node(ck.as_str(), "Client", a.client, &at, q);
            g.prop(&ck, "address", a.client);
        }
        g.edge("SENT", &ck, &req, &at, q);
        if a.user != "-" {
            g.prop(&req, "user", a.user);
            let uk = format!("user:{}", a.user);
            if seen.insert(uk.clone()) {
                g.node(uk.as_str(), "User", a.user, &at, q);
            }
            g.edge("MADE_BY", &req, &uk, &at, q);
        }
        if let Some(ua) = a.agent {
            let ua = clip_chars(ua, MAX_NAME);
            let ak = format!("ua:{ua}");
            if seen.insert(ak.clone()) {
                g.node(ak.as_str(), "UserAgent", &ua, &at, q);
            }
            g.edge("USED", &req, &ak, &at, q);
        }
    }
    g
}

/// An open syslog entry: its key and its message so far.
struct Open {
    key: String,
    message: String,
}

fn syslog_graph(text: &str, file: &str, t: &mut Tally) -> Graph {
    let mut g = Graph::default();
    let mut seen: HashSet<String> = HashSet::new();
    let mut open: Option<Open> = None;
    let close = |g: &mut Graph, open: &mut Option<Open>| {
        if let Some(o) = open.take() {
            g.prop(
                &o.key,
                "message",
                clip_chars(o.message.trim_end(), MAX_TEXT),
            );
        }
    };
    for (i, raw) in lines(text).enumerate() {
        if raw.trim().is_empty() {
            continue;
        }
        let n = line_no(i);
        let (line, hidden) = redact(raw);
        let Some(s) = parse_syslog(&line) else {
            match open.as_mut() {
                Some(o) if is_continuation(&line) => {
                    if o.message.len() < MAX_TEXT * 4 {
                        o.message.push('\n');
                        o.message.push_str(&line);
                    }
                    t.redacted += hidden;
                    t.joined += 1;
                }
                _ => t.miss(n),
            }
            continue;
        };
        close(&mut g, &mut open);
        if t.entries >= MAX_ENTRIES {
            t.truncated += 1;
            continue;
        }
        t.entries += 1;
        t.redacted += hidden;
        if s.time.is_some() && !s.dated {
            t.undated += 1;
        }
        let at = Locator {
            line: Some(n),
            timestamp: s.time.map(str::to_string),
            ..Locator::default()
        };
        let q: &str = &line;
        let ek = format!("entry:{n}");
        g.node(ek.as_str(), "LogEntry", &format!("{file}:{n}"), &at, q);
        match (s.time, s.dated) {
            (Some(tm), true) => g.prop(&ek, "time", tm),
            (Some(tm), false) => g.prop(&ek, "time_text", tm),
            _ => {}
        }
        let severity = s
            .pri
            .map(|p| SEVERITIES[usize::from(p % 8)])
            .or_else(|| message_severity(s.message));
        if let Some(sev) = severity {
            g.prop(&ek, "severity", sev);
        }
        if let Some(p) = s.pri {
            if let Some(f) = FACILITIES.get(usize::from(p / 8)) {
                g.prop(&ek, "facility", *f);
            }
        }
        if let Some(pid) = s.pid {
            match pid.parse::<u64>() {
                Ok(v) => g.prop(&ek, "pid", v),
                Err(_) => g.prop(&ek, "pid", pid),
            }
        }
        if let Some(m) = s.msgid {
            g.prop(&ek, "msgid", m);
        }
        if let Some(sd) = s.structured {
            g.prop(&ek, "structured_data", clip_chars(sd, MAX_TEXT));
        }
        if let Some(h) = s.host {
            g.prop(&ek, "host", h);
        }
        let hk = s.host.map(|h| format!("host:{h}"));
        if let (Some(hk), Some(h)) = (&hk, s.host) {
            if seen.insert(hk.clone()) {
                g.node(hk.as_str(), "Host", h, &at, q);
            }
        }
        if let Some(app) = s.app {
            g.prop(&ek, "program", app);
            let pk = format!("proc:{}/{app}", s.host.unwrap_or(""));
            if seen.insert(pk.clone()) {
                g.node(pk.as_str(), "Process", app, &at, q);
                if let Some(hk) = &hk {
                    g.edge("RUNS_ON", &pk, hk, &at, q);
                }
            }
            g.edge("LOGGED_BY", &ek, &pk, &at, q);
        } else if let Some(hk) = &hk {
            // No program named: the entry is still tied to its host.
            g.edge("LOGGED_ON", &ek, hk, &at, q);
        }
        open = Some(Open {
            key: ek,
            message: s.message.to_string(),
        });
    }
    close(&mut g, &mut open);
    g
}

#[cfg(test)]
mod tests {
    use super::*;

    const ACCESS: &str = "127.0.0.1 - frank [10/Oct/2000:13:55:36 -0700] \"GET /apache_pb.gif?token=abc123&page=2 HTTP/1.0\" 200 2326 \"http://www.example.com/start.html\" \"Mozilla/4.08 [en] (Win98; I ;Nav)\"\n\
        10.0.0.2 - - [10/Oct/2000:13:56:01 +0900] \"POST /api/login HTTP/1.1\" 302 - \"-\" \"curl/8.4.0\"\n\
        10.0.0.2 - - [10/Oct/2000:13:57:00 +0000] \"GET /health HTTP/1.1\" 204 0\n";

    #[test]
    fn log_access_lines_parse() {
        let a = parse_access(ACCESS.lines().next().unwrap()).unwrap();
        assert_eq!(a.client, "127.0.0.1");
        assert_eq!(a.user, "frank");
        assert_eq!(a.time, "2000-10-10T13:55:36-07:00");
        assert_eq!(a.status, 200);
        assert_eq!(a.bytes, Some(2326));
        assert_eq!(a.referrer, Some("http://www.example.com/start.html"));
        assert_eq!(a.agent, Some("Mozilla/4.08 [en] (Win98; I ;Nav)"));
        let b = parse_access(ACCESS.lines().nth(1).unwrap()).unwrap();
        assert_eq!((b.bytes, b.referrer), (None, None));
        let c = parse_access(ACCESS.lines().nth(2).unwrap()).unwrap();
        assert_eq!((c.status, c.agent), (204, None));
        assert_eq!(
            split_request("GET /a/b?c=1#x HTTP/2.0"),
            Some(("GET", "/a/b", Some("c=1"), Some("HTTP/2.0")))
        );
        assert_eq!(split_request("\\x16\\x03\\x01"), None);
        // Prose with an address in it is not an access line.
        assert!(parse_access("Our server 10.0.0.1 went down [yesterday] at noon").is_none());
        assert_eq!(
            access_time("31/Dec/2024:23:59:59 +0530").as_deref(),
            Some("2024-12-31T23:59:59+05:30")
        );
        assert_eq!(access_time("32/Dec/2024:23:59:59 +0530"), None);
        assert_eq!(access_time("10/Foo/2024:23:59:59 +0530"), None);
    }

    #[test]
    fn log_syslog_lines_parse() {
        let s = parse_syslog("Oct 10 13:55:36 web01 sshd[4721]: Accepted publickey for deploy")
            .unwrap();
        assert_eq!(s.time, Some("Oct 10 13:55:36"));
        assert!(!s.dated);
        assert_eq!(
            (s.host, s.app, s.pid),
            (Some("web01"), Some("sshd"), Some("4721"))
        );
        assert_eq!(s.message, "Accepted publickey for deploy");
        let s = parse_syslog("Oct  1 03:00:01 web01 kernel: ERROR disk full").unwrap();
        assert_eq!((s.app, s.pid), (Some("kernel"), None));
        assert_eq!(message_severity(s.message), Some("error"));
        let s = parse_syslog(
            "<165>1 2003-10-11T22:14:15.003Z mymachine.example.com evntslog - ID47 [exampleSDID@32473 iut=\"3\" eventSource=\"Application\"] An application event",
        )
        .unwrap();
        assert!(s.dated);
        assert_eq!(s.pri, Some(165));
        assert_eq!(SEVERITIES[165 % 8], "notice");
        assert_eq!(FACILITIES[165 / 8], "local4");
        assert_eq!(
            (s.app, s.pid, s.msgid),
            (Some("evntslog"), None, Some("ID47"))
        );
        assert_eq!(
            s.structured,
            Some("[exampleSDID@32473 iut=\"3\" eventSource=\"Application\"]")
        );
        assert_eq!(s.message, "An application event");
        let s = parse_syslog("<34>1 2003-10-11T22:14:15.003-07:00 host su - - - 'su root' failed")
            .unwrap();
        assert_eq!((s.structured, s.message), (None, "'su root' failed"));
        let s = parse_syslog("2024-01-05T10:00:00.123456+09:00 api-1 nginx[88]: started").unwrap();
        assert!(s.dated);
        assert_eq!(s.app, Some("nginx"));
        assert!(parse_syslog("October 10 we met at the office").is_none());
        assert_eq!(message_severity("[WARN] slow"), Some("warning"));
        assert_eq!(message_severity("Warning: low disk"), Some("warning"));
        assert_eq!(message_severity("info: up"), Some("info"));
        assert_eq!(message_severity("information follows"), None);
        assert_eq!(message_severity("error rate fell"), None);
    }

    #[test]
    fn log_logfmt_pairs() {
        let l = r#"time=2024-01-05T10:00:00Z level=info msg="user \"ann\" signed in" user=ann dur=12ms"#;
        let p = logfmt_pairs(l).unwrap();
        assert_eq!(p.len(), 5);
        assert_eq!(&l[p[2].key.0..p[2].key.1], "msg");
        assert!(p[2].quoted);
        assert_eq!(
            unescape(&l[p[2].value.0..p[2].value.1]),
            "user \"ann\" signed in"
        );
        assert_eq!(&l[p[4].value.0..p[4].value.1], "12ms");
        assert!(logfmt_pairs("level=info hello world").is_none());
        assert!(logfmt_pairs("x=\"unterminated").is_none());
        assert_eq!(logfmt_pairs("empty= a=1").map(|p| p.len()), Some(2));
    }

    #[test]
    fn log_sniff_threshold() {
        assert_eq!(grammar(ACCESS), Some(Grammar::Access));
        let sys = "Oct 10 13:55:36 web01 sshd[1]: a\nOct 10 13:55:37 web01 cron[2]: b\n";
        assert_eq!(grammar(sys), Some(Grammar::Syslog));
        assert_eq!(
            grammar("level=info msg=a\nlevel=warn msg=b\n"),
            Some(Grammar::Logfmt)
        );
        // A stack trace under an entry does not count against it.
        let trace = "Oct 10 13:55:36 web01 app[1]: ERROR boom\n    at a.b(C.java:1)\n    at d.e(F.java:2)\nCaused by: x\nOct 10 13:55:37 web01 app[1]: ok\n";
        assert_eq!(grammar(trace), Some(Grammar::Syslog));
        // Prose that quotes one log line stays prose.
        let prose = "We looked at the outage on Friday.\n\
            127.0.0.1 - - [10/Oct/2000:13:55:36 -0700] \"GET / HTTP/1.0\" 200 1\n\
            The server at 10.0.0.1 answered slowly.\nThen it recovered.\nNobody was paged.\n";
        assert_eq!(grammar(prose), None);
        // 4 of 5 lines (80%) is a log; 3 of 5 is not.
        let mut l = ACCESS.lines().map(str::to_string).collect::<Vec<_>>();
        l.push(l[0].clone());
        l.push("some note".into());
        assert_eq!(grammar(&l.join("\n")), Some(Grammar::Access));
        l.push("another note".into());
        assert_eq!(grammar(&l.join("\n")), None);
        assert_eq!(grammar(""), None);
        assert_eq!(grammar("a=1\n"), None, "one pair a line is a config file");
    }

    #[test]
    fn log_secrets_are_redacted() {
        let (r, n) =
            redact("GET /cb?code=7&access_token=abc.def&page=2&key=K1&Signature=xyz HTTP/1.1");
        assert_eq!(n, 3, "{r}");
        assert!(
            !r.contains("abc.def") && !r.contains("K1") && !r.contains("xyz"),
            "{r}"
        );
        assert!(r.contains("page=2") && r.contains("code=7"), "{r}");
        let (r, n) = redact("auth header Authorization: Bearer abcdefghijklmnop end");
        assert_eq!(
            (r.as_ref(), n),
            ("auth header Authorization: Bearer REDACTED end", 1)
        );
        let (r, _) = redact("ref https://bob:hunter2@example.com/x");
        assert_eq!(r, "ref https://bob:REDACTED@example.com/x");
        let (r, n) = redact("jwt eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.sig_part");
        assert_eq!((r.as_ref(), n), ("jwt REDACTED", 1));
        let (r, n) = redact(r#"user=ann password="p a\"ss" level=info"#);
        assert_eq!(
            (r.as_ref(), n),
            (r#"user=ann password="REDACTED" level=info"#, 1)
        );
        let (r, _) = redact("token=t1\nnext line");
        assert_eq!(r, "token=REDACTED\nnext line", "a line break ends a value");
        // `key` outside a URL query is not a credential; nothing to do borrows.
        let (r, n) = redact("cache key=user_1 hit");
        assert!(matches!(r, Cow::Borrowed(_)));
        assert_eq!(n, 0);
    }

    #[test]
    fn log_access_graph() {
        let out = convert(ACCESS, Some("access.log")).unwrap();
        let g = &out.graph;
        let count = |k: &str| g.nodes.iter().filter(|n| n.kind == k).count();
        let edges = |k: &str| g.edges.iter().filter(|e| e.kind == k).count();
        assert_eq!(count("Request"), 3);
        assert_eq!(count("Client"), 2);
        assert_eq!(count("User"), 1);
        assert_eq!(count("Endpoint"), 3);
        assert_eq!(count("UserAgent"), 2);
        assert_eq!(
            (edges("SENT"), edges("REQUESTED"), edges("MADE_BY")),
            (3, 3, 1)
        );
        let r = g.get("req:1").unwrap();
        assert_eq!(r.name, "access.log:1");
        assert_eq!(r.props["status"], 200);
        assert_eq!(r.props["bytes"], 2326);
        assert_eq!(r.props["time"], "2000-10-10T13:55:36-07:00");
        assert_eq!(r.props["query"], "token=REDACTED&page=2");
        assert_eq!(r.cites[0].at.line, Some(1));
        assert_eq!(
            r.cites[0].at.timestamp.as_deref(),
            Some("2000-10-10T13:55:36-07:00")
        );
        assert!(!r.cites[0].quote.contains("abc123"));
        assert!(g.get("ep:GET /apache_pb.gif").is_some());
        assert!(serde_json::to_string(g).unwrap().find("abc123").is_none());
        assert!(
            g.notes.iter().any(|n| n.starts_with("1 secret values")),
            "{:?}",
            g.notes
        );
    }

    #[test]
    fn log_syslog_graph_keeps_undated_times_as_text() {
        let sys = "Oct 10 13:55:36 web01 sshd[4721]: Accepted publickey\n\
                   Oct 10 13:55:40 web01 app[9]: ERROR failed\n\
                   \tat com.x.Y.z(Y.java:10)\n\
                   garbage line\n\
                   Oct 10 13:56:00 db01 sshd[77]: Accepted password\n\
                   Oct 10 13:56:05 db01 sshd[78]: Disconnected\n";
        let out = convert(sys, Some("auth.log")).unwrap();
        let g = &out.graph;
        let count = |k: &str| g.nodes.iter().filter(|n| n.kind == k).count();
        assert_eq!(
            (count("LogEntry"), count("Host"), count("Process")),
            (4, 2, 3)
        );
        let e = g.get("entry:2").unwrap();
        assert_eq!(e.props["severity"], "error");
        assert_eq!(e.props["time_text"], "Oct 10 13:55:40");
        assert!(!e.props.contains_key("time"));
        assert_eq!(e.props["pid"], 9);
        assert_eq!(
            e.props["message"],
            "ERROR failed\n\tat com.x.Y.z(Y.java:10)"
        );
        assert_eq!(e.cites[0].at.timestamp.as_deref(), Some("Oct 10 13:55:40"));
        assert!(
            g.notes
                .iter()
                .any(|n| n.starts_with("4 syslog lines (RFC 3164) have no year")),
            "{:?}",
            g.notes
        );
        assert!(
            g.warnings
                .iter()
                .any(|w| w.starts_with("1 log lines did not match")
                    && w.ends_with("(first at line 4)")),
            "{:?}",
            g.warnings
        );
        assert_eq!(g.edges.iter().filter(|e| e.kind == "RUNS_ON").count(), 3);
    }

    #[test]
    fn log_damaged_input_never_panics() {
        let long = format!(
            "10.0.0.1 - - [10/Oct/2000:13:55:36 -0700] \"GET /{} HTTP/1.1\" 200 1",
            "a".repeat(1 << 20)
        );
        assert_eq!(grammar(&long), Some(Grammar::Access));
        let out = convert(&long, None).unwrap();
        assert!(out
            .graph
            .nodes
            .iter()
            .all(|n| n.name.chars().count() <= MAX_NAME + 32));
        for junk in [
            "",
            "\n\n",
            "<",
            "<999>1 x",
            "<1>1 ",
            "Oct",
            "Oct 10 13:55:36",
            "Oct 10 13:55:36 h",
            "Oct 1é 13:55:36 h a: b",
            "1.1.1.1 - - [",
            "1.1.1.1 - - [10/Oct/2000:13:55:36 -0700] \"",
            "a=\"\\",
            "token=",
            "Bearer",
            "eyJ",
            "://",
            "x://a:b",
            "가=나 다=라",
        ] {
            let _ = grammar(junk);
            let _ = redact(junk);
            let _ = convert(junk, None);
            let _ = parse_syslog(junk);
            let _ = parse_access(junk);
            let _ = logfmt_pairs(junk);
        }
        assert!(
            convert("level=info msg=a\nlevel=warn msg=b\n", None).is_err(),
            "logfmt is read as a table"
        );
    }
}
