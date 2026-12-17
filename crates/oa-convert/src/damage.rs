//! Inputs cut short (a download that stopped, a mail attachment trimmed to a size limit):
//! what was lost, and the complete records left before the cut. A half record is never
//! read, so no fact carries half a value: the last line of CSV or JSON Lines, the last
//! element of a JSON array, the last repeating XML element and the last HTML table row
//! that the cut runs through are dropped whole.

use std::borrow::Cow;

use serde::Serialize;

/// Why an input was damaged and what was still read from it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Damage {
    /// What is broken: `zip central directory`, `gzip stream`.
    pub subject: String,
    /// How: `missing`, `unreadable`, `truncated`.
    pub state: &'static str,
    /// The byte where the input ends (its length).
    pub at: u64,
    /// ZIP entries read whole.
    pub recovered: usize,
    /// The ZIP entry the cut runs through, read only as far as it goes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub partial: Option<String>,
    /// ZIP entries that could not be read at all.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub dropped: Vec<String>,
    /// Bytes of an incomplete last record left out (a half CSV line).
    #[serde(skip_serializing_if = "is_zero")]
    pub dropped_tail: u64,
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

impl Damage {
    pub fn new(subject: impl Into<String>, state: &'static str, at: u64) -> Self {
        Damage {
            subject: subject.into(),
            state,
            at,
            recovered: 0,
            partial: None,
            dropped: Vec::new(),
            dropped_tail: 0,
        }
    }

    /// `gzip stream truncated`, `zip central directory missing`.
    pub fn cause(&self) -> String {
        format!("{} {}", self.subject, self.state)
    }

    /// The `meta.warnings` line: file, cause, where the input ends, what was kept and what
    /// was left out.
    pub fn warning(&self, file: &str) -> String {
        let mut s = format!(
            "{}: {} (input ends at byte {}); read the complete part before the cut",
            label(file),
            self.cause(),
            self.at
        );
        if self.subject.starts_with("zip ") {
            s.push_str(&format!(
                "; recovered {} complete entr{}",
                self.recovered,
                if self.recovered == 1 { "y" } else { "ies" }
            ));
        }
        if let Some(p) = &self.partial {
            s.push_str(&format!("; {p} read only up to its last complete record"));
        }
        if !self.dropped.is_empty() {
            s.push_str(&format!("; dropped {}", self.dropped.join(", ")));
        }
        if self.dropped_tail > 0 {
            s.push_str(&format!(
                "; left out an incomplete last record ({} bytes)",
                self.dropped_tail
            ));
        }
        s
    }

    /// The error when nothing complete is left: `t.csv.gz: gzip stream is truncated at
    /// byte 20; nothing complete to read`.
    pub fn nothing_left(&self, file: &str) -> String {
        format!(
            "{}: {} is {} at byte {}; nothing complete to read",
            label(file),
            self.subject,
            self.state,
            self.at
        )
    }

    /// The error when damaged input is refused (`reject_damaged`).
    pub fn refused(&self, file: &str) -> String {
        format!(
            "{}: {} is {} at byte {}; refused because reject_damaged is set (without it the complete part before the cut is read with a warning)",
            label(file),
            self.subject,
            self.state,
            self.at
        )
    }
}

fn label(file: &str) -> &str {
    if file.is_empty() {
        "input"
    } else {
        file
    }
}

/// How the records of a cut-short text are told apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Records {
    /// One record a line (JSON Lines, logs, plain text).
    Lines,
    /// CSV or TSV: one record a line, a quoted field may hold line breaks.
    Csv,
    /// JSON values (one document or several in a row).
    Json,
    /// XML: elements.
    Xml,
    /// HTML: table rows and closed elements.
    Html,
}

impl Records {
    /// The kind a file name (`orders.csv`, `feed.xml`) or MIME type says, else what the
    /// text opens with.
    pub fn of(name: Option<&str>, mime: Option<&str>, data: &[u8]) -> Records {
        let ext = name
            .and_then(|n| n.rsplit_once('.'))
            .map(|(_, e)| e.to_ascii_lowercase());
        let mime = mime.unwrap_or("").to_ascii_lowercase();
        let by_ext = ext.as_deref().and_then(|e| match e {
            "csv" | "tsv" | "tab" | "psv" => Some(Records::Csv),
            "jsonl" | "ndjson" | "jsonlines" | "log" | "txt" | "md" | "tsv2" => {
                Some(Records::Lines)
            }
            "json" | "geojson" | "jsonld" | "ipynb" => Some(Records::Json),
            "html" | "htm" | "xhtml" => Some(Records::Html),
            "xml" | "rss" | "atom" | "gpx" | "kml" | "svg" | "rdf" | "owl" | "opf" | "rels"
            | "hpf" | "xsd" | "xlf" | "plist" => Some(Records::Xml),
            _ => None,
        });
        if let Some(k) = by_ext {
            return k;
        }
        if mime.contains("csv") || mime.contains("tab-separated") {
            return Records::Csv;
        }
        if mime.contains("ndjson") || mime.contains("jsonl") {
            return Records::Lines;
        }
        if mime.contains("json") {
            return Records::Json;
        }
        if mime.contains("html") {
            return Records::Html;
        }
        if mime.contains("xml") {
            return Records::Xml;
        }
        let head = data
            .iter()
            .skip_while(|b| b.is_ascii_whitespace() || **b == 0xEF || **b == 0xBB || **b == 0xBF)
            .take(512)
            .copied()
            .collect::<Vec<u8>>()
            .to_ascii_lowercase();
        match head.first() {
            Some(b'{' | b'[') => Records::Json,
            Some(b'<') if head.starts_with(b"<!doctype html") || head.starts_with(b"<html") => {
                Records::Html
            }
            Some(b'<') => Records::Xml,
            _ => Records::Lines,
        }
    }
}

/// True for bytes that are not text (a NUL byte early on, or a PDF): records cannot be
/// told apart in them, so a cut-short copy is not trimmed.
pub fn is_binary(data: &[u8]) -> bool {
    data.starts_with(b"%PDF") || data[..data.len().min(512)].contains(&0)
}

/// The complete records of a text cut short: everything up to the end of its last
/// complete record, with the containers the cut left open closed again (`]`, `</rows>`).
/// Empty when not one record is complete.
pub fn complete_prefix(data: &[u8], kind: Records) -> Cow<'_, [u8]> {
    match kind {
        Records::Lines => Cow::Borrowed(&data[..last_newline(data, false)]),
        Records::Csv => Cow::Borrowed(&data[..last_newline(data, true)]),
        Records::Json => json_prefix(data),
        Records::Xml => xml_prefix(data),
        Records::Html => Cow::Borrowed(html_prefix(data)),
    }
}

/// The end (after the `\n`) of the last complete line, or 0. With `quoted`, a line break
/// inside a `"quoted"` field does not end a record.
fn last_newline(data: &[u8], quoted: bool) -> usize {
    if !quoted {
        return data.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1);
    }
    let mut in_quotes = false;
    let mut end = 0;
    for (i, &b) in data.iter().enumerate() {
        match b {
            b'"' => in_quotes = !in_quotes,
            b'\n' if !in_quotes => end = i + 1,
            _ => {}
        }
    }
    end
}

/// JSON: the shallowest array the cut leaves open (the input itself counts as one, for
/// values in a row) keeps its complete elements and is closed; whatever is open around
/// it is closed too. A record the cut runs through is left out whole.
fn json_prefix(data: &[u8]) -> Cow<'_, [u8]> {
    // Open containers: (is array, end of its last complete element).
    let mut stack: Vec<(bool, Option<usize>)> = Vec::new();
    let mut top_end: Option<usize> = None;
    let mut in_str = false;
    let mut esc = false;
    let mut i = 0;
    while i < data.len() {
        let b = data[i];
        if in_str {
            if esc {
                esc = false;
            } else if b == b'\\' {
                esc = true;
            } else if b == b'"' {
                in_str = false;
                if stack.is_empty() {
                    top_end = Some(i + 1);
                }
            }
            i += 1;
            continue;
        }
        match b {
            b'"' => in_str = true,
            b'[' => stack.push((true, None)),
            b'{' => stack.push((false, None)),
            b']' | b'}' => {
                stack.pop();
                match stack.last_mut() {
                    Some(parent) => parent.1 = Some(i + 1),
                    None => top_end = Some(i + 1),
                }
            }
            // A scalar element of an array (`1,` `true,`) is complete at its comma.
            b',' => {
                if let Some(parent) = stack.last_mut() {
                    if parent.0 {
                        let mut j = i;
                        while j > 0 && data[j - 1].is_ascii_whitespace() {
                            j -= 1;
                        }
                        if j > 0 && !matches!(data[j - 1], b'[' | b',') {
                            parent.1 = Some(parent.1.map_or(j, |e| e.max(j)));
                        }
                    }
                }
            }
            _ => {}
        }
        i += 1;
    }
    if stack.is_empty() {
        // Nothing open: only a top-level string can be cut.
        return Cow::Borrowed(if in_str {
            &data[..top_end.unwrap_or(0)]
        } else {
            data
        });
    }
    // Values in a row (`{..}\n{..`): the input itself is the shallowest open array.
    if let Some(end) = top_end {
        return Cow::Borrowed(&data[..end]);
    }
    match stack.iter().position(|c| c.0 && c.1.is_some()) {
        Some(depth) => {
            let mut out = data[..stack[depth].1.unwrap_or(0)].to_vec();
            for (is_array, _) in stack[..=depth].iter().rev() {
                out.push(if *is_array { b']' } else { b'}' });
            }
            Cow::Owned(out)
        }
        None => Cow::Borrowed(&data[..0]),
    }
}

/// XML: the shallowest open element that repeats a closed sibling (the record the cut
/// runs through) is dropped from its start tag on; the elements around it are closed.
/// With no repeating element open, the outermost element keeps its closed children.
fn xml_prefix(data: &[u8]) -> Cow<'_, [u8]> {
    struct Open {
        name: Vec<u8>,
        start: usize,
        /// End of its last closed child.
        child_end: Option<usize>,
        /// Names of its closed children.
        closed: Vec<Vec<u8>>,
    }
    let mut stack: Vec<Open> = Vec::new();
    let mut last_root_end: Option<usize> = None;
    let mut i = 0;
    let n = data.len();
    let find = |from: usize, pat: &[u8]| -> Option<usize> {
        data[from..]
            .windows(pat.len())
            .position(|w| w == pat)
            .map(|p| from + p)
    };
    while i < n {
        if data[i] != b'<' {
            i += 1;
            continue;
        }
        let start = i;
        let rest = &data[i..];
        let end = if rest.starts_with(b"<!--") {
            find(i + 4, b"-->").map(|p| p + 3)
        } else if rest.starts_with(b"<![CDATA[") {
            find(i + 9, b"]]>").map(|p| p + 3)
        } else if rest.starts_with(b"<?") {
            find(i + 2, b"?>").map(|p| p + 2)
        } else if rest.starts_with(b"<!") {
            find(i + 2, b">").map(|p| p + 1)
        } else {
            // A tag: `>` outside quoted attribute values ends it.
            let mut q: Option<u8> = None;
            let mut j = i + 1;
            let mut found = None;
            while j < n {
                let c = data[j];
                match q {
                    Some(qc) if c == qc => q = None,
                    Some(_) => {}
                    None if c == b'"' || c == b'\'' => q = Some(c),
                    None if c == b'>' => {
                        found = Some(j + 1);
                        break;
                    }
                    None => {}
                }
                j += 1;
            }
            if let Some(e) = found {
                let tag = &data[i + 1..e - 1];
                if let Some(name) = tag.strip_prefix(b"/") {
                    let name = tag_name(name);
                    // Close back to the matching element (tolerates stray end tags).
                    if let Some(k) = stack.iter().rposition(|o| o.name == name) {
                        stack.truncate(k);
                        match stack.last_mut() {
                            Some(p) => {
                                p.child_end = Some(e);
                                p.closed.push(name);
                            }
                            None => last_root_end = Some(e),
                        }
                    }
                } else if tag.ends_with(b"/") {
                    let name = tag_name(tag);
                    match stack.last_mut() {
                        Some(p) => {
                            p.child_end = Some(e);
                            p.closed.push(name);
                        }
                        None => last_root_end = Some(e),
                    }
                } else {
                    stack.push(Open {
                        name: tag_name(tag),
                        start,
                        child_end: None,
                        closed: Vec::new(),
                    });
                }
            }
            found
        };
        match end {
            Some(e) => i = e,
            None => break,
        }
    }
    if stack.is_empty() {
        return Cow::Borrowed(&data[..last_root_end.unwrap_or(0)]);
    }
    // The shallowest open element (below the root) that repeats a closed sibling.
    let record = (1..stack.len())
        .find(|&k| stack[k - 1].closed.iter().any(|c| *c == stack[k].name))
        .or_else(|| (stack.len() > 1).then_some(1));
    let (cut, keep) = match record {
        Some(k) => (stack[k].start, k),
        None => match stack[0].child_end {
            Some(e) => (e, 1),
            None => return Cow::Borrowed(&data[..0]),
        },
    };
    let mut out = data[..cut].to_vec();
    for o in stack[..keep].iter().rev() {
        out.extend_from_slice(b"</");
        out.extend_from_slice(&o.name);
        out.push(b'>');
    }
    Cow::Owned(out)
}

fn tag_name(tag: &[u8]) -> Vec<u8> {
    tag.iter()
        .take_while(|b| !b.is_ascii_whitespace() && **b != b'/' && **b != b'>')
        .copied()
        .collect()
}

/// HTML: up to the last end tag; a table row the cut runs through is dropped whole.
fn html_prefix(data: &[u8]) -> &[u8] {
    let lower = data.to_ascii_lowercase();
    let rfind = |hay: &[u8], pat: &[u8]| hay.windows(pat.len()).rposition(|w| w == pat);
    let Some(last_end) = rfind(&lower, b"</") else {
        return &data[..0];
    };
    let mut cut = lower[last_end..]
        .iter()
        .position(|&b| b == b'>')
        .map_or(last_end, |p| last_end + p + 1);
    let kept = &lower[..cut];
    let open_tr = rfind(kept, b"<tr");
    let close_tr = rfind(kept, b"</tr>");
    if let Some(o) = open_tr {
        if close_tr.is_none_or(|c| c < o) {
            cut = o;
        }
    }
    &data[..cut]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(c: Cow<'_, [u8]>) -> String {
        String::from_utf8(c.into_owned()).unwrap()
    }

    #[test]
    fn lines_and_csv_drop_the_half_line() {
        assert_eq!(
            s(complete_prefix(b"id,name\n1,Ann\n2,Bo", Records::Csv)),
            "id,name\n1,Ann\n"
        );
        assert_eq!(
            s(complete_prefix(
                b"id,note\n1,\"a\nb\"\n2,\"c\nd",
                Records::Csv
            )),
            "id,note\n1,\"a\nb\"\n"
        );
        assert_eq!(
            s(complete_prefix(b"{\"a\":1}\n{\"a\":2", Records::Lines)),
            "{\"a\":1}\n"
        );
        assert_eq!(s(complete_prefix(b"no newline", Records::Lines)), "");
    }

    #[test]
    fn json_keeps_complete_elements() {
        assert_eq!(
            s(complete_prefix(
                br#"[{"id":1,"tags":["a"]},{"id":2,"tags":["b","c"#,
                Records::Json
            )),
            r#"[{"id":1,"tags":["a"]}]"#
        );
        assert_eq!(
            s(complete_prefix(
                br#"{"meta":{"v":1},"items":[{"id":1},{"id":2"#,
                Records::Json
            )),
            r#"{"meta":{"v":1},"items":[{"id":1}]}"#
        );
        assert_eq!(
            s(complete_prefix(b"{\"a\":1}\n{\"a\":2", Records::Json)),
            "{\"a\":1}"
        );
        assert_eq!(s(complete_prefix(br#"{"a":"half"#, Records::Json)), "");
    }

    #[test]
    fn xml_drops_the_open_record() {
        let x = b"<?xml version=\"1.0\"?><ws><cols/><sheetData><row r=\"1\"><c><v>1</v></c></row><row r=\"2\"><c><v>2</v></c></row><row r=\"3\"><c><v>3";
        assert_eq!(
            s(complete_prefix(x, Records::Xml)),
            "<?xml version=\"1.0\"?><ws><cols/><sheetData><row r=\"1\"><c><v>1</v></c></row><row r=\"2\"><c><v>2</v></c></row></sheetData></ws>"
        );
        // An open record holding a repeated field is dropped whole, not cut at the field.
        let y = b"<r><p><t>a</t></p><p><t>b</t><t>c";
        assert_eq!(
            s(complete_prefix(y, Records::Xml)),
            "<r><p><t>a</t></p></r>"
        );
        assert_eq!(
            s(complete_prefix(b"<a x=\"1>2\"><b>hal", Records::Xml)),
            "<a x=\"1>2\"></a>"
        );
    }

    #[test]
    fn html_drops_the_open_row() {
        let h = b"<table><tr><td>1</td><td>Ann</td></tr><tr><td>2</td><td>Bo";
        assert_eq!(
            s(complete_prefix(h, Records::Html)),
            "<table><tr><td>1</td><td>Ann</td></tr>"
        );
    }

    #[test]
    fn messages_name_the_cause() {
        let d = Damage::new("gzip stream", "truncated", 20);
        assert_eq!(
            d.nothing_left("t.csv.gz"),
            "t.csv.gz: gzip stream is truncated at byte 20; nothing complete to read"
        );
        assert!(d.warning("t.csv.gz").contains("gzip stream truncated"));
        assert!(!d.warning("t.csv.gz").contains("entries"));
    }
}
