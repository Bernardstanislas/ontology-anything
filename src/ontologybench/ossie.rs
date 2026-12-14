//! Apache Ossie three-layer documents (semantic model, ontology, mapping) with EOB
//! `custom_extensions`, built from a profiled lake.

use serde_json::{json, Map as JsonMap, Value as Json};
use serde_yaml::{Mapping, Value};
use std::collections::{BTreeMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;

use super::lake::RawTable;
use super::profile::{ColumnProfile, Datatype, Join, TableProfile};

pub const OSSIE_VERSION: &str = "0.2.0.dev0";
pub const EOB_VERSION: &str = "0.2";

/// The three YAML documents of one unit.
#[derive(Debug, Clone)]
pub struct OssieDocs {
    pub semantic_model: Value,
    pub ontology: Value,
    pub mapping: Value,
}

/// Options that shape the documents but not the inference.
#[derive(Debug, Clone, Default)]
pub struct BuildInfo {
    /// Unit name, used for document names and file prefixes.
    pub unit: String,
    /// OntologyBench dataset (`bi-bench`, `fdabench`, `relbench`, `kramabench`).
    pub dataset: Option<String>,
    /// Lake files that were not read, kept as an EOB note.
    pub skipped: Vec<(String, String)>,
}

// ---------------------------------------------------------------------------
// Names
// ---------------------------------------------------------------------------

pub fn snake(s: &str) -> String {
    let mut out = String::new();
    let mut prev_lower = false;
    for c in s.chars() {
        if c.is_alphanumeric() {
            if c.is_uppercase() && prev_lower {
                out.push('_');
            }
            out.extend(c.to_lowercase());
            prev_lower = c.is_lowercase() || c.is_numeric();
        } else {
            if !out.ends_with('_') {
                out.push('_');
            }
            prev_lower = false;
        }
    }
    let out = out.trim_matches('_').to_string();
    if out.is_empty() {
        "x".into()
    } else if out.starts_with(|c: char| c.is_numeric()) {
        format!("t_{out}")
    } else {
        out
    }
}

pub fn pascal(s: &str) -> String {
    let mut out = String::new();
    for part in snake(s).split('_').filter(|p| !p.is_empty()) {
        let mut cs = part.chars();
        if let Some(f) = cs.next() {
            out.extend(f.to_uppercase());
            out.push_str(cs.as_str());
        }
    }
    if out.starts_with(|c: char| c.is_numeric()) {
        format!("T{out}")
    } else {
        out
    }
}

fn unique(base: String, taken: &mut HashSet<String>) -> String {
    let mut name = base.clone();
    let mut n = 2;
    while !taken.insert(name.clone()) {
        name = format!(
            "{base}{}{n}",
            if base.ends_with(char::is_numeric) {
                "_"
            } else {
                ""
            }
        );
        n += 1;
    }
    name
}

/// `"Col Name"`: a quoted SQL identifier, so any header survives the SQL parser.
pub fn quote_ident(s: &str) -> String {
    format!("\"{}\"", s.replace('"', "\"\""))
}

// ---------------------------------------------------------------------------
// YAML helpers
// ---------------------------------------------------------------------------

fn s(v: impl Into<String>) -> Value {
    Value::String(v.into())
}

fn map(pairs: Vec<(&str, Value)>) -> Value {
    let mut m = Mapping::new();
    for (k, v) in pairs {
        if !v.is_null() {
            m.insert(s(k), v);
        }
    }
    Value::Mapping(m)
}

fn seq(v: Vec<Value>) -> Value {
    Value::Sequence(v)
}

fn strs<I: IntoIterator<Item = S>, S: Into<String>>(it: I) -> Value {
    seq(it.into_iter().map(|x| s(x)).collect())
}

/// EOB block: `data` is a JSON string, as the format requires.
fn eob(data: JsonMap<String, Json>) -> Value {
    seq(vec![map(vec![
        ("vendor_name", s("EOB")),
        ("data", s(Json::Object(data).to_string())),
    ])])
}

fn ansi(expr: String) -> Value {
    map(vec![(
        "dialects",
        seq(vec![map(vec![
            ("dialect", s("ANSI_SQL")),
            ("expression", s(expr)),
        ])]),
    )])
}

// ---------------------------------------------------------------------------
// Builder
// ---------------------------------------------------------------------------

struct Names {
    dataset: Vec<String>,
    entity: Vec<String>,
    /// Per table, per column: (relationship name, value type concept or None for a join).
    rel: Vec<Vec<String>>,
    vt: Vec<Vec<String>>,
    /// Per join: the ontology relationship of a composite join (empty for single-column joins).
    comp_rel: Vec<String>,
}

fn single_join(joins: &[Join], ti: usize, ci: usize) -> Option<&Join> {
    joins
        .iter()
        .find(|j| j.from == ti && j.single().map(|(f, _)| f) == Some(ci))
}

fn names(tables: &[RawTable], joins: &[Join]) -> Names {
    let mut ds_taken = HashSet::new();
    let mut concept_taken: HashSet<String> = [
        "Event", "String", "Integer", "Decimal", "Float", "Boolean", "Date", "DateTime", "Any",
    ]
    .iter()
    .map(|x| x.to_string())
    .collect();
    let mut dataset = Vec::new();
    let mut entity = Vec::new();
    for t in tables {
        let file = t.rel_path.rsplit('/').next().unwrap_or(&t.rel_path);
        let stem = file.rsplit_once('.').map_or(file, |(a, _)| a);
        dataset.push(unique(snake(stem), &mut ds_taken));
        entity.push(unique(pascal(stem), &mut concept_taken));
    }
    let mut rel = Vec::new();
    let mut vt = Vec::new();
    let mut rel_taken: Vec<HashSet<String>> = Vec::new();
    for (ti, t) in tables.iter().enumerate() {
        let mut taken = HashSet::new();
        let mut r = Vec::new();
        let mut v = Vec::new();
        for (ci, c) in t.columns.iter().enumerate() {
            r.push(unique(snake(c), &mut taken));
            let is_join = single_join(joins, ti, ci).is_some();
            v.push(if is_join {
                String::new()
            } else {
                unique(format!("{}{}", entity[ti], pascal(c)), &mut concept_taken)
            });
        }
        rel.push(r);
        vt.push(v);
        rel_taken.push(taken);
    }
    let comp_rel = joins
        .iter()
        .map(|j| {
            if j.single().is_some() {
                String::new()
            } else {
                unique(snake(&entity[j.to]), &mut rel_taken[j.from])
            }
        })
        .collect();
    Names {
        dataset,
        entity,
        rel,
        vt,
        comp_rel,
    }
}

fn shape_regex() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"^[A-Za-z]+[-_]?[0-9]+$").expect("static regex"))
}

/// A format rule shared by every value of a code column, e.g. `^ITEM-[0-9]{6}$`.
fn code_format(values: &[Option<String>], prof: &ColumnProfile) -> Option<String> {
    if prof.datatype != Datatype::String || prof.distinct < 3 {
        return None;
    }
    let mut shape: Option<String> = None;
    for v in values.iter().flatten() {
        if !shape_regex().is_match(v) {
            return None;
        }
        let split = v.find(|c: char| c.is_ascii_digit())?;
        let (prefix, digits) = v.split_at(split);
        let s = format!("^{}[0-9]{{{}}}$", regex::escape(prefix), digits.len());
        match &shape {
            None => shape = Some(s),
            Some(x) if *x == s => {}
            Some(_) => return None,
        }
    }
    shape
}

/// Whether a rule is only an empirical observation over profiled rows or an approved,
/// enforceable domain constraint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RuleStatus {
    ObservedPattern,
    ConfirmedConstraint,
}

/// Full provenance and statistical metadata for a pattern or constraint discovered by Ossie.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct ObservedRule {
    pub value_type: String,
    pub column: String,
    pub expression: String,
    pub status: RuleStatus,
    pub sample_size: usize,
    pub satisfaction_rate: f64,
    pub exceptions: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub exception_samples: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub period: Option<(String, String)>,
    pub source: String,
    pub approved: bool,
}

/// Outcome of validating a candidate record value against a list of [`ObservedRule`]s.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RuleVerdict {
    Accepted,
    Warned(Vec<String>),
    Rejected(Vec<String>),
}

/// Infers the `(min_date, max_date)` observation period from any Date/DateTime column in `table`.
fn table_period(table: &RawTable, profile: &TableProfile) -> Option<(String, String)> {
    let mut min_d: Option<&str> = None;
    let mut max_d: Option<&str> = None;
    for (ci, cp) in profile.columns.iter().enumerate() {
        if !matches!(cp.datatype, Datatype::Date | Datatype::DateTime) {
            continue;
        }
        for v in table.values[ci].iter().flatten() {
            let s = v.trim();
            if s.is_empty() {
                continue;
            }
            if min_d.is_none_or(|m| s < m) {
                min_d = Some(s);
            }
            if max_d.is_none_or(|m| s > m) {
                max_d = Some(s);
            }
        }
    }
    match (min_d, max_d) {
        (Some(a), Some(b)) => Some((a.to_string(), b.to_string())),
        _ => None,
    }
}

/// Evaluates a candidate value (e.g., a negative refund `"-49.99"`) against a set of
/// [`ObservedRule`]s. Only `ConfirmedConstraint` rules with `approved == true` can reject;
/// `ObservedPattern` rules never reject a valid business exception such as a refund.
pub fn evaluate_value_against_rules(
    rules: &[ObservedRule],
    column: &str,
    value: &str,
) -> RuleVerdict {
    let mut rejected = Vec::new();
    let mut warned = Vec::new();
    let num = value.trim().parse::<f64>().ok();
    for r in rules.iter().filter(|r| r.column == column) {
        let violated = if r.expression.ends_with(" >= 0") {
            num.is_some_and(|v| v < 0.0)
        } else if let Some(rest) = r.expression.strip_prefix("regexp_matches(") {
            if let Some((_, pat_part)) = rest.split_once(", '") {
                let pat = pat_part.trim_end_matches("')");
                Regex::new(pat)
                    .map(|re| !re.is_match(value.trim()))
                    .unwrap_or(false)
            } else {
                false
            }
        } else {
            false
        };
        if violated {
            if r.status == RuleStatus::ConfirmedConstraint && r.approved {
                rejected.push(r.expression.clone());
            } else {
                warned.push(r.expression.clone());
            }
        }
    }
    if !rejected.is_empty() {
        RuleVerdict::Rejected(rejected)
    } else if !warned.is_empty() {
        RuleVerdict::Warned(warned)
    } else {
        RuleVerdict::Accepted
    }
}

/// Extracts both observed patterns (unapproved empirical observations, such as `amount >= 0`
/// over positive-only sample rows) and confirmed constraints (structural identifier formats
/// or explicitly approved rules), recording sample size, satisfaction rate, exceptions,
/// period, source, and approval status.
pub fn extract_observed_rules(
    table: &RawTable,
    profile: &TableProfile,
    entity_name: &str,
    approved_expressions: &HashSet<String>,
) -> Vec<ObservedRule> {
    let period = table_period(table, profile);
    let mut rules = Vec::new();
    for (ci, c) in table.columns.iter().enumerate() {
        let cp = &profile.columns[ci];
        let is_key = profile.primary_key.contains(&ci);
        let vt = format!("{entity_name}{}", pascal(c));

        // Numeric non-negativity is an *observed pattern* unless explicitly approved,
        // because historical positive samples must not reject legitimate negative refunds.
        if matches!(cp.datatype, Datatype::Integer | Datatype::Decimal)
            && !is_key
            && !cp.is_year
            && cp.distinct > 1
            && cp.non_null > 0
        {
            let mut satisfied = 0usize;
            let mut exc_samples = Vec::new();
            for v in table.values[ci].iter().flatten() {
                if let Ok(n) = v.trim().parse::<f64>() {
                    if n >= 0.0 {
                        satisfied += 1;
                    } else if exc_samples.len() < 5 {
                        exc_samples.push(v.clone());
                    }
                }
            }
            let total = cp.non_null;
            let rate = if total > 0 {
                satisfied as f64 / total as f64
            } else {
                0.0
            };
            if rate >= 0.90 {
                let expr = format!("{vt} >= 0");
                let approved = approved_expressions.contains(&expr);
                rules.push(ObservedRule {
                    value_type: vt.clone(),
                    column: c.clone(),
                    expression: expr,
                    status: if approved {
                        RuleStatus::ConfirmedConstraint
                    } else {
                        RuleStatus::ObservedPattern
                    },
                    sample_size: total,
                    satisfaction_rate: (rate * 10_000.0).round() / 10_000.0,
                    exceptions: total.saturating_sub(satisfied),
                    exception_samples: exc_samples,
                    period: period.clone(),
                    source: table.rel_path.clone(),
                    approved,
                });
            }
        }

        // Uniform identifier code format on key/code columns is confirmed when 100% matched.
        if let Some(f) = code_format(&table.values[ci], cp) {
            let expr = format!("regexp_matches({vt}, '{f}')");
            let approved = is_key || approved_expressions.contains(&expr);
            rules.push(ObservedRule {
                value_type: vt,
                column: c.clone(),
                expression: expr,
                status: if approved {
                    RuleStatus::ConfirmedConstraint
                } else {
                    RuleStatus::ObservedPattern
                },
                sample_size: cp.non_null,
                satisfaction_rate: 1.0,
                exceptions: 0,
                exception_samples: Vec::new(),
                period: period.clone(),
                source: table.rel_path.clone(),
                approved,
            });
        }
    }
    rules
}

/// Hard `requires` constraints emitted on ValueTypes: only confirmed constraints (such as
/// key/code formats) become hard constraints; numeric non-negativity stays an observed
/// pattern in EOB `custom_extensions.observed_patterns` so legitimate refunds are not rejected.
fn constraints(
    vt: &str,
    values: &[Option<String>],
    p: &ColumnProfile,
    _is_key: bool,
) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(f) = code_format(values, p) {
        out.push(format!("regexp_matches({vt}, '{f}')"));
    }
    out
}

/// Tables of dated records that point at other tables (orders, payments, results): their
/// entities extend `Event`, the convention of the EOB guide. Calendar tables are dimensions.
fn event_tables(tables: &[RawTable], profiles: &[TableProfile], joins: &[Join]) -> Vec<bool> {
    tables
        .iter()
        .enumerate()
        .map(|(ti, t)| {
            let stem = super::profile::table_stem(&t.rel_path);
            let dated = profiles[ti]
                .columns
                .iter()
                .any(|c| matches!(c.datatype, Datatype::Date | Datatype::DateTime));
            let refers = joins.iter().any(|j| j.from == ti && j.to != ti);
            dated && refers && !["calendar", "date", "dim"].iter().any(|k| stem.contains(k))
        })
        .collect()
}

/// Measures and counts an analyst reaches for first: `SUM` of every additive numeric column
/// that is not a key, code or year, and `COUNT(DISTINCT key)` of every table another table
/// refers to.
fn metrics(
    tables: &[RawTable],
    profiles: &[TableProfile],
    joins: &[Join],
    n: &Names,
) -> Vec<Value> {
    const NOT_MEASURE: &[&str] = &[
        "id",
        "key",
        "code",
        "no",
        "nr",
        "number",
        "num",
        "zip",
        "phone",
        "rank",
        "position",
        "order",
        "lat",
        "lng",
        "lon",
        "latitude",
        "longitude",
    ];
    let mut out = Vec::new();
    let mut taken = HashSet::new();
    for (ti, t) in tables.iter().enumerate() {
        let p = &profiles[ti];
        let ds = &n.dataset[ti];
        for (ci, c) in p.columns.iter().enumerate() {
            let lname = super::profile::compact(&c.name);
            let in_join = joins.iter().any(|j| {
                (j.from == ti && j.from_cols.contains(&ci))
                    || (j.to == ti && j.to_cols.contains(&ci))
            });
            let measure = matches!(c.datatype, Datatype::Integer | Datatype::Decimal)
                && !p.primary_key.contains(&ci)
                && !in_join
                && !c.is_year
                && c.distinct > 1
                && !NOT_MEASURE.iter().any(|k| lname.ends_with(k));
            if measure {
                let name = unique(format!("total_{}_{}", ds, snake(&c.name)), &mut taken);
                out.push(map(vec![
                    ("name", s(name)),
                    (
                        "expression",
                        ansi(format!("SUM({ds}.{})", quote_ident(&t.columns[ci]))),
                    ),
                    ("datatype", s(c.datatype.as_str())),
                ]));
            }
        }
        if let [k] = p.primary_key[..] {
            if joins.iter().any(|j| j.to == ti && j.from != ti) {
                let name = unique(format!("{ds}_count"), &mut taken);
                out.push(map(vec![
                    ("name", s(name)),
                    (
                        "expression",
                        ansi(format!(
                            "COUNT(DISTINCT {ds}.{})",
                            quote_ident(&t.columns[k])
                        )),
                    ),
                    ("datatype", s("Integer")),
                ]));
            }
        }
    }
    out
}

pub fn build(
    tables: &[RawTable],
    profiles: &[TableProfile],
    joins: &[Join],
    info: &BuildInfo,
) -> OssieDocs {
    let n = names(tables, joins);
    let unit_snake = snake(&info.unit);
    let sm_name = unit_snake.clone();
    let on_name = pascal(&info.unit);
    let unit_file = info.unit.clone();

    // ------------------------------------------------------------- semantic model
    let mut datasets = Vec::new();
    for (ti, t) in tables.iter().enumerate() {
        let p = &profiles[ti];
        let mut fields = Vec::new();
        for (ci, c) in t.columns.iter().enumerate() {
            let cp = &p.columns[ci];
            let mut fe = JsonMap::new();
            if !cp.na_values.is_empty() {
                fe.insert("na_values".into(), json!(cp.na_values));
            }
            fields.push(map(vec![
                ("name", s(c.clone())),
                ("expression", ansi(quote_ident(c))),
                ("datatype", s(cp.datatype.as_str())),
                (
                    "dimension",
                    if cp.is_year {
                        map(vec![("is_time", Value::Bool(true))])
                    } else {
                        Value::Null
                    },
                ),
                (
                    "custom_extensions",
                    if fe.is_empty() { Value::Null } else { eob(fe) },
                ),
            ]));
        }
        let stem = t
            .rel_path
            .rsplit('/')
            .next()
            .and_then(|f| f.rsplit_once('.').map(|(a, _)| a))
            .unwrap_or(&t.rel_path)
            .to_string();
        let pk: Vec<String> = p
            .primary_key
            .iter()
            .map(|i| t.columns[*i].clone())
            .collect();
        let mut e = JsonMap::new();
        e.insert("source_kind".into(), json!(t.source_kind));
        e.insert("raw".into(), json!({"path": t.rel_path, "table": stem}));
        if !t.parse.is_empty() {
            e.insert("parse".into(), Json::Object(t.parse.clone()));
        }
        if !pk.is_empty() {
            e.insert("grain".into(), json!(pk));
        }
        let empty_approved = HashSet::new();
        let rules = extract_observed_rules(t, p, &n.entity[ti], &empty_approved);
        let observed: Vec<&ObservedRule> = rules
            .iter()
            .filter(|r| r.status == RuleStatus::ObservedPattern)
            .collect();
        let confirmed: Vec<&ObservedRule> = rules
            .iter()
            .filter(|r| r.status == RuleStatus::ConfirmedConstraint)
            .collect();
        if !observed.is_empty() {
            e.insert("observed_patterns".into(), json!(observed));
        }
        if !confirmed.is_empty() {
            e.insert("confirmed_constraints".into(), json!(confirmed));
        }
        e.insert(
            "note".into(),
            json!(format!(
                "{} rows profiled{}; key {} verified unique on the profiled rows",
                t.rows,
                if t.truncated {
                    " (file truncated for profiling)"
                } else {
                    ""
                },
                if pk.is_empty() {
                    "none".to_string()
                } else {
                    format!("{pk:?}")
                }
            )),
        );
        datasets.push(map(vec![
            ("name", s(n.dataset[ti].clone())),
            ("source", s(stem.clone())),
            (
                "primary_key",
                if pk.is_empty() {
                    Value::Null
                } else {
                    strs(pk.clone())
                },
            ),
            (
                "description",
                s(format!(
                    "Rows of the lake file {} ({} columns).",
                    t.rel_path,
                    t.columns.len()
                )),
            ),
            ("fields", seq(fields)),
            ("custom_extensions", eob(e)),
        ]));
    }
    let mut rels = Vec::new();
    let mut rel_taken = HashSet::new();
    for j in joins {
        let (fds, tds) = (&n.dataset[j.from], &n.dataset[j.to]);
        let base = format!("{fds}_to_{tds}");
        let name = if rel_taken.contains(&base) {
            unique(
                format!("{fds}_{}_to_{tds}", n.rel[j.from][j.from_cols[0]]),
                &mut rel_taken,
            )
        } else {
            unique(base, &mut rel_taken)
        };
        let mut e = JsonMap::new();
        e.insert("cardinality".into(), json!(j.cardinality));
        e.insert("join_type".into(), json!("equi"));
        e.insert(
            "confidence".into(),
            json!((j.containment * 1000.0).round() / 1000.0),
        );
        e.insert("note".into(), json!(j.evidence));
        rels.push(map(vec![
            ("name", s(name)),
            ("from", s(fds.clone())),
            ("to", s(tds.clone())),
            (
                "from_columns",
                strs(
                    j.from_cols
                        .iter()
                        .map(|c| tables[j.from].columns[*c].clone()),
                ),
            ),
            (
                "to_columns",
                strs(j.to_cols.iter().map(|c| tables[j.to].columns[*c].clone())),
            ),
            ("custom_extensions", eob(e)),
        ]));
    }
    let mut root_e = JsonMap::new();
    root_e.insert("eob_version".into(), json!(EOB_VERSION));
    root_e.insert(
        "source".into(),
        json!({"dataset": info.dataset.clone().unwrap_or_default(), "item": info.unit}),
    );
    root_e.insert(
        "provenance".into(),
        json!({"method": "converted", "author": format!("ontology-anything {} ossie adapter", env!("CARGO_PKG_VERSION"))}),
    );
    if !info.skipped.is_empty() {
        root_e.insert(
            "note".into(),
            json!(format!(
                "lake files not modelled: {}",
                info.skipped
                    .iter()
                    .map(|(p, r)| format!("{p} ({r})"))
                    .collect::<Vec<_>>()
                    .join("; ")
            )),
        );
    }
    let metrics = metrics(tables, profiles, joins, &n);
    let semantic_model = map(vec![
        ("version", s(OSSIE_VERSION)),
        ("name", s(sm_name.clone())),
        (
            "description",
            s(format!(
                "Data lake unit {} profiled from {} files.",
                info.unit,
                tables.len()
            )),
        ),
        ("datasets", seq(datasets)),
        (
            "relationships",
            if rels.is_empty() {
                Value::Null
            } else {
                seq(rels)
            },
        ),
        (
            "metrics",
            if metrics.is_empty() {
                Value::Null
            } else {
                seq(metrics)
            },
        ),
        ("custom_extensions", eob(root_e)),
    ]);

    // ------------------------------------------------------------- ontology
    let mut concepts = Vec::new();
    let mut value_types = Vec::new();
    let join_of = |ti: usize, ci: usize| single_join(joins, ti, ci);
    let events = event_tables(tables, profiles, joins);
    for (ti, t) in tables.iter().enumerate() {
        let p = &profiles[ti];
        let ent = &n.entity[ti];
        let mut crels = Vec::new();
        for (ci, c) in t.columns.iter().enumerate() {
            let cp = &p.columns[ci];
            let rname = &n.rel[ti][ci];
            let is_key = p.primary_key.contains(&ci);
            if let Some(j) = join_of(ti, ci) {
                let target = &n.entity[j.to];
                let c = &tables[ti].columns[ci];
                crels.push(map(vec![
                    ("name", s(rname.clone())),
                    (
                        "roles",
                        seq(vec![map(vec![("concept", s(target.clone()))])]),
                    ),
                    (
                        "multiplicity",
                        s(if j.cardinality == "one_to_one" {
                            "OneToOne"
                        } else {
                            "ManyToOne"
                        }),
                    ),
                    (
                        "verbalizes",
                        strs([format!("{{{ent}}} refers to {{{target}}} by {c}")]),
                    ),
                ]));
                continue;
            }
            let vt = &n.vt[ti][ci];
            let req = constraints(vt, &t.values[ci], cp, is_key || cp.unique);
            value_types.push(map(vec![
                ("concept", s(vt.clone())),
                ("type", s("ValueType")),
                ("extends", strs([cp.datatype.as_str()])),
                (
                    "requires",
                    if req.is_empty() {
                        Value::Null
                    } else {
                        strs(req)
                    },
                ),
            ]));
            let single_key = p.primary_key == [ci];
            crels.push(map(vec![
                ("name", s(rname.clone())),
                ("roles", seq(vec![map(vec![("concept", s(vt.clone()))])])),
                (
                    "multiplicity",
                    s(if single_key { "OneToOne" } else { "ManyToOne" }),
                ),
                ("verbalizes", strs([format!("{{{ent}}} has {c} {{{vt}}}")])),
            ]));
        }
        for (ji, j) in joins
            .iter()
            .enumerate()
            .filter(|(_, j)| j.from == ti && j.single().is_none())
        {
            let target = &n.entity[j.to];
            crels.push(map(vec![
                ("name", s(n.comp_rel[ji].clone())),
                (
                    "roles",
                    seq(vec![map(vec![("concept", s(target.clone()))])]),
                ),
                (
                    "multiplicity",
                    s(if j.cardinality == "one_to_one" {
                        "OneToOne"
                    } else {
                        "ManyToOne"
                    }),
                ),
                (
                    "verbalizes",
                    strs([format!("{{{ent}}} refers to {{{target}}}")]),
                ),
            ]));
        }
        let identify: Vec<String> = p
            .primary_key
            .iter()
            .map(|ci| n.rel[ti][*ci].clone())
            .collect();
        concepts.push(map(vec![
            ("concept", s(ent.clone())),
            ("type", s("EntityType")),
            (
                "extends",
                if events[ti] {
                    strs(["Event"])
                } else {
                    Value::Null
                },
            ),
            ("description", s(format!("One row of {}.", t.rel_path))),
            (
                "identify_by",
                if identify.is_empty() {
                    Value::Null
                } else {
                    strs(identify)
                },
            ),
            (
                "relationships",
                if crels.is_empty() {
                    Value::Null
                } else {
                    seq(crels)
                },
            ),
        ]));
    }
    if events.iter().any(|e| *e) {
        value_types.push(map(vec![
            ("concept", s("Event")),
            ("type", s("EntityType")),
            (
                "description",
                s("Root of the dated records that refer to other entities."),
            ),
        ]));
    }
    value_types.extend(concepts);
    let ontology = map(vec![
        ("version", s(OSSIE_VERSION)),
        ("name", s(on_name.clone())),
        (
            "description",
            s(format!("Concepts of data lake unit {}.", info.unit)),
        ),
        ("ontology", seq(value_types)),
    ]);

    // ------------------------------------------------------------- mapping
    let referent = |ti: usize, ci: usize| -> Value {
        let ds = &n.dataset[ti];
        let col = &tables[ti].columns[ci];
        let expr = format!("{ds}.{col}");
        match join_of(ti, ci) {
            Some(j) => {
                // A join column identifies the target through the target's single key.
                let key_rel = &n.rel[j.to][j.to_cols[0]];
                map(vec![
                    ("relationship", s(n.rel[ti][ci].clone())),
                    (
                        "referent_mappings",
                        seq(vec![map(vec![
                            ("relationship", s(key_rel.clone())),
                            ("expression", s(expr)),
                        ])]),
                    ),
                ])
            }
            None => map(vec![
                ("relationship", s(n.rel[ti][ci].clone())),
                ("expression", s(expr)),
            ]),
        }
    };
    let mut cms = Vec::new();
    for (ti, t) in tables.iter().enumerate() {
        let p = &profiles[ti];
        // Without a verified key the first column stands in, so every row can still be bound.
        let id_cols: Vec<usize> = if p.primary_key.is_empty() {
            vec![0]
        } else {
            p.primary_key.clone()
        };
        let id_refs: Vec<Value> = id_cols.iter().map(|ci| referent(ti, *ci)).collect();
        let mut children = Vec::new();
        for ci in 0..t.columns.len() {
            let expr = format!("{}.{}", n.dataset[ti], t.columns[ci]);
            let om = match join_of(ti, ci) {
                Some(j) => map(vec![
                    ("concept", s(n.entity[j.to].clone())),
                    (
                        "referent_mappings",
                        seq(vec![map(vec![
                            ("relationship", s(n.rel[j.to][j.to_cols[0]].clone())),
                            ("expression", s(expr)),
                        ])]),
                    ),
                ]),
                None => map(vec![
                    ("concept", s(n.vt[ti][ci].clone())),
                    ("expression", s(expr)),
                ]),
            };
            children.push(map(vec![
                ("relationship", s(n.rel[ti][ci].clone())),
                ("object_mapping", om),
            ]));
        }
        for (ji, j) in joins
            .iter()
            .enumerate()
            .filter(|(_, j)| j.from == ti && j.single().is_none())
        {
            let refs = j
                .from_cols
                .iter()
                .zip(&j.to_cols)
                .map(|(fc, tc)| {
                    map(vec![
                        ("relationship", s(n.rel[j.to][*tc].clone())),
                        (
                            "expression",
                            s(format!("{}.{}", n.dataset[ti], t.columns[*fc])),
                        ),
                    ])
                })
                .collect();
            children.push(map(vec![
                ("relationship", s(n.comp_rel[ji].clone())),
                (
                    "object_mapping",
                    map(vec![
                        ("concept", s(n.entity[j.to].clone())),
                        ("referent_mappings", seq(refs)),
                    ]),
                ),
            ]));
        }
        cms.push(map(vec![
            ("concept", s(n.entity[ti].clone())),
            (
                "object_mappings",
                if p.primary_key.is_empty() {
                    Value::Null
                } else {
                    seq(vec![map(vec![("referent_mappings", seq(id_refs.clone()))])])
                },
            ),
            (
                "link_mappings",
                seq(vec![map(vec![
                    (
                        "object_mapping",
                        map(vec![("referent_mappings", seq(id_refs))]),
                    ),
                    ("children", seq(children)),
                ])]),
            ),
        ]));
    }
    let mut annotations = Vec::new();
    for (ti, p) in profiles.iter().enumerate() {
        if p.primary_key.is_empty() {
            annotations.push(json!({
                "target": n.entity[ti],
                "note": "no unique column or column pair on the profiled rows; the first column stands in as identifier",
                "confidence": 0.3
            }));
        }
    }
    let mut map_e = JsonMap::new();
    map_e.insert("eob_version".into(), json!(EOB_VERSION));
    map_e.insert(
        "provenance".into(),
        json!({"method": "converted", "author": format!("ontology-anything {} ossie adapter", env!("CARGO_PKG_VERSION"))}),
    );
    if !annotations.is_empty() {
        map_e.insert("annotations".into(), Json::Array(annotations));
    }
    let mapping = map(vec![
        ("version", s(OSSIE_VERSION)),
        ("name", s(format!("{sm_name}_mapping"))),
        (
            "ontology_ref",
            map(vec![
                ("name", s(on_name)),
                ("iri", s(format!("./{unit_file}.ontology.yaml"))),
            ]),
        ),
        (
            "semantic_model_ref",
            map(vec![
                ("name", s(sm_name)),
                ("iri", s(format!("./{unit_file}.semantic_model.yaml"))),
            ]),
        ),
        ("concept_mappings", seq(cms)),
        ("custom_extensions", eob(map_e)),
    ]);
    OssieDocs {
        semantic_model,
        ontology,
        mapping,
    }
}

/// Field names per dataset, for checks and tests.
pub fn dataset_fields(sm: &Value) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    for ds in sm
        .get("datasets")
        .and_then(Value::as_sequence)
        .into_iter()
        .flatten()
    {
        let name = ds
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let fields = ds
            .get("fields")
            .and_then(Value::as_sequence)
            .into_iter()
            .flatten()
            .filter_map(|f| f.get("name").and_then(Value::as_str).map(str::to_string))
            .collect();
        out.insert(name, fields);
    }
    out
}
