//! Arguments for auto-ontology-mcp's tools, one object per call: `entities` ->
//! `define_entity`, `records` -> `add_records`, `concepts` -> `save_concept`,
//! `passages` + `source` -> `save_passages`, `glossary` -> `save_glossary`.
//! `tests/aom_contract.rs` validates them against the tool schemas copied from
//! auto-ontology-mcp (`tests/fixtures/aom/`); bump [`CONTRACT_VERSION`] when the
//! shape changes.
//!
//! Since 1.4 a superseded or retracted fact carries its status: records `_status` and
//! `_retracted_reason`, `save_concept` relations `status` and `retracted_reason`. The
//! store matches records by key whatever their status, so an old version is sent before
//! the current record of its key, which then updates the row (see `fold_versions`).

use chrono::{Datelike, NaiveDate, NaiveTime};
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tracing::debug;
use unicode_normalization::UnicodeNormalization;

use crate::ir::{FactStatus, OntologyIR};
use crate::pipeline::resolver::to_snake_case;

/// The consumer this output is written for, stated in `meta.contract`.
pub const CONTRACT: &str = "auto-ontology-mcp";
/// Version of the tool-argument contract, stated in `meta.contract_version`.
pub const CONTRACT_VERSION: &str = "1.4";

/// One line a downstream store can keep with a record: where the fact comes from and
/// what accepted it.
fn lineage_note(l: &crate::ir::FactLineage) -> String {
    format!(
        "lineage: accepted_by={}; strategy={}; models={}; source_blake3={}",
        l.accepted_by,
        l.strategy,
        l.models.join(","),
        l.source_blake3
    )
}

/// auto-ontology-mcp's `to_ident`: camelCase split, anything but ASCII letters and
/// digits to `_`, lowercase, a leading digit prefixed with `t_`, at most `max` chars.
/// Names with no ASCII left (`이름`) get `<fallback>_<hash>`.
fn ident(name: &str, fallback: &str, max: usize) -> String {
    let mut spaced = String::with_capacity(name.len() + 4);
    let mut prev_lower_digit = false;
    for c in name.trim().chars() {
        if c.is_ascii_uppercase() && prev_lower_digit {
            spaced.push(' ');
        }
        prev_lower_digit = c.is_ascii_lowercase() || c.is_ascii_digit();
        spaced.push(c);
    }
    let mut out = String::with_capacity(spaced.len());
    for c in spaced.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('_') {
            out.push('_');
        }
    }
    let mut out = out.trim_matches('_').to_string();
    if out.is_empty() {
        let h = blake3::hash(name.as_bytes()).to_hex();
        out = format!("{fallback}_{}", &h[..8]);
    }
    if out.starts_with(|c: char| c.is_ascii_digit()) {
        out = format!("t_{out}");
    }
    out.truncate(max);
    out.trim_end_matches('_').to_string()
}

/// Column name auto-ontology-mcp accepts: snake_case ASCII, never `id` or `_*`.
fn column_name(prop: &str) -> String {
    match ident(prop, "col", 63).as_str() {
        "id" => "external_id".to_string(),
        other => other.to_string(),
    }
}

/// Validate and normalize a temporal metadata value to match auto-ontology-mcp's
/// `_coerce_temporal()` rules:
/// - 4-digit year integer (`1000..=9999`) or string (`"2020"`) -> `"YYYY"`
/// - year-month `YYYY-M`/`YYYY-MM` (`-`/`/`/`.` separators, month `1..=12`) -> `"YYYY-MM"`
/// - calendar date `YYYY-M-D`/`YYYY-MM-DD` (`-`/`/`/`.` separators) -> `"YYYY-MM-DD"`
/// - ISO 8601 timestamp (`YYYY-MM-DDTHH:MM...` or `YYYY-MM-DD HH:MM...`, with range checks)
///
/// Rejects `null`, empty/whitespace strings, booleans, floats, arrays/objects, out-of-range
/// calendar dates/times, and non-date strings such as `"present"` or `"not-a-date"`.
pub(crate) fn normalize_temporal(value: &Value) -> Option<String> {
    match value {
        Value::Number(n) => {
            let year = n.as_i64()?;
            if (1000..=9999).contains(&year) {
                Some(format!("{year:04}"))
            } else {
                None
            }
        }
        Value::String(raw) => normalize_temporal_str(raw),
        _ => None,
    }
}

fn month_last_day(year: i32, month: u32) -> u32 {
    if month == 12 {
        return 31;
    }
    NaiveDate::from_ymd_opt(year, month + 1, 1)
        .and_then(|d| d.pred_opt())
        .map(|d| d.day())
        .unwrap_or(31)
}

/// Normalizes a temporal value to an inclusive start date (`YYYY-MM-DD`).
/// `YYYY` -> `YYYY-01-01`, `YYYY-MM` -> `YYYY-MM-01`, timestamps -> date prefix.
pub(crate) fn temporal_start_bound(value: &Value) -> Option<String> {
    let norm = normalize_temporal(value)?;
    if norm.len() == 4 {
        Some(format!("{norm}-01-01"))
    } else if norm.len() == 7 {
        Some(format!("{norm}-01"))
    } else if norm.len() >= 10 {
        Some(norm[..10].to_string())
    } else {
        None
    }
}

/// Normalizes a temporal value to an end date (`YYYY-MM-DD`).
/// `YYYY` -> `YYYY-12-31`, `YYYY-MM` -> `YYYY-MM-<last_day>`, timestamps -> date prefix.
pub(crate) fn temporal_end_bound(value: &Value) -> Option<String> {
    let norm = normalize_temporal(value)?;
    if norm.len() == 4 {
        Some(format!("{norm}-12-31"))
    } else if norm.len() == 7 {
        let year = norm[..4].parse::<i32>().ok()?;
        let month = norm[5..7].parse::<u32>().ok()?;
        let last = month_last_day(year, month);
        Some(format!("{norm}-{last:02}"))
    } else if norm.len() >= 10 {
        Some(norm[..10].to_string())
    } else {
        None
    }
}

fn has_nonempty_prop(props: &BTreeMap<String, Value>, key: &str) -> bool {
    props
        .get(key)
        .is_some_and(|v| !v.is_null() && v.as_str().map(|s| !s.trim().is_empty()).unwrap_or(true))
}

/// True when two relations competing for the same cardinality slot have overlapping
/// validity intervals:
/// - (a) Neither has `valid_until`: both are active/open-ended -> conflict.
/// - (b) One has `valid_until` and the other has neither `valid_from` nor `valid_until`:
///   past fact vs current fact -> non-conflict.
/// - (c) Otherwise compare normalized start/end bounds (`YYYY`, `YYYY-MM`, fullwidth
///   digits and `-`/`/`/`.`, single-digit month/day); `valid_until <= valid_from` is
///   non-overlapping, overlapping intervals conflict.
pub(crate) fn relations_temporally_conflict(
    a: &BTreeMap<String, Value>,
    b: &BTreeMap<String, Value>,
) -> bool {
    let a_has_until = has_nonempty_prop(a, "valid_until");
    let b_has_until = has_nonempty_prop(b, "valid_until");
    if !a_has_until && !b_has_until {
        return true;
    }

    let a_from = a.get("valid_from").and_then(temporal_start_bound);
    let a_until = a.get("valid_until").and_then(temporal_end_bound);
    let b_from = b.get("valid_from").and_then(temporal_start_bound);
    let b_until = b.get("valid_until").and_then(temporal_end_bound);

    if (a_has_until && !b_has_until && b_from.is_none())
        || (b_has_until && !a_has_until && a_from.is_none())
    {
        return false;
    }

    if (a_has_until && a_until.is_none()) || (b_has_until && b_until.is_none()) {
        return false;
    }

    if let (Some(au), Some(bf)) = (a_until.as_deref(), b_from.as_deref()) {
        if au <= bf {
            return false;
        }
    }
    if let (Some(bu), Some(af)) = (b_until.as_deref(), a_from.as_deref()) {
        if bu <= af {
            return false;
        }
    }
    true
}

fn is_date_sep(b: u8) -> bool {
    matches!(b, b'-' | b'/' | b'.')
}

fn parse_ascii_u32(s: &str) -> Option<u32> {
    if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    s.parse::<u32>().ok()
}

fn parse_calendar_date(s: &str) -> Option<NaiveDate> {
    if !s.is_ascii() || s.len() < 8 || s.len() > 10 {
        return None;
    }
    let bytes = s.as_bytes();
    if !is_date_sep(bytes[4]) {
        return None;
    }
    let year = parse_ascii_u32(&s[..4])?;
    if !(1000..=9999).contains(&year) {
        return None;
    }
    let rest = &s[5..];
    let sep2 = rest.bytes().position(is_date_sep)?;
    let month_str = &rest[..sep2];
    let day_str = &rest[sep2 + 1..];
    if !(1..=2).contains(&month_str.len()) || !(1..=2).contains(&day_str.len()) {
        return None;
    }
    let month = parse_ascii_u32(month_str)?;
    let day = parse_ascii_u32(day_str)?;
    NaiveDate::from_ymd_opt(year as i32, month, day)
}

fn normalize_temporal_input(raw: &str) -> String {
    raw.nfkc()
        .map(|c| match c {
            '\u{0660}'..='\u{0669}' => char::from(b'0' + (c as u32 - 0x0660) as u8),
            '\u{06F0}'..='\u{06F9}' => char::from(b'0' + (c as u32 - 0x06F0) as u8),
            other => other,
        })
        .collect()
}

fn normalize_temporal_str(raw: &str) -> Option<String> {
    let normalized = normalize_temporal_input(raw);
    let s = normalized.trim();
    if s.is_empty() || !s.is_ascii() {
        return None;
    }

    // 4-digit year: "2020"
    if s.len() == 4 {
        let year = parse_ascii_u32(s)?;
        return (1000..=9999).contains(&year).then(|| format!("{year:04}"));
    }

    // Year-month: "2024-6", "2024/06", "2024.6"
    if (6..=7).contains(&s.len()) && is_date_sep(s.as_bytes()[4]) {
        let year = parse_ascii_u32(&s[..4])?;
        let month = parse_ascii_u32(&s[5..])?;
        if (1000..=9999).contains(&year) && (1..=12).contains(&month) {
            return Some(format!("{year:04}-{month:02}"));
        }
        return None;
    }

    // Calendar date: "2024-03-05", "2024/3/5", "2024.3.5"
    if let Some(date) = parse_calendar_date(s) {
        return Some(date.format("%Y-%m-%d").to_string());
    }

    // ISO 8601 timestamp: "YYYY-MM-DDTHH:MM[:SS[.fff]][Z|+HH:MM|-HH:MM]" (or space separator)
    let split_pos = s.bytes().position(|b| matches!(b, b'T' | b't' | b' '))?;
    let date_part = &s[..split_pos];
    let time_tz = &s[split_pos + 1..];
    if time_tz.is_empty() {
        return None;
    }
    let date = parse_calendar_date(date_part)?;

    let (time_part, tz_norm) = if let Some(stripped) = time_tz
        .strip_suffix('Z')
        .or_else(|| time_tz.strip_suffix('z'))
    {
        (stripped, Some("Z".to_string()))
    } else if let Some(tz_pos) = time_tz.bytes().position(|b| matches!(b, b'+' | b'-')) {
        let sign = &time_tz[tz_pos..tz_pos + 1];
        let offset = &time_tz[tz_pos + 1..];
        let (tz_h, tz_m) = if offset.len() == 5 && offset.as_bytes()[2] == b':' {
            (
                parse_ascii_u32(&offset[..2])?,
                parse_ascii_u32(&offset[3..5])?,
            )
        } else if offset.len() == 4 {
            (
                parse_ascii_u32(&offset[..2])?,
                parse_ascii_u32(&offset[2..4])?,
            )
        } else {
            return None;
        };
        if tz_h > 23 || tz_m > 59 {
            return None;
        }
        (
            &time_tz[..tz_pos],
            Some(format!("{sign}{tz_h:02}:{tz_m:02}")),
        )
    } else {
        (time_tz, None)
    };

    let (hms_part, frac_part) = match time_part.split_once('.') {
        Some((hms, frac)) => {
            if frac.is_empty() || frac.len() > 9 || !frac.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            (hms, Some(frac))
        }
        None => (time_part, None),
    };

    let mut parts = hms_part.split(':');
    let h_str = parts.next()?;
    let m_str = parts.next()?;
    let s_opt = parts.next();
    if parts.next().is_some() {
        return None;
    }
    if h_str.len() != 2 || m_str.len() != 2 {
        return None;
    }
    let hour = parse_ascii_u32(h_str)?;
    let min = parse_ascii_u32(m_str)?;
    let sec = match s_opt {
        Some(sec_str) => {
            if sec_str.len() != 2 {
                return None;
            }
            parse_ascii_u32(sec_str)?
        }
        None => {
            if frac_part.is_some() {
                return None;
            }
            0
        }
    };
    NaiveTime::from_hms_opt(hour, min, sec)?;

    let mut out = format!("{}T{hour:02}:{min:02}:{sec:02}", date.format("%Y-%m-%d"));
    if let Some(frac) = frac_part {
        out.push('.');
        out.push_str(frac);
    }
    if let Some(tz) = tz_norm {
        out.push_str(&tz);
    }
    Some(out)
}

/// A key value in one form across documents: Unicode NFKC, whitespace collapsed.
fn canonical_key_value(v: &Value) -> Value {
    match v {
        Value::String(s) => Value::String(
            s.nfkc()
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" "),
        ),
        other => other.clone(),
    }
}

/// Passage kinds auto-ontology-mcp knows; verbatim kinds (`excerpt`, `source`, `ocr`,
/// `transcript`) are quotes.
fn passage_kind(kind: &str) -> &'static str {
    match kind {
        "summary" => "summary",
        "note" => "note",
        _ => "quote",
    }
}

fn map_column_type(raw: &str) -> String {
    if raw.starts_with("ref:") {
        return raw.to_string();
    }
    match raw.to_lowercase().as_str() {
        "integer" | "int" => "integer".to_string(),
        "number" | "float" => "number".to_string(),
        "date" => "date".to_string(),
        "datetime" => "datetime".to_string(),
        "boolean" | "bool" => "boolean".to_string(),
        _ => "text".to_string(),
    }
}

fn to_display_name(snake: &str) -> String {
    snake
        .split('_')
        .filter(|p| !p.is_empty())
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                None => String::new(),
                Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn pluralize_table(name: &str) -> String {
    let base = ident(name, "entity", 60);
    if base.ends_with('s') {
        base
    } else if base.ends_with('y') && !base.ends_with("ay") && !base.ends_with("ey") {
        format!("{}ies", &base[..base.len() - 1])
    } else {
        format!("{base}s")
    }
}

/// Only evidence that was not rejected by the verifier is carried into MCP records.
/// Grounded strategies mark every emitted quote `verified: true`; legacy strategies leave it unset.
fn verified_evidence(p: &crate::ir::Provenance) -> Option<&str> {
    if p.verified == Some(false) {
        return None;
    }
    p.evidence.as_deref()
}

/// Snake-case column type of a property value seen without a schema definition.
fn observed_type(values: &[&Value]) -> &'static str {
    let mut t: Option<&'static str> = None;
    for v in values {
        let x = match v {
            Value::Null => continue,
            Value::Bool(_) => "boolean",
            Value::Number(n) if n.is_i64() || n.is_u64() => "integer",
            Value::Number(_) => "number",
            _ => "text",
        };
        t = Some(match (t, x) {
            (None, x) => x,
            (Some(a), b) if a == b => a,
            (Some("integer"), "number") | (Some("number"), "integer") => "number",
            _ => "text",
        });
    }
    t.unwrap_or("text")
}

/// Table and column names auto-ontology-mcp gets for one entity type: what
/// `define_entity` creates and what `property_graph` states under `auto_ontology_mcp`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct StoreNames {
    /// The entity type's name.
    #[serde(skip)]
    pub entity_type: String,
    pub table: String,
    /// Property name -> column name, for every schema property and every property seen
    /// on a record of this type.
    pub columns: BTreeMap<String, String>,
    /// Properties in column order (schema first, then observed), for `define_entity`.
    #[serde(skip)]
    pub order: Vec<String>,
}

/// Store names for every type that gets a `define_entity`: schema types first (in
/// schema order), then types seen only in the extraction (hybrid and auto modes).
/// Both `auto_ontology_mcp` and `property_graph` call this, so the names agree.
pub fn store_names(ir: &OntologyIR) -> Vec<StoreNames> {
    let mut seen: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for ent in &ir.entities {
        let slot = seen.entry(ent.entity_type.as_str()).or_default();
        for k in ent.properties.keys() {
            slot.insert(k.as_str());
        }
    }
    let mut type_order: Vec<&str> = ir
        .schema
        .entity_types
        .iter()
        .map(|t| t.name.as_str())
        .collect();
    for t in seen.keys() {
        if !type_order.contains(t) {
            type_order.push(t);
        }
    }
    type_order
        .into_iter()
        .map(|type_name| {
            let mut order: Vec<String> = Vec::new();
            if let Some(et) = ir.schema.entity_types.iter().find(|t| t.name == type_name) {
                order.extend(et.properties.keys().cloned());
            }
            for p in seen.get(type_name).into_iter().flatten() {
                if !order.iter().any(|o| o == p) {
                    order.push(p.to_string());
                }
            }
            StoreNames {
                entity_type: type_name.to_string(),
                table: pluralize_table(type_name),
                columns: order.iter().map(|p| (p.clone(), column_name(p))).collect(),
                order,
            }
        })
        .collect()
}

/// The name auto-ontology-mcp gives a multi-column key (`lines(a, b) → pairs(x, y)`):
/// the schema's `key_name` when the reader kept the source's, else one made from the
/// store tables [`store_names`] gives both ends. `None` for a relation of one column.
pub fn relation_key_name(
    rt: &crate::schema::RelationTypeDef,
    names: &[StoreNames],
) -> Option<String> {
    if rt.key_columns.is_empty() {
        return None;
    }
    if let Some(n) = rt.key_name.as_deref().filter(|n| !n.trim().is_empty()) {
        return Some(n.to_string());
    }
    let table = |ty: &str| {
        names
            .iter()
            .find(|n| n.entity_type == ty)
            .map(|n| n.table.clone())
            .unwrap_or_else(|| pluralize_table(ty))
    };
    Some(crate::schema::key_name(
        &table(&rt.source),
        &table(&rt.target),
        &rt.key_columns,
    ))
}

/// The snake_case verb auto-ontology-mcp accepts for a relation name (2 to 41 chars).
pub(crate) fn relation_verb(name: &str) -> String {
    let verb = ident(name, "rel", 41);
    if verb.len() < 2 {
        format!("{verb}_rel")
    } else {
        verb
    }
}

/// Description of a type-level relation saved between entity Terms; the schema reader
/// (`src/schema/aom.rs`) takes the relation type's exact name back from it.
pub const RELATION_TYPE_PREFIX: &str = "Relation type ";

/// Heading of the body section that keeps a type's declared IRIs on its entity Term.
pub const ONTOLOGY_HEADING: &str = "## Ontology";

/// `save_concept` arguments that keep the schema on the entity Terms `define_entity`
/// created: each relation type as a relation from its source type to its target type,
/// `subclass_of` as `is_a`, `disjoint_with` as `disjoint_with`, and the IRIs the user
/// declared in the body.
fn type_concepts(ir: &OntologyIR) -> Vec<Value> {
    let schema = &ir.schema;
    let mut out = Vec::new();
    for et in &schema.entity_types {
        if et.name.trim().is_empty() {
            continue;
        }
        let mut relations: Vec<Value> = Vec::new();
        if let Some(parent) = et
            .subclass_of
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            relations.push(json!({
                "relation": "is_a",
                "target": parent,
                "description": format!("{} is a subtype of {}", et.name, parent)
            }));
        }
        for other in et
            .disjoint_with
            .iter()
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            relations.push(json!({
                "relation": "disjoint_with",
                "target": other,
                "description": format!("No {} is also a {}", et.name, other)
            }));
        }
        for rt in schema.relation_types.iter().filter(|r| r.source == et.name) {
            let target = rt.target.trim();
            if rt.name.trim().is_empty() || target.is_empty() {
                continue;
            }
            let verb = relation_verb(&rt.name);
            if verb.trim().is_empty() {
                continue;
            }
            relations.push(json!({
                "relation": verb,
                "target": target,
                "description": format!(
                    "{RELATION_TYPE_PREFIX}{} from {} to {}",
                    rt.name, rt.source, target
                )
            }));
        }
        let user_iri = et
            .iri
            .as_ref()
            .filter(|_| et.iri_source != Some(crate::schema::IriSource::Builtin));
        let mut lines: Vec<String> = Vec::new();
        if let Some(iri) = user_iri {
            lines.push(format!("- IRI: {iri}"));
        }
        for s in &et.same_as {
            lines.push(format!("- Same as: {s}"));
        }
        if relations.is_empty() && lines.is_empty() {
            continue;
        }
        let mut c = json!({
            "name": et.name,
            "description": et
                .description
                .clone()
                .unwrap_or_else(|| format!("{} entity", et.name)),
            "relations": relations
        });
        if !lines.is_empty() {
            c["body"] = json!(format!("{ONTOLOGY_HEADING}\n{}", lines.join("\n")));
        }
        out.push(c);
    }
    out
}

/// One warning per kind of schema rule the store cannot keep, with its count and targets.
fn store_loss_warnings(ir: &OntologyIR) -> Vec<String> {
    let schema = &ir.schema;
    let entity_names: BTreeSet<&str> = schema
        .entity_types
        .iter()
        .map(|e| e.name.as_str())
        .collect();
    let mut kinds: Vec<(&str, Vec<String>)> = Vec::new();
    let card: Vec<String> = schema
        .relation_types
        .iter()
        .filter_map(|r| r.cardinality.as_ref().map(|c| format!("{} {c}", r.name)))
        .collect();
    kinds.push(("cardinality", card));
    // Entity-level and column-level constraints are now preserved in `define_entity.ontology`
    // and `define_entity.columns[].constraints`; only relation-targeted constraints are lost.
    kinds.push((
        "constraints",
        schema
            .constraints
            .iter()
            .filter(|c| {
                let (ty, _) = c.split_target();
                !entity_names.contains(ty)
            })
            .map(|c| format!("{} {}", c.kind, c.target))
            .collect(),
    ));
    kinds.push((
        "relation properties",
        schema
            .relation_types
            .iter()
            .flat_map(|r| r.properties.keys().map(move |p| format!("{}.{p}", r.name)))
            .collect(),
    ));
    let mut rel_terms: Vec<String> = Vec::new();
    for r in &schema.relation_types {
        if let Some(iri) = r
            .iri
            .as_ref()
            .filter(|_| r.iri_source != Some(crate::schema::IriSource::Builtin))
        {
            rel_terms.push(format!("{} iri {iri}", r.name));
        }
        for s in &r.same_as {
            rel_terms.push(format!("{} same_as {s}", r.name));
        }
        if let Some(p) = &r.subclass_of {
            rel_terms.push(format!("{} subclass_of {p}", r.name));
        }
    }
    kinds.push(("relation type iri, same_as and subclass_of", rel_terms));
    let wildcard_sources: Vec<String> = schema
        .relation_types
        .iter()
        .filter(|r| r.source.trim() == "*")
        .map(|r| format!("{} * -> {}", r.name, r.target))
        .collect();
    kinds.push(("wildcard-source relation types", wildcard_sources));
    kinds
        .into_iter()
        .filter(|(_, items)| !items.is_empty())
        .map(|(kind, items)| {
            format!(
                "auto_ontology_mcp: the store keeps no {kind} ({}): {}",
                items.len(),
                items.join("; ")
            )
        })
        .collect()
}

/// Batch-level options for `auto_ontology_mcp` `records[]` (`add_records`) serialization.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AomSerializeOptions {
    pub on_conflict: crate::schema::AomOnConflict,
    pub create_missing_refs: bool,
}

impl Default for AomSerializeOptions {
    fn default() -> Self {
        Self {
            on_conflict: crate::schema::AomOnConflict::Update,
            create_missing_refs: true,
        }
    }
}

/// A record's key as the store matches it (`lower(trim(...))` on text), or `None` when a
/// key column is missing (the store then inserts a new row).
fn record_key(row: &Map<String, Value>, keys: &[String]) -> Option<Vec<String>> {
    if keys.is_empty() {
        return None;
    }
    keys.iter()
        .map(|k| match row.get(k) {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) => Some(s.trim().to_lowercase()),
            Some(v) => Some(v.to_string()),
        })
        .collect()
}

/// The non-key, non-metadata values of a row, as `amount=1000; paid_on=2026-11-02`.
fn row_values(row: &Map<String, Value>, keys: &[String]) -> String {
    row.iter()
        .filter(|(k, _)| !k.starts_with('_') && !keys.contains(k))
        .map(|(k, v)| match v {
            Value::String(s) => format!("{k}={s}"),
            other => format!("{k}={other}"),
        })
        .collect::<Vec<_>>()
        .join("; ")
}

/// One record and the status of the fact it was written from.
type VersionedRow = (Map<String, Value>, Option<FactStatus>);

/// Where one record goes in its `add_records` batch ([`version_order`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Slot {
    /// A current record, or a retired one with a key of its own.
    Own,
    /// A retired version sent before the current record of its key.
    Folded,
    /// A retired version left out (named in the current record's `_note`).
    Omitted,
}

/// The order of one type's records, as indices into `statuses` / `keys` with their
/// [`Slot`]: retired versions first, then current records, in source order.
/// auto-ontology-mcp's `add_records` matches a row by its keys whatever its `_status`, so
/// a superseded or retracted version that shares its key with a current record cannot be
/// a second row: it is sent first and the current record updates that row, which moves the
/// old values into the store's `_value_history`. With `on_conflict` other than `update`
/// the current record would be skipped or refused, so such a version is left out.
fn version_order(
    statuses: &[Option<FactStatus>],
    keys: &[Option<Vec<String>>],
    update: bool,
) -> Vec<(usize, Slot)> {
    let current: BTreeSet<&Vec<String>> = statuses
        .iter()
        .zip(keys)
        .filter(|(st, _)| st.is_none())
        .filter_map(|(_, k)| k.as_ref())
        .collect();
    let mut out: Vec<(usize, Slot)> = Vec::with_capacity(statuses.len());
    for (i, st) in statuses.iter().enumerate() {
        if st.is_some() {
            let shared = keys[i].as_ref().is_some_and(|k| current.contains(k));
            out.push((
                i,
                match (shared, update) {
                    (false, _) => Slot::Own,
                    (true, true) => Slot::Folded,
                    (true, false) => Slot::Omitted,
                },
            ));
        }
    }
    out.extend(
        statuses
            .iter()
            .enumerate()
            .filter(|(_, st)| st.is_none())
            .map(|(i, _)| (i, Slot::Own)),
    );
    out
}

/// The IR entity indices of `of_type` in the order their records appear in the
/// `add_records` batch (left-out versions are not in it), for the loss report.
pub(crate) fn record_order(
    ir: &OntologyIR,
    of_type: &[usize],
    keys: &[String],
    update: bool,
) -> Vec<usize> {
    let statuses: Vec<Option<FactStatus>> =
        of_type.iter().map(|&i| ir.entities[i].status).collect();
    if statuses.iter().all(Option::is_none) {
        return of_type.to_vec();
    }
    let rec_keys: Vec<Option<Vec<String>>> = of_type
        .iter()
        .map(|&i| {
            let row: Map<String, Value> = ir.entities[i]
                .properties
                .iter()
                .map(|(k, v)| (column_name(k), canonical_key_value(v)))
                .collect();
            record_key(&row, keys)
        })
        .collect();
    version_order(&statuses, &rec_keys, update)
        .into_iter()
        .filter(|(_, slot)| *slot != Slot::Omitted)
        .map(|(i, _)| of_type[i])
        .collect()
}

/// One type's `add_records` rows in [`version_order`]. A current record whose key a
/// folded version shares says `_status: "unverified"` (the row held the old status), sets
/// to `null` the columns only the old version had, drops nothing of its own validity, and
/// names the old values in `_note`; the folded version leaves its `_valid_from` /
/// `_valid_until` to the current record.
fn fold_versions(
    entity: &str,
    rows: Vec<VersionedRow>,
    keys: &[String],
    on_conflict: crate::schema::AomOnConflict,
    folded: &mut usize,
    omitted: &mut Vec<String>,
) -> Vec<Value> {
    if rows.iter().all(|(_, st)| st.is_none()) {
        return rows.into_iter().map(|(r, _)| Value::Object(r)).collect();
    }
    let update = on_conflict == crate::schema::AomOnConflict::Update;
    let statuses: Vec<Option<FactStatus>> = rows.iter().map(|(_, st)| *st).collect();
    let rec_keys: Vec<Option<Vec<String>>> =
        rows.iter().map(|(r, _)| record_key(r, keys)).collect();
    let order = version_order(&statuses, &rec_keys, update);
    let mut rows: Vec<Option<Map<String, Value>>> =
        rows.into_iter().map(|(r, _)| Some(r)).collect();
    // key -> (columns the old versions set, "earlier value" notes)
    let mut history: BTreeMap<Vec<String>, (BTreeSet<String>, Vec<String>)> = BTreeMap::new();
    let mut out: Vec<Value> = Vec::with_capacity(rows.len());
    for (i, slot) in order {
        let mut row = rows[i].take().unwrap_or_default();
        if let (Some(st), Some(key), Slot::Folded | Slot::Omitted) =
            (statuses[i], &rec_keys[i], slot)
        {
            let mut note = format!(
                "earlier value ({}): {}",
                st.as_str(),
                row_values(&row, keys)
            );
            if let Some(r) = row
                .remove("_retracted_reason")
                .and_then(|r| r.as_str().map(str::to_string))
            {
                note.push_str(&format!(" (reason: {r})"));
            }
            let h = history.entry(key.clone()).or_default();
            h.1.push(note.clone());
            if slot == Slot::Omitted {
                omitted.push(format!("{entity} {note}"));
                continue;
            }
            // The current record writes the row's validity itself.
            row.remove("_valid_from");
            row.remove("_valid_until");
            h.0.extend(row.keys().filter(|k| !k.starts_with('_')).cloned());
            *folded += 1;
        } else if statuses[i].is_none() {
            if let Some((cols, notes)) = rec_keys[i].as_ref().and_then(|k| history.get(k)) {
                if update {
                    row.insert("_status".into(), json!("unverified"));
                    for c in cols {
                        row.entry(c.clone()).or_insert(Value::Null);
                    }
                }
                let mut note = row
                    .get("_note")
                    .and_then(Value::as_str)
                    .map(|n| format!("{n}; "))
                    .unwrap_or_default();
                note.push_str(&notes.join("; "));
                row.insert("_note".into(), json!(note));
            }
        }
        out.push(Value::Object(row));
    }
    out
}

pub fn serialize(ir: &OntologyIR) -> Value {
    serialize_with_options(ir, AomSerializeOptions::default())
}

pub fn serialize_with_options(ir: &OntologyIR, opts: AomSerializeOptions) -> Value {
    // Every type that has records needs a `define_entity`, and every record key a
    // column (see [`store_names`]).
    let mut seen_props: BTreeMap<&str, BTreeMap<&str, Vec<&Value>>> = BTreeMap::new();
    for ent in &ir.entities {
        let slot = seen_props.entry(ent.entity_type.as_str()).or_default();
        for (k, v) in &ent.properties {
            slot.entry(k.as_str()).or_default().push(v);
        }
    }
    let names = store_names(ir);

    // 1. Entity schema definitions -> `define_entity` arguments
    let mut keys_by_type: HashMap<&str, Vec<String>> = HashMap::new();
    let mut entity_defs: Vec<Value> = Vec::with_capacity(names.len());
    for sn in &names {
        let type_name = sn.entity_type.as_str();
        if type_name.trim().is_empty() {
            continue;
        }
        let et = ir.schema.entity_types.iter().find(|t| t.name == type_name);
        let mut columns: Vec<Value> = Vec::new();
        let mut col_names: BTreeSet<String> = BTreeSet::new();
        // Precompute declared keys (as column names) so columns can mark `key: true`.
        let mut all_col_names: BTreeSet<String> = sn.columns.values().cloned().collect();
        if all_col_names.is_empty() {
            all_col_names.insert("name".to_string());
        }
        let keys: Vec<String> = match et.filter(|et| !et.keys.is_empty()) {
            Some(et) => et.keys.iter().map(|k| column_name(k)).collect(),
            None => ["name", "title"]
                .into_iter()
                .find(|k| all_col_names.contains(*k))
                .map(str::to_string)
                .or_else(|| all_col_names.iter().next().cloned())
                .into_iter()
                .collect(),
        };
        let keys: Vec<String> = keys
            .into_iter()
            .filter(|k| all_col_names.contains(k))
            .collect();

        let is_col_constraint_kind = |k: &str| {
            matches!(
                k.to_ascii_lowercase().as_str(),
                "unique" | "pattern" | "range"
            )
        };
        let constraint_json = |c: &crate::schema::SchemaConstraint, include_target: bool| {
            let mut obj = Map::new();
            obj.insert("kind".into(), json!(c.kind));
            if include_target {
                obj.insert("target".into(), json!(c.target));
            }
            if c.kind.eq_ignore_ascii_case("pattern") {
                if let Some(pat) = c.params.get("pattern").and_then(Value::as_str) {
                    obj.insert("pattern".into(), json!(pat));
                }
            }
            if !c.params.is_null() {
                obj.insert("params".into(), c.params.clone());
            }
            Value::Object(obj)
        };

        for prop in &sn.order {
            let name = sn.columns[prop].clone();
            if !col_names.insert(name.clone()) {
                continue;
            }
            let display_name = to_display_name(&to_snake_case(prop));
            let col_constraints: Vec<Value> = ir
                .schema
                .constraints
                .iter()
                .filter(|c| {
                    let (ty, target_prop) = c.split_target();
                    let p = target_prop.or_else(|| c.property());
                    ty == type_name
                        && p.is_some_and(|tp| tp == prop || column_name(tp) == name)
                        && is_col_constraint_kind(&c.kind)
                })
                .map(|c| constraint_json(c, false))
                .collect();
            let is_key = keys.contains(&name);
            match et.and_then(|et| et.properties.get(prop)) {
                Some(col_def) => {
                    let mut col = json!({
                        "name": name,
                        "type": map_column_type(&col_def.prop_type),
                        "display_name": display_name,
                        "required": col_def.required
                    });
                    if let Some(ref vals) = col_def.enum_values {
                        col["enum_values"] = json!(vals);
                    }
                    if let Some(ref u) = col_def.unit {
                        col["unit"] = json!(u);
                    }
                    if let Some(ref d) = col_def.description {
                        col["description"] = json!(d);
                    }
                    if is_key {
                        col["key"] = json!(true);
                    }
                    if !col_constraints.is_empty() {
                        col["constraints"] = json!(col_constraints);
                    }
                    columns.push(col);
                }
                None => {
                    let values = seen_props
                        .get(type_name)
                        .and_then(|p| p.get(prop.as_str()))
                        .map(Vec::as_slice)
                        .unwrap_or(&[]);
                    let mut col = json!({
                        "name": name,
                        "type": observed_type(values),
                        "display_name": display_name,
                        "required": false
                    });
                    if is_key {
                        col["key"] = json!(true);
                    }
                    if !col_constraints.is_empty() {
                        col["constraints"] = json!(col_constraints);
                    }
                    columns.push(col);
                }
            }
        }
        if columns.is_empty() {
            col_names.insert("name".to_string());
            let mut col =
                json!({"name": "name", "type": "text", "display_name": "Name", "required": false});
            if keys.contains(&"name".to_string()) {
                col["key"] = json!(true);
            }
            columns.push(col);
        }

        keys_by_type.insert(type_name, keys.clone());

        // Type-level ontology block (AOM-187): emitted only when at least one rule is present.
        let mut ontology = Map::new();
        if let Some(et) = et {
            if let Some(ref parent) = et.subclass_of {
                ontology.insert("subclass_of".into(), json!(parent));
            }
            if !et.disjoint_with.is_empty() {
                ontology.insert("disjoint_with".into(), json!(et.disjoint_with));
            }
            if !et.keys.is_empty() && !keys.is_empty() {
                ontology.insert("key".into(), json!(keys));
            }
            if let Some(iri) = et
                .iri
                .as_ref()
                .filter(|_| et.iri_source != Some(crate::schema::IriSource::Builtin))
            {
                ontology.insert("iri".into(), json!(iri));
            }
            if !et.same_as.is_empty() {
                ontology.insert("same_as".into(), json!(et.same_as));
            }
        }
        let entity_constraints: Vec<Value> = ir
            .schema
            .constraints
            .iter()
            .filter(|c| {
                let (ty, target_prop) = c.split_target();
                if ty != type_name {
                    return false;
                }
                let p = target_prop.or_else(|| c.property());
                let emitted_on_col = p.is_some_and(|tp| col_names.contains(&column_name(tp)))
                    && is_col_constraint_kind(&c.kind);
                !emitted_on_col
            })
            .map(|c| constraint_json(c, true))
            .collect();
        // A multi-column foreign key: the store keeps the Term's `ontology.constraints` as
        // given, so the key's pairs and auto-ontology-mcp's name for it travel there.
        let mut entity_constraints = entity_constraints;
        for rt in ir
            .schema
            .relation_types
            .iter()
            .filter(|r| r.source == type_name)
        {
            let Some(key) = relation_key_name(rt, &names) else {
                continue;
            };
            entity_constraints.push(json!({
                "kind": "foreign_key",
                "target": type_name,
                "params": {
                    "relation": rt.name,
                    "references": rt.target,
                    "constraints": [key],
                    "key_columns": rt.key_columns,
                }
            }));
        }
        if !entity_constraints.is_empty() {
            ontology.insert("constraints".into(), json!(entity_constraints));
        }

        let mut def = json!({
            "name": type_name,
            "table": sn.table,
            "description": et
                .and_then(|et| et.description.clone())
                .unwrap_or_else(|| format!("{type_name} entity")),
            "keys": keys,
            "synonyms": et.map(|et| et.synonyms.clone()).unwrap_or_default(),
            "columns": columns
        });
        if !ontology.is_empty() {
            def["ontology"] = Value::Object(ontology);
        }
        entity_defs.push(def);
    }

    // 2. Records grouped by entity type -> `add_records` arguments
    let mut rows_by_entity: BTreeMap<String, Vec<VersionedRow>> = BTreeMap::new();
    let mut entity_name_by_id: HashMap<&str, String> = HashMap::new();
    let mut omitted_temporal: Vec<String> = Vec::new();

    for ent in &ir.entities {
        let display = ent
            .display_name()
            .filter(|n| !n.trim().is_empty())
            .unwrap_or_else(|| ent.id.clone());
        entity_name_by_id.insert(ent.id.as_str(), display.clone());
        if ent.entity_type.trim().is_empty() {
            continue;
        }

        let keys = keys_by_type.get(ent.entity_type.as_str());
        let mut row = Map::new();
        for (k, v) in &ent.properties {
            let col = column_name(k);
            let v = if keys.is_some_and(|ks| ks.contains(&col)) {
                canonical_key_value(v)
            } else {
                v.clone()
            };
            row.insert(col, v);
        }
        if let Some(first_prov) = ent.provenance.first() {
            row.insert(
                "_locator".to_string(),
                Value::String(first_prov.to_locator()),
            );
            if let Some(ev) = verified_evidence(first_prov) {
                row.insert("_evidence".to_string(), Value::String(ev.to_string()));
            }
        }
        if let Some(l) = &ent.lineage {
            row.insert("_note".to_string(), Value::String(lineage_note(l)));
        }
        for (prop, meta_col) in [
            ("valid_from", "_valid_from"),
            ("valid_until", "_valid_until"),
        ] {
            if let Some(v) = ent.properties.get(prop).filter(|v| !v.is_null()) {
                match normalize_temporal(v) {
                    Some(norm) => {
                        row.insert(meta_col.to_string(), Value::String(norm));
                    }
                    None => {
                        omitted_temporal.push(format!(
                            "{} {:?} {}={}",
                            ent.entity_type, display, meta_col, v
                        ));
                    }
                }
            }
        }
        if let Some(st) = ent.status {
            row.insert("_status".to_string(), json!(st.as_str()));
            if st == FactStatus::Retracted {
                if let Some(r) = ent
                    .retracted_reason
                    .as_deref()
                    .filter(|r| !r.trim().is_empty())
                {
                    row.insert("_retracted_reason".to_string(), json!(r));
                }
            }
        }
        rows_by_entity
            .entry(ent.entity_type.clone())
            .or_default()
            .push((row, ent.status));
    }

    let mut folded = 0usize;
    let mut omitted_versions: Vec<String> = Vec::new();
    let records: Vec<Value> = rows_by_entity
        .into_iter()
        .map(|(entity_name, rows)| {
            let keys = keys_by_type
                .get(entity_name.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let rows = fold_versions(
                &entity_name,
                rows,
                keys,
                opts.on_conflict,
                &mut folded,
                &mut omitted_versions,
            );
            json!({
                "entity": entity_name,
                "on_conflict": opts.on_conflict.as_str(),
                "create_missing_refs": opts.create_missing_refs,
                "records": rows
            })
        })
        .collect();

    // 3. Concepts with snake_case relation verbs -> `save_concept` arguments
    let status_by_id: HashMap<&str, Option<FactStatus>> = ir
        .entities
        .iter()
        .map(|e| (e.id.as_str(), e.status))
        .collect();
    let mut rels_by_source: HashMap<&str, Vec<Value>> = HashMap::new();
    for rel in &ir.relations {
        if rel.relation_type.trim().is_empty() {
            continue;
        }
        let verb = relation_verb(&rel.relation_type);
        let target_name = entity_name_by_id
            .get(rel.target_id.as_str())
            .cloned()
            .unwrap_or_else(|| rel.target_id.clone());
        let target_trimmed = target_name.trim();
        if verb.trim().is_empty() || target_trimmed.is_empty() {
            continue;
        }
        let evidence = rel
            .provenance
            .first()
            .and_then(verified_evidence)
            .map(str::to_string)
            .unwrap_or_default();

        rels_by_source
            .entry(rel.source_id.as_str())
            .or_default()
            .push({
                let description = match &rel.lineage {
                    Some(l) => format!("{} -> {} ({})", verb, target_trimmed, lineage_note(l)),
                    None => format!("{} -> {}", verb, target_trimmed),
                };
                let mut r = json!({
                    "relation": verb,
                    "target": target_trimmed,
                    "description": description,
                    "evidence": evidence
                });
                for prop in ["valid_from", "valid_until"] {
                    if let Some(v) = rel.properties.get(prop).filter(|v| !v.is_null()) {
                        match normalize_temporal(v) {
                            Some(norm) => {
                                r[prop] = Value::String(norm);
                            }
                            None => {
                                let source_name = entity_name_by_id
                                    .get(rel.source_id.as_str())
                                    .map(String::as_str)
                                    .unwrap_or(rel.source_id.as_str());
                                omitted_temporal.push(format!(
                                    "relation {} {} -> {} {}={}",
                                    source_name, verb, target_name, prop, v
                                ));
                            }
                        }
                    }
                }
                if !rel.properties.is_empty() {
                    r["properties"] = json!(rel.properties);
                }
                // A relation of a superseded or retracted entity version is no current
                // fact either.
                let status = rel
                    .status
                    .or_else(|| status_by_id.get(rel.source_id.as_str()).copied().flatten());
                if let Some(st) = status {
                    r["status"] = json!(st.as_str());
                    if st == FactStatus::Retracted {
                        if let Some(reason) = rel
                            .retracted_reason
                            .as_deref()
                            .filter(|x| !x.trim().is_empty())
                        {
                            r["retracted_reason"] = json!(reason);
                        }
                    }
                }
                r
            });
    }

    let mut concepts: Vec<Value> = type_concepts(ir);
    // Versions of one name share a Term: older versions first, so the current one's
    // description, body and relations are written last.
    let mut by_version: Vec<&crate::ir::Entity> = ir.entities.iter().collect();
    by_version.sort_by_key(|e| e.status.is_none());
    let first_concept = concepts.len();
    concepts.extend(by_version.into_iter().filter_map(|ent| {
            let name = ent
                .display_name()
                .filter(|n| !n.trim().is_empty())
                .unwrap_or_else(|| ent.id.clone());
            if name.trim().is_empty() {
                return None;
            }
            let locator = ent
                .provenance
                .first()
                .map(|p| p.to_locator())
                .unwrap_or_else(|| ir.meta.input_modality.as_str().to_string());
            let evidence = ent
                .provenance
                .first()
                .and_then(verified_evidence)
                .map(str::to_string)
                .unwrap_or_default();
            let description = format!("{} ({})", name, ent.entity_type);
            let mut body = format!(
                "## Overview\nType: {}\nProperties: {}",
                ent.entity_type,
                serde_json::to_string(&ent.properties).unwrap_or_default()
            );
            if let Some(l) = &ent.lineage {
                body.push_str(&format!(
                    "\n\n## Lineage\n- Accepted by: {}\n- Strategy: {}\n- Models: {}\n- Source BLAKE3: {}",
                    l.accepted_by,
                    l.strategy,
                    l.models.join(", "),
                    l.source_blake3
                ));
            }
            let relations = rels_by_source.remove(ent.id.as_str()).unwrap_or_default();

            Some(json!({
                "name": name,
                "description": description,
                "body": body,
                "synonyms": ent.aliases,
                "locator": locator,
                "evidence": evidence,
                "relations": relations
            }))
        }));
    // A relation the store already holds as superseded or retracted (from an older
    // version of the same Term) is current again only when said so.
    let mut retired_triples: BTreeSet<(String, String, String)> = BTreeSet::new();
    for c in &mut concepts[first_concept..] {
        let name = c["name"].as_str().unwrap_or_default().to_string();
        for r in c["relations"].as_array_mut().into_iter().flatten() {
            let triple = (
                name.clone(),
                r["relation"].as_str().unwrap_or_default().to_string(),
                r["target"].as_str().unwrap_or_default().to_string(),
            );
            if r.get("status").is_some() {
                retired_triples.insert(triple);
            } else if retired_triples.contains(&triple) {
                r["status"] = json!("unverified");
            }
        }
    }

    // 4. Passages -> `save_passages` items (kind is quote, summary or note)
    let passages: Vec<Value> = ir
        .passages
        .iter()
        .filter(|p| !p.text.trim().is_empty())
        .map(|p| {
            let mut v = json!({
                "text": p.text,
                "kind": passage_kind(&p.kind),
                "locator": p.locator,
                "terms": p.terms
            });
            if let Some(h) = &p.heading {
                v["heading"] = json!(h);
            }
            v
        })
        .collect();

    // 5. Glossary entries -> `save_glossary` items (require non-empty name and definition)
    let mut glossary: Vec<Value> = Vec::new();
    let mut omitted_glossary = 0usize;
    for g in &ir.glossary {
        let name = g.name.trim();
        let def = g.definition.trim();
        if name.is_empty() || def.is_empty() {
            omitted_glossary += 1;
            continue;
        }
        glossary.push(json!({
            "name": name,
            "definition": def
        }));
    }

    // 6. Held facts (conflicts, schema violations, unverified candidates)
    let held: Vec<Value> = ir
        .held
        .iter()
        .map(|h| {
            let quote = h
                .provenance
                .as_ref()
                .and_then(|p| p.evidence.as_deref())
                .filter(|q| !q.is_empty())
                .or_else(|| {
                    h.detail
                        .as_ref()
                        .and_then(|d| {
                            d.get("dropped_evidence")
                                .or_else(|| d.get("quote"))
                                .and_then(Value::as_str)
                        })
                        .filter(|q| !q.is_empty())
                });
            let split_ends = (h.kind == "relation")
                .then(|| h.name.split_once(" -> "))
                .flatten();
            let source_name = h
                .ends
                .source_name
                .as_deref()
                .or_else(|| split_ends.map(|(s, _)| s.trim()));
            let target_name = h
                .ends
                .target_name
                .as_deref()
                .or_else(|| split_ends.map(|(_, t)| t.trim()));

            let mut item = json!({
                "kind": h.kind,
                "type": h.fact_type,
                "name": h.name,
                "reason": h.reason.as_str(),
            });
            let obj = item.as_object_mut().unwrap();
            if let Some(q) = quote {
                obj.insert("quote".into(), json!(q));
            }
            if let Some(sn) = source_name {
                obj.insert("source_name".into(), json!(sn));
            }
            if let Some(tn) = target_name {
                obj.insert("target_name".into(), json!(tn));
            }
            if let Some(ref st) = h.ends.source_type {
                obj.insert("source_type".into(), json!(st));
            }
            if let Some(ref tt) = h.ends.target_type {
                obj.insert("target_type".into(), json!(tt));
            }
            if let Some(ref d) = h.detail {
                obj.insert("detail".into(), d.clone());
            }
            item
        })
        .collect();

    let mut meta = serde_json::to_value(&ir.meta).unwrap_or_else(|_| json!({}));
    if let Some(m) = meta.as_object_mut() {
        m.insert("contract".into(), json!(CONTRACT));
        m.insert("contract_version".into(), json!(CONTRACT_VERSION));
        let mut extra_warnings = store_loss_warnings(ir);
        if !omitted_temporal.is_empty() {
            extra_warnings.push(format!(
                "auto_ontology_mcp: omitted invalid temporal metadata ({}): {}",
                omitted_temporal.len(),
                omitted_temporal.join("; ")
            ));
        }
        if !omitted_versions.is_empty() {
            extra_warnings.push(format!(
                "auto_ontology_mcp: on_conflict={} keeps no second row of one key, so {} superseded or retracted version(s) travel in the current record's _note: {}",
                opts.on_conflict.as_str(),
                omitted_versions.len(),
                omitted_versions.join("; ")
            ));
        }
        if omitted_glossary > 0 {
            extra_warnings.push(format!(
                "auto_ontology_mcp: omitted {omitted_glossary} blank glossary entry(ies)"
            ));
        }
        if !extra_warnings.is_empty() {
            let w = m.entry("warnings").or_insert_with(|| json!([]));
            if let Some(a) = w.as_array_mut() {
                a.extend(extra_warnings.into_iter().map(Value::String));
            }
        }
    }
    debug!(
        entities = entity_defs.len(),
        records = ir.entities.len(),
        concepts = concepts.len(),
        passages = passages.len(),
        held = held.len(),
        folded_versions = folded,
        contract_version = CONTRACT_VERSION,
        "auto_ontology_mcp serialized"
    );

    let mut source = serde_json::to_value(&ir.source).unwrap_or_else(|_| json!({}));
    if let Some(obj) = source.as_object_mut() {
        if let Some(auth) = ir
            .source
            .tags
            .get("authority")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            obj.insert("authority".into(), Value::String(auth.to_string()));
        }
        let resolved_uri = ir
            .source
            .uri
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                ir.source
                    .tags
                    .get("uri")
                    .map(String::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            });
        match resolved_uri {
            Some(uri) => {
                obj.insert("uri".into(), Value::String(uri.to_string()));
            }
            None => {
                obj.remove("uri");
            }
        }
        if !obj.is_empty() {
            let has_title = obj
                .get("title")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            let has_uri = obj
                .get("uri")
                .and_then(Value::as_str)
                .is_some_and(|s| !s.trim().is_empty());
            if !has_title && !has_uri {
                obj.insert(
                    "title".into(),
                    Value::String(ir.meta.input_modality.as_str().to_string()),
                );
            }
        }
    }

    json!({
        "meta": meta,
        "source": source,
        "entities": entity_defs,
        "records": records,
        "concepts": concepts,
        "passages": passages,
        "glossary": glossary,
        "held": held
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::schema::AomOnConflict;

    fn row(v: Value) -> Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    fn versions() -> Vec<VersionedRow> {
        vec![
            (row(json!({"name": "Rent", "amount": 1200})), None),
            (
                row(json!({"name": "rent ", "amount": 1000, "memo": "typo",
                    "_valid_from": "2026-11-01"})),
                Some(FactStatus::Superseded),
            ),
            (
                row(json!({"name": "Taxi", "amount": 50, "_status": "retracted"})),
                Some(FactStatus::Retracted),
            ),
        ]
    }

    #[test]
    fn an_old_version_goes_before_the_current_record_of_its_key() {
        let (mut folded, mut omitted) = (0, Vec::new());
        let keys = vec!["name".to_string()];
        let out = fold_versions(
            "Expense",
            versions(),
            &keys,
            AomOnConflict::Update,
            &mut folded,
            &mut omitted,
        );
        let names: Vec<&str> = out.iter().map(|r| r["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["rent ", "Taxi", "Rent"]);
        assert_eq!((folded, omitted.len()), (1, 0));
        // The old version leaves its validity to the current record.
        assert!(out[0].get("_valid_from").is_none());
        let current = &out[2];
        assert_eq!(current["_status"], "unverified");
        assert_eq!(
            current["memo"],
            Value::Null,
            "a column only the old version had is cleared"
        );
        assert!(current["_note"].as_str().unwrap().contains("amount=1000"));
        // A withdrawn fact without a current version is its own row.
        assert_eq!(out[1]["_status"], "retracted");
    }

    #[test]
    fn without_update_the_old_version_is_named_not_sent() {
        let (mut folded, mut omitted) = (0, Vec::new());
        let keys = vec!["name".to_string()];
        let out = fold_versions(
            "Expense",
            versions(),
            &keys,
            AomOnConflict::Skip,
            &mut folded,
            &mut omitted,
        );
        let names: Vec<&str> = out.iter().map(|r| r["name"].as_str().unwrap()).collect();
        assert_eq!(names, ["Taxi", "Rent"]);
        assert_eq!((folded, omitted.len()), (0, 1));
        assert!(out[1].get("_status").is_none());
        assert!(out[1].get("memo").is_none());
        assert!(out[1]["_note"].as_str().unwrap().contains("superseded"));
    }
}
