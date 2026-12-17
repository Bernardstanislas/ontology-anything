//! Log files read without a model ([`oa_convert::log`]): an access log or syslog becomes
//! facts with a fixed schema (`Request`, `Client`, `Endpoint`, `LogEntry`, `Process`,
//! `Host`, ...), and a logfmt file becomes a table part whose rows the table schema
//! induction reads like a CSV's ([`crate::schema::table_induce`]). Every fact cites its
//! file, line and, when the line states one, the log's time.

use std::borrow::Cow;

use oa_convert::log::{self as olog, Grammar};
use tracing::info;

use crate::config::PreprocessingConfig;
use crate::error::Result;
use crate::ir::DocLocator;
use crate::preprocess::media::{entity, relation};
use crate::preprocess::{LocatedInput, LocatorMap, Prebuilt};
use crate::schema::{EntityTypeDef, OntologySchema, RelationTypeDef};

/// The MIME type of a logfmt text part: its lines are table rows.
pub const LOGFMT_MIME: &str = "text/x-logfmt";

/// Reads a text sniffed as a log. `None` when its lines follow no log grammar after all
/// (the caller reads it as plain text).
pub fn preprocess_log(
    text: &str,
    file: Option<&str>,
    cfg: &PreprocessingConfig,
) -> Result<Option<Vec<LocatedInput>>> {
    let text = text.trim_start_matches('\u{feff}');
    match olog::grammar(text) {
        None => Ok(None),
        Some(Grammar::Logfmt) => logfmt_part(text, file, cfg).map(Some),
        Some(g) => {
            let mut parts =
                super::structured::preprocess_structured(text, oa_convert::Kind::Log, file, cfg)?;
            if let Some(p) = parts.first_mut().and_then(|p| p.prebuilt.as_mut()) {
                p.schema = Some(log_schema(p));
            }
            info!(
                file = file.unwrap_or(""),
                grammar = g.name(),
                "log read without a model"
            );
            Ok(Some(parts))
        }
    }
}

/// `text` with every secret replaced, line by line; borrowed when it holds none.
fn redact_lines(text: &str) -> (Cow<'_, str>, usize) {
    let mut out: Option<String> = None;
    let mut total = 0usize;
    let mut at = 0usize;
    for line in text.split_inclusive('\n') {
        let body = line.trim_end_matches(['\n', '\r']);
        let (r, n) = olog::redact(body);
        if n > 0 {
            let o = out.get_or_insert_with(|| {
                let mut s = String::with_capacity(text.len());
                s.push_str(&text[..at]);
                s
            });
            o.push_str(&r);
            o.push_str(&line[body.len()..]);
            total += n;
        } else if let Some(o) = out.as_mut() {
            o.push_str(line);
        }
        at += line.len();
    }
    match out {
        Some(o) => (Cow::Owned(o), total),
        None => (Cow::Borrowed(text), 0),
    }
}

/// A logfmt file as one table part. Lines that are not `key=value` pairs are counted in
/// a warning; secrets are replaced before the table reads the text. When rows state a
/// time (`time=`, `ts=`, ...), each row's locator carries it beside its line.
fn logfmt_part(
    text: &str,
    file: Option<&str>,
    cfg: &PreprocessingConfig,
) -> Result<Vec<LocatedInput>> {
    let (text, redacted) = redact_lines(text);
    let file = file.filter(|f| !f.is_empty()).map(str::to_string);
    let mut spans: Vec<(usize, usize, DocLocator)> = Vec::new();
    let (mut rows, mut timed, mut unmatched, mut first_unmatched) = (0usize, 0usize, 0usize, 0u32);
    let mut ch = 0usize;
    for (i, line) in text.split('\n').enumerate() {
        let chars = if line.is_ascii() {
            line.len()
        } else {
            line.chars().count()
        };
        let l = line.strip_suffix('\r').unwrap_or(line);
        if !l.trim().is_empty() {
            let n = u32::try_from(i + 1).unwrap_or(u32::MAX);
            match olog::logfmt_pairs(l) {
                Some(pairs) => {
                    rows += 1;
                    let timestamp = pairs
                        .iter()
                        .find(|p| {
                            let k = &l[p.key.0..p.key.1];
                            olog::TIME_KEYS.iter().any(|t| t.eq_ignore_ascii_case(k))
                        })
                        .map(|p| olog::unescape(&l[p.value.0..p.value.1]).into_owned())
                        .filter(|t| !t.is_empty());
                    timed += usize::from(timestamp.is_some());
                    spans.push((
                        ch,
                        ch + chars,
                        DocLocator {
                            line: Some(n),
                            timestamp,
                            file: file.clone(),
                            ..DocLocator::default()
                        },
                    ));
                }
                None => {
                    unmatched += 1;
                    if first_unmatched == 0 {
                        first_unmatched = n;
                    }
                }
            }
        }
        ch += chars + 1;
    }
    // Without a time per row the table's own line numbers say the same: one span names
    // the file, instead of a locator per line.
    let map = if timed > 0 {
        Some(spans)
    } else {
        file.as_ref().map(|f| {
            vec![(
                0,
                ch,
                DocLocator {
                    file: Some(f.clone()),
                    ..DocLocator::default()
                },
            )]
        })
    }
    .map(|spans| LocatorMap {
        spans,
        ..LocatorMap::default()
    });
    let input = super::text::preprocess_text(text.as_bytes(), LOGFMT_MIME.to_string(), cfg)?;
    let mut part = LocatedInput::new(input, map);
    if unmatched > 0 {
        part.warnings.push(format!(
            "{unmatched} log lines did not match the logfmt format and were not read (first at line {first_unmatched})"
        ));
    }
    if redacted > 0 {
        part.notes.push(format!(
            "{redacted} secret values (tokens, keys, passwords, signatures, sessions, credentials) replaced with {}",
            olog::REDACTED
        ));
    }
    info!(
        file = file.as_deref().unwrap_or(""),
        rows, timed, unmatched, redacted, "logfmt read as a table"
    );
    Ok(vec![part])
}

/// The schema of the types a log's facts use: `status` and `bytes` are integers, a
/// dated time a datetime, an RFC 3164 time (no year) a string.
fn log_schema(p: &Prebuilt) -> OntologySchema {
    let all: [EntityTypeDef; 8] = [
        entity(
            "Request",
            "One HTTP request in a web server access log",
            &[
                ("name", "string"),
                ("time", "datetime"),
                ("method", "string"),
                ("path", "string"),
                ("query", "string"),
                ("protocol", "string"),
                ("status", "integer"),
                ("bytes", "integer"),
                ("referrer", "string"),
                ("client", "string"),
                ("user", "string"),
                ("request", "string"),
            ],
            &[],
        ),
        entity(
            "Client",
            "The address a request came from",
            &[("name", "string"), ("address", "string")],
            &[],
        ),
        entity(
            "User",
            "The authenticated user an access log names",
            &[("name", "string")],
            &[],
        ),
        entity(
            "Endpoint",
            "An HTTP method and path, without its query",
            &[("name", "string"), ("method", "string"), ("path", "string")],
            &[],
        ),
        entity(
            "UserAgent",
            "The client software a request names",
            &[("name", "string")],
            &[],
        ),
        entity(
            "LogEntry",
            "One syslog message",
            &[
                ("name", "string"),
                ("time", "datetime"),
                ("time_text", "string"),
                ("severity", "string"),
                ("facility", "string"),
                ("pid", "integer"),
                ("msgid", "string"),
                ("structured_data", "string"),
                ("host", "string"),
                ("program", "string"),
                ("message", "string"),
            ],
            &[],
        ),
        entity(
            "Process",
            "The program that logged a message",
            &[("name", "string")],
            &[],
        ),
        entity(
            "Host",
            "The machine a message was logged on",
            &[("name", "string")],
            &[],
        ),
    ];
    let used: std::collections::HashSet<&str> =
        p.entities.iter().map(|e| e.entity_type.as_str()).collect();
    let all_rel: [RelationTypeDef; 7] = [
        relation(
            "SENT",
            "Client",
            "Request",
            "The client that sent a request",
        ),
        relation(
            "REQUESTED",
            "Request",
            "Endpoint",
            "The endpoint a request called",
        ),
        relation(
            "MADE_BY",
            "Request",
            "User",
            "The user a request was made as",
        ),
        relation(
            "USED",
            "Request",
            "UserAgent",
            "The client software a request used",
        ),
        relation(
            "LOGGED_BY",
            "LogEntry",
            "Process",
            "The program that logged a message",
        ),
        relation("RUNS_ON", "Process", "Host", "The host a program runs on"),
        relation(
            "LOGGED_ON",
            "LogEntry",
            "Host",
            "The host a message was logged on",
        ),
    ];
    let rel_used: std::collections::HashSet<&str> = p
        .relations
        .iter()
        .map(|r| r.relation_type.as_str())
        .collect();
    OntologySchema {
        entity_types: all
            .into_iter()
            .filter(|t| used.contains(t.name.as_str()))
            .collect(),
        relation_types: all_rel
            .into_iter()
            .filter(|r| rel_used.contains(r.name.as_str()))
            .collect(),
        ..OntologySchema::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_redact_lines_borrows_clean_text() {
        let (t, n) = redact_lines("a=1 b=2\nc=3 d=4\n");
        assert!(matches!(t, Cow::Borrowed(_)));
        assert_eq!(n, 0);
        let (t, n) = redact_lines("a=1 b=2\nuser=x password=hunter2\r\nc=3 token=t1\ne=5 f=6");
        assert_eq!(
            t,
            "a=1 b=2\nuser=x password=REDACTED\r\nc=3 token=REDACTED\ne=5 f=6"
        );
        assert_eq!(n, 2);
    }
}
