//! Reading and editing a serialized result without building a `serde_json::Value` tree.
//!
//! A table of a few MB serializes to tens or hundreds of MB of JSON, and a `Value` tree
//! of that is several times larger again. Callers that need only a count, a flag of
//! `meta`, or one more `meta` field use these helpers: [`summarize`] reads `meta` and the
//! lengths of `entities` and `relations` while skipping everything else, and
//! [`edit_meta`] splices `meta` fields into the bytes as they are.

use serde::de::{self, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::Value;

/// What callers need to know about a result without reading all of it.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Summary {
    /// Length of the top-level `entities` array (0 when absent or not an array).
    pub entities: usize,
    /// Length of the top-level `relations` array (0 when absent or not an array).
    pub relations: usize,
    /// `meta.partial`.
    pub partial: bool,
    /// The strings of `meta.warnings`.
    pub warnings: Vec<String>,
    /// `meta.route`.
    pub route: Option<String>,
    /// `meta.loss_report` is present.
    pub has_loss_report: bool,
}

/// Reads the [`Summary`] of a serialized result. Nothing but `meta` is kept while
/// parsing; a document that is not a JSON object gives the empty summary.
pub fn summarize(json: &[u8]) -> Summary {
    match serde_json::from_slice::<RawSummary>(json) {
        Ok(r) => {
            let meta = r.meta.unwrap_or_default();
            Summary {
                entities: r.entities.0,
                relations: r.relations.0,
                partial: meta
                    .partial
                    .as_ref()
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                warnings: match meta.warnings {
                    Some(Value::Array(a)) => a
                        .into_iter()
                        .filter_map(|w| match w {
                            Value::String(s) => Some(s),
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                },
                route: match meta.route {
                    Some(Value::String(s)) => Some(s),
                    _ => None,
                },
                has_loss_report: meta.loss_report.is_some(),
            }
        }
        Err(e) => {
            tracing::warn!(error = %e, bytes = json.len(), "result summary could not be read");
            Summary::default()
        }
    }
}

#[derive(Deserialize)]
struct RawSummary {
    #[serde(default)]
    entities: Count,
    #[serde(default)]
    relations: Count,
    #[serde(default)]
    meta: Option<RawMeta>,
}

#[derive(Deserialize, Default)]
struct RawMeta {
    #[serde(default)]
    partial: Option<Value>,
    #[serde(default)]
    warnings: Option<Value>,
    #[serde(default)]
    route: Option<Value>,
    #[serde(default)]
    loss_report: Option<IgnoredAny>,
}

/// The length of an array, read without keeping its elements; 0 for anything else.
#[derive(Default)]
struct Count(usize);

impl<'de> Deserialize<'de> for Count {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct V;
        impl<'de> Visitor<'de> for V {
            type Value = Count;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("any JSON value")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Count, A::Error> {
                let mut n = 0;
                while seq.next_element::<IgnoredAny>()?.is_some() {
                    n += 1;
                }
                Ok(Count(n))
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Count, A::Error> {
                while map.next_entry::<IgnoredAny, IgnoredAny>()?.is_some() {}
                Ok(Count(0))
            }
            fn visit_bool<E: de::Error>(self, _: bool) -> Result<Count, E> {
                Ok(Count(0))
            }
            fn visit_i64<E: de::Error>(self, _: i64) -> Result<Count, E> {
                Ok(Count(0))
            }
            fn visit_u64<E: de::Error>(self, _: u64) -> Result<Count, E> {
                Ok(Count(0))
            }
            fn visit_f64<E: de::Error>(self, _: f64) -> Result<Count, E> {
                Ok(Count(0))
            }
            fn visit_str<E: de::Error>(self, _: &str) -> Result<Count, E> {
                Ok(Count(0))
            }
            fn visit_unit<E: de::Error>(self) -> Result<Count, E> {
                Ok(Count(0))
            }
            fn visit_none<E: de::Error>(self) -> Result<Count, E> {
                Ok(Count(0))
            }
        }
        d.deserialize_any(V)
    }
}

/// The text of a text-format envelope (`{"format": .., "content": ..}`) and whether its
/// `meta` carries a loss report, read without the rest of the document.
#[derive(Deserialize, Default)]
pub struct Envelope {
    #[serde(default)]
    pub format: Option<String>,
    #[serde(default)]
    pub content: Option<String>,
    /// The files of a multi-file format (`neo4j_csv`), name to text.
    #[serde(default)]
    pub files: Option<serde_json::Map<String, Value>>,
    #[serde(default)]
    meta: Option<EnvelopeMeta>,
}

#[derive(Deserialize, Default)]
struct EnvelopeMeta {
    #[serde(default)]
    loss_report: Option<IgnoredAny>,
}

impl Envelope {
    /// Reads the envelope fields of a serialized result; `None` when it is not an object.
    pub fn read(json: &[u8]) -> Option<Self> {
        serde_json::from_slice(json).ok()
    }

    /// `(format, content)` when both are strings, as [`super::envelope_content`].
    pub fn text(&self) -> Option<(&str, &str)> {
        Some((self.format.as_deref()?, self.content.as_deref()?))
    }

    /// `meta.loss_report` is present.
    pub fn has_loss_report(&self) -> bool {
        self.meta.as_ref().is_some_and(|m| m.loss_report.is_some())
    }
}

/// One change to the top-level `meta` object of a result.
#[derive(Debug, Clone, Copy)]
pub enum MetaEdit<'a> {
    /// Sets `meta.<key>` to a serialized JSON value, adding it (and `meta`) when absent.
    Set(&'a str, &'a [u8]),
    /// Appends a serialized JSON value to the array `meta.<key>`, creating it when absent.
    Push(&'a str, &'a [u8]),
    /// Removes `meta.<key>` when present.
    Remove(&'a str),
}

/// Applies `edits` in order to the `meta` object of a serialized JSON object, leaving
/// every other byte as it is. A document without `meta` gets one only when `create_meta`
/// is set, and is left as it is otherwise. `None` when the document is not a JSON object,
/// or its `meta` (or an array to push to) is of another kind: callers fall back to a `Value`.
pub fn edit_meta(json: &[u8], edits: &[MetaEdit<'_>], create_meta: bool) -> Option<Vec<u8>> {
    let mut out: Option<Vec<u8>> = None;
    for edit in edits {
        let cur = out.as_deref().unwrap_or(json);
        out = Some(apply(cur, *edit, create_meta)?);
    }
    Some(out.unwrap_or_else(|| json.to_vec()))
}

/// The raw bytes of `meta.<key>`, when present.
pub fn meta_field<'a>(json: &'a [u8], key: &str) -> Option<&'a [u8]> {
    let (top, _) = members(json, open_of(json)?)?;
    let meta = top.iter().find(|m| m.is(json, "meta"))?;
    if json.get(meta.value.0) != Some(&b'{') {
        return None;
    }
    let (inner, _) = members(json, meta.value.0)?;
    inner
        .iter()
        .find(|m| m.is(json, key))
        .map(|m| &json[m.value.0..m.value.1])
}

/// The document as one line: JSON written by a plugin may be pretty-printed, and a
/// newline outside a string is whitespace (one inside a string is always escaped).
pub fn one_line(json: &[u8]) -> std::borrow::Cow<'_, [u8]> {
    if json.iter().any(|&b| b == b'\n' || b == b'\r') {
        std::borrow::Cow::Owned(
            json.iter()
                .copied()
                .filter(|&b| b != b'\n' && b != b'\r')
                .collect(),
        )
    } else {
        std::borrow::Cow::Borrowed(json)
    }
}

fn apply(json: &[u8], edit: MetaEdit<'_>, create_meta: bool) -> Option<Vec<u8>> {
    let open = open_of(json)?;
    let (top, close) = members(json, open)?;
    let key = match edit {
        MetaEdit::Set(k, _) | MetaEdit::Push(k, _) | MetaEdit::Remove(k) => k,
    };
    let Some(meta) = top.iter().find(|m| m.is(json, "meta")) else {
        if !create_meta {
            return Some(json.to_vec());
        }
        // No `meta`: one holding only this field, after the last member.
        let value = match edit {
            MetaEdit::Set(_, v) => v.to_vec(),
            MetaEdit::Push(_, v) => [b"[".as_slice(), v, b"]"].concat(),
            MetaEdit::Remove(_) => return Some(json.to_vec()),
        };
        let mut ins = Vec::with_capacity(value.len() + key.len() + 16);
        if !top.is_empty() {
            ins.push(b',');
        }
        ins.extend_from_slice(b"\"meta\":{");
        push_key(&mut ins, key);
        ins.extend_from_slice(&value);
        ins.push(b'}');
        return Some(splice(json, close, close, &ins));
    };
    if json.get(meta.value.0) != Some(&b'{') {
        return None;
    }
    let (inner, meta_close) = members(json, meta.value.0)?;
    let at = inner.iter().position(|m| m.is(json, key));
    match (edit, at) {
        (MetaEdit::Set(_, v), Some(i)) => {
            let m = &inner[i];
            Some(splice(json, m.value.0, m.value.1, v))
        }
        (MetaEdit::Push(_, v), Some(i)) => {
            let m = &inner[i];
            if json.get(m.value.0) != Some(&b'[') {
                return None;
            }
            let end = m.value.1 - 1; // the closing `]`
            let empty = json.get(ws(json, m.value.0 + 1)) == Some(&b']');
            let ins = if empty {
                v.to_vec()
            } else {
                [b",".as_slice(), v].concat()
            };
            Some(splice(json, end, end, &ins))
        }
        (MetaEdit::Remove(_), Some(i)) => {
            let (from, to) = if i > 0 {
                (inner[i - 1].value.1, inner[i].value.1)
            } else if let Some(next) = inner.get(1) {
                (inner[0].start, next.start)
            } else {
                (inner[0].start, inner[0].value.1)
            };
            Some(splice(json, from, to, b""))
        }
        (MetaEdit::Remove(_), None) => Some(json.to_vec()),
        (MetaEdit::Set(_, v) | MetaEdit::Push(_, v), None) => {
            let mut ins = Vec::with_capacity(v.len() + key.len() + 8);
            if !inner.is_empty() {
                ins.push(b',');
            }
            push_key(&mut ins, key);
            if matches!(edit, MetaEdit::Push(..)) {
                ins.push(b'[');
                ins.extend_from_slice(v);
                ins.push(b']');
            } else {
                ins.extend_from_slice(v);
            }
            Some(splice(json, meta_close, meta_close, &ins))
        }
    }
}

fn push_key(out: &mut Vec<u8>, key: &str) {
    let _ = serde_json::to_writer(&mut *out, key);
    out.push(b':');
}

fn splice(json: &[u8], from: usize, to: usize, ins: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(json.len() - (to - from) + ins.len());
    out.extend_from_slice(&json[..from]);
    out.extend_from_slice(ins);
    out.extend_from_slice(&json[to..]);
    out
}

/// One `"key": value` member of an object: where it starts and its key and value spans.
struct Member {
    start: usize,
    key: (usize, usize),
    value: (usize, usize),
}

impl Member {
    fn is(&self, json: &[u8], key: &str) -> bool {
        &json[self.key.0..self.key.1] == key.as_bytes()
    }
}

fn open_of(json: &[u8]) -> Option<usize> {
    let i = ws(json, 0);
    (json.get(i) == Some(&b'{')).then_some(i)
}

fn ws(b: &[u8], mut i: usize) -> usize {
    while i < b.len() && matches!(b[i], b' ' | b'\n' | b'\r' | b'\t') {
        i += 1;
    }
    i
}

/// Index after the string that opens at `i`.
fn string_end(b: &[u8], i: usize) -> Option<usize> {
    let mut j = i + 1;
    while j < b.len() {
        match b[j] {
            b'\\' => j += 2,
            b'"' => return Some(j + 1),
            _ => j += 1,
        }
    }
    None
}

/// Index after the value that starts at `i`.
fn value_end(b: &[u8], i: usize) -> Option<usize> {
    match *b.get(i)? {
        b'"' => string_end(b, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut j = i;
            while j < b.len() {
                match b[j] {
                    b'"' => {
                        j = string_end(b, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            None
        }
        _ => {
            let mut j = i;
            while j < b.len() && !matches!(b[j], b',' | b'}' | b']' | b' ' | b'\n' | b'\r' | b'\t')
            {
                j += 1;
            }
            (j > i).then_some(j)
        }
    }
}

/// The members of the object that opens at `open`, and the index of its closing `}`.
fn members(b: &[u8], open: usize) -> Option<(Vec<Member>, usize)> {
    let mut out = Vec::new();
    let mut i = ws(b, open + 1);
    if b.get(i) == Some(&b'}') {
        return Some((out, i));
    }
    loop {
        if b.get(i) != Some(&b'"') {
            return None;
        }
        let key_end = string_end(b, i)?;
        let colon = ws(b, key_end);
        if b.get(colon) != Some(&b':') {
            return None;
        }
        let vs = ws(b, colon + 1);
        let ve = value_end(b, vs)?;
        out.push(Member {
            start: i,
            key: (i + 1, key_end - 1),
            value: (vs, ve),
        });
        let k = ws(b, ve);
        match b.get(k) {
            Some(b',') => i = ws(b, k + 1),
            Some(b'}') => return Some((out, k)),
            _ => return None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn v(b: &[u8]) -> Value {
        serde_json::from_slice(b).unwrap()
    }

    #[test]
    fn summary_reads_counts_and_meta_only() {
        let doc = json!({
            "entities": [{"id": "a"}, {"id": "b"}],
            "relations": [{"id": "r"}],
            "meta": {"partial": true, "warnings": ["w1", 3, "w2"], "route": "deterministic",
                     "loss_report": {"lossless": true}},
            "schema": {"entity_types": []}
        });
        let s = summarize(&serde_json::to_vec(&doc).unwrap());
        assert_eq!(s.entities, 2);
        assert_eq!(s.relations, 1);
        assert!(s.partial);
        assert_eq!(s.warnings, vec!["w1", "w2"]);
        assert_eq!(s.route.as_deref(), Some("deterministic"));
        assert!(s.has_loss_report);

        let s = summarize(br#"{"format":"turtle","content":"x","entities":{"a":1}}"#);
        assert_eq!((s.entities, s.relations, s.partial), (0, 0, false));
        assert_eq!(summarize(b"[1,2]"), Summary::default());
    }

    #[test]
    fn set_replaces_or_adds_meta_fields_like_a_value_would() {
        let doc = br#"{"entities":[{"id":"a","p":"}{\"]"}],"meta":{"cache_hit":false,"elapsed_ms":12},"schema":{}}"#;
        let out = edit_meta(
            doc,
            &[
                MetaEdit::Set("cache_hit", b"true"),
                MetaEdit::Set("elapsed_ms", b"0"),
                MetaEdit::Set("loss_report", br#"{"lossless":true}"#),
            ],
            true,
        )
        .unwrap();
        let mut want = v(doc);
        want["meta"]["cache_hit"] = json!(true);
        want["meta"]["elapsed_ms"] = json!(0);
        want["meta"]["loss_report"] = json!({"lossless": true});
        assert_eq!(v(&out), want);

        // No meta at all: one is added.
        let out = edit_meta(br#"{"format":"turtle"}"#, &[MetaEdit::Set("k", b"1")], true).unwrap();
        assert_eq!(v(&out), json!({"format": "turtle", "meta": {"k": 1}}));
        let out = edit_meta(
            br#"{"format":"turtle"}"#,
            &[MetaEdit::Set("k", b"1")],
            false,
        )
        .unwrap();
        assert_eq!(v(&out), json!({"format": "turtle"}));
        let out = edit_meta(b"{ }", &[MetaEdit::Push("w", br#""x""#)], true).unwrap();
        assert_eq!(v(&out), json!({"meta": {"w": ["x"]}}));
        // Not an object, or meta of another kind: the caller falls back.
        assert!(edit_meta(b"[1]", &[MetaEdit::Set("k", b"1")], true).is_none());
        assert!(edit_meta(br#"{"meta":3}"#, &[MetaEdit::Set("k", b"1")], true).is_none());
    }

    #[test]
    fn push_and_remove() {
        let doc = br#"{ "meta" : { "partial" : false , "warnings" : [ ] }, "x": [1, 2] }"#;
        let out = edit_meta(
            doc,
            &[
                MetaEdit::Set("partial", b"true"),
                MetaEdit::Push("warnings", br#""cut""#),
                MetaEdit::Push("warnings", br#""again""#),
            ],
            false,
        )
        .unwrap();
        assert_eq!(
            v(&out),
            json!({"meta": {"partial": true, "warnings": ["cut", "again"]}, "x": [1, 2]})
        );
        let out = edit_meta(
            br#"{"meta":{"a":1}}"#,
            &[MetaEdit::Push("warnings", b"2")],
            false,
        )
        .unwrap();
        assert_eq!(v(&out), json!({"meta": {"a": 1, "warnings": [2]}}));

        for (doc, want) in [
            (
                r#"{"meta":{"a":1,"loss_report":{"x":[1]},"b":2}}"#,
                json!({"meta": {"a": 1, "b": 2}}),
            ),
            (
                r#"{"meta":{"loss_report":{"x":[1]},"b":2}}"#,
                json!({"meta": {"b": 2}}),
            ),
            (
                r#"{"meta":{"a":1,"loss_report":"}"}}"#,
                json!({"meta": {"a": 1}}),
            ),
            (r#"{"meta":{"loss_report":null}}"#, json!({"meta": {}})),
            (r#"{"meta":{"a":1}}"#, json!({"meta": {"a": 1}})),
        ] {
            let raw = meta_field(doc.as_bytes(), "loss_report").map(|r| r.to_vec());
            let out = edit_meta(doc.as_bytes(), &[MetaEdit::Remove("loss_report")], false).unwrap();
            assert_eq!(v(&out), want, "{doc}");
            assert_eq!(raw.is_some(), doc.contains("loss_report"));
        }
        assert_eq!(
            meta_field(br#"{"meta":{"loss_report":{"x":[1]}}}"#, "loss_report"),
            Some(br#"{"x":[1]}"#.as_slice())
        );
    }

    #[test]
    fn envelope_and_one_line() {
        let e =
            Envelope::read(br#"{"format":"turtle","content":"a b c .","meta":{"loss_report":{}}}"#)
                .unwrap();
        assert_eq!(e.text(), Some(("turtle", "a b c .")));
        assert!(e.has_loss_report());
        let e = Envelope::read(br#"{"files":{"n.csv":"id\n"}}"#).unwrap();
        assert!(e.text().is_none() && !e.has_loss_report());
        assert_eq!(e.files.unwrap()["n.csv"], json!("id\n"));

        let pretty = serde_json::to_vec_pretty(&json!({"a": "x\ny", "b": [1, 2]})).unwrap();
        let line = one_line(&pretty);
        assert!(!line.contains(&b'\n'));
        assert_eq!(v(&line), json!({"a": "x\ny", "b": [1, 2]}));
    }
}
