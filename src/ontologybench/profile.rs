//! Data profiling for a masked lake: column datatypes, missing-value sentinels, keys and
//! joins, all inferred from the values alone (no names of keys or relationships are given).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::OnceLock;

use regex::Regex;
use tracing::debug;

use super::lake::{RawTable, TypeHint};
use crate::ir::temporal::{self, DayMonthOrder};

/// Ossie datatypes this adapter emits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Datatype {
    Boolean,
    Integer,
    Decimal,
    Date,
    DateTime,
    String,
}

impl Datatype {
    pub fn as_str(self) -> &'static str {
        match self {
            Datatype::Boolean => "Boolean",
            Datatype::Integer => "Integer",
            Datatype::Decimal => "Decimal",
            Datatype::Date => "Date",
            Datatype::DateTime => "DateTime",
            Datatype::String => "String",
        }
    }

    fn from_hint(h: TypeHint) -> Self {
        match h {
            TypeHint::Boolean => Datatype::Boolean,
            TypeHint::Integer => Datatype::Integer,
            TypeHint::Decimal => Datatype::Decimal,
            TypeHint::Date => Datatype::Date,
            TypeHint::DateTime => Datatype::DateTime,
            TypeHint::String => Datatype::String,
        }
    }

    /// Join keys must agree on this class (an integer code never joins a date).
    fn join_class(self) -> u8 {
        match self {
            Datatype::Integer | Datatype::Decimal | Datatype::String => 0,
            Datatype::Date | Datatype::DateTime => 1,
            Datatype::Boolean => 2,
        }
    }
}

/// Strings a lake uses for "no value" next to numbers or dates. Declared as EOB `na_values`.
const SENTINELS: &[&str] = &[
    "-", "--", "?", "..", "...", "(NA)", "n.a.", "N.A.", "NA", "N/A", "n/a", "null", "NULL",
    "None", "nan", "NaN", "#N/A", "(X)", "(D)", "(S)", "*", "x", "X", "NR", "NULL()", "\\N",
];

/// Unambiguous null markers, declared even in text columns (`\N` is MySQL/RelBench's NULL).
const NULL_MARKERS: &[&str] = &["\\N", "NULL", "null", "#N/A", "N/A", "n/a", "NaN", "nan"];

#[derive(Debug, Clone)]
pub struct ColumnProfile {
    pub name: String,
    pub datatype: Datatype,
    pub non_null: usize,
    pub nulls: usize,
    pub distinct: usize,
    /// Unique and never null over the profiled rows.
    pub unique: bool,
    /// Sentinel strings found in an otherwise numeric or temporal column.
    pub na_values: Vec<String>,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// Integer column whose values all look like calendar years.
    pub is_year: bool,
    /// Lower-cased, numerically normalised distinct values (join inference).
    pub keys: HashSet<String>,
}

#[derive(Debug, Clone)]
pub struct TableProfile {
    pub columns: Vec<ColumnProfile>,
    pub rows: usize,
    /// Chosen primary key (column indices), minimal and unique on the data.
    pub primary_key: Vec<usize>,
}

fn re(pat: &str) -> Regex {
    Regex::new(pat).expect("static regex")
}

fn patterns() -> &'static [(Datatype, Regex)] {
    static P: OnceLock<Vec<(Datatype, Regex)>> = OnceLock::new();
    P.get_or_init(|| {
        vec![
            (Datatype::Boolean, re(r"^(?i:true|false)$")),
            (Datatype::Integer, re(r"^[+-]?(0|[1-9]\d{0,17})$")),
            (Datatype::Decimal, re(r"^[+-]?((0|[1-9]\d*)(\.\d*)?|\.\d+)([eE][+-]?\d+)?$")),
            (
                Datatype::Date,
                re(r"^(\d{4}-\d{1,2}-\d{1,2}|\d{4}/\d{1,2}/\d{1,2}|\d{1,2}/\d{1,2}/\d{4}|\d{1,2}-\d{1,2}-\d{4})$"),
            ),
            (
                Datatype::DateTime,
                re(r"^(\d{4}-\d{1,2}-\d{1,2}|\d{4}/\d{1,2}/\d{1,2}|\d{1,2}/\d{1,2}/\d{4})[ T]\d{1,2}:\d{2}(:\d{2}(\.\d+)?)?( ?[AaPp][Mm])?(Z|[+-]\d{2}:?\d{2})?$"),
            ),
        ]
    })
}

fn matches(dt: Datatype, v: &str) -> bool {
    patterns()
        .iter()
        .find(|(d, _)| *d == dt)
        .is_some_and(|(_, r)| r.is_match(v))
}

/// Canonical form of a value for set comparisons across tables: trimmed, lower-cased,
/// and `12.0` == `12`.
pub fn norm_key(v: &str) -> String {
    let n = crate::ir::nfc(v);
    let s = n.trim();
    if let Some(int) = s.strip_suffix(".0") {
        if !int.is_empty() && int.chars().all(|c| c.is_ascii_digit() || c == '-') {
            return int.to_string();
        }
    }
    s.to_lowercase()
}

pub fn profile_column(
    name: &str,
    values: &[Option<String>],
    hint: Option<TypeHint>,
) -> ColumnProfile {
    let mut na_values: BTreeSet<String> = BTreeSet::new();
    let mut real: Vec<&str> = Vec::with_capacity(values.len());
    let mut nulls = 0usize;
    for v in values {
        match v {
            None => nulls += 1,
            Some(s) => real.push(s.as_str()),
        }
    }
    // Infer the type on values that are not sentinels; sentinels become na_values only
    // when the rest of the column is numeric or temporal.
    let typed: Vec<&str> = real
        .iter()
        .copied()
        .filter(|v| !SENTINELS.contains(v))
        .collect();
    let datatype = match hint {
        // Parquet stores `\N`-style text in string columns that are numbers underneath.
        Some(TypeHint::String) => infer_type(&typed),
        Some(h) => Datatype::from_hint(h),
        None => infer_type(&typed),
    };
    let numeric_or_temporal = !matches!(datatype, Datatype::String | Datatype::Boolean);
    for v in &real {
        // In text columns only markers that can never be a real label count as missing.
        let marker = if numeric_or_temporal {
            SENTINELS.contains(v)
        } else {
            NULL_MARKERS.contains(v)
        };
        if marker {
            na_values.insert((*v).to_string());
        }
    }
    let effective: Vec<&str> = if na_values.is_empty() {
        real.clone()
    } else {
        typed.clone()
    };
    let mut keys: HashSet<String> = HashSet::with_capacity(effective.len());
    let mut dup = false;
    for v in &effective {
        if !keys.insert(norm_key(v)) {
            dup = true;
        }
    }
    let null_total = nulls + (real.len() - effective.len());
    let (mut min, mut max) = (None::<f64>, None::<f64>);
    if matches!(datatype, Datatype::Integer | Datatype::Decimal) {
        for v in &effective {
            if let Ok(x) = v.parse::<f64>() {
                min = Some(min.map_or(x, |m| m.min(x)));
                max = Some(max.map_or(x, |m| m.max(x)));
            }
        }
    }
    let lname = name.to_lowercase();
    let is_year = datatype == Datatype::Integer
        && min.is_some_and(|m| m >= 1800.0)
        && max.is_some_and(|m| m <= 2100.0)
        && (lname.contains("year") || lname == "yr" || lname.ends_with("_yr"));
    ColumnProfile {
        name: name.to_string(),
        datatype,
        non_null: effective.len(),
        nulls: null_total,
        distinct: keys.len(),
        unique: !dup && null_total == 0 && !effective.is_empty(),
        na_values: na_values.into_iter().collect(),
        min,
        max,
        is_year,
        keys,
    }
}

/// `HH:MM[:SS[.f]][ AM|PM][offset]` within the clock: hour under 24 (1 to 12 with AM/PM),
/// minutes and seconds under 60.
fn clock_ok(t: &str) -> bool {
    let lower = t.to_ascii_lowercase();
    let twelve = lower.contains("am") || lower.contains("pm");
    let hms: String = t
        .chars()
        .take_while(|c| c.is_ascii_digit() || matches!(c, ':' | '.'))
        .collect();
    let mut parts = hms
        .split(':')
        .map(|p| p.split('.').next().unwrap_or("").parse::<u32>());
    let (Some(Ok(h)), Some(Ok(m))) = (parts.next(), parts.next()) else {
        return false;
    };
    let s_ok = parts.next().is_none_or(|s| s.is_ok_and(|s| s < 60));
    let h_ok = if twelve {
        (1..=12).contains(&h)
    } else {
        h < 24
    };
    h_ok && m < 60 && s_ok
}

/// True when every value of a date or date-time column is a day on the calendar (and a
/// time on the clock), read with the day-month order the column proves; a column that
/// proves no order takes either reading. `2024-02-30` makes the column a string.
fn on_calendar(vals: &[&str]) -> bool {
    let order = temporal::infer_day_month_order(vals.iter().copied());
    let orders: &[DayMonthOrder] = match order {
        DayMonthOrder::Unknown => &[DayMonthOrder::Dmy, DayMonthOrder::Mdy],
        _ => std::slice::from_ref(&order),
    };
    let bad = vals.iter().find(|v| {
        let (date, time) = match v.find([' ', 'T']) {
            Some(at) => (&v[..at], Some(v[at + 1..].trim())),
            None => (&v[..], None),
        };
        let day = orders
            .iter()
            .any(|o| temporal::parse_date(date, *o).is_some_and(|d| d.len() == 10));
        !(day && time.is_none_or(clock_ok))
    });
    if let Some(v) = bad {
        debug!(value = %v, order = order.as_str(), "date-shaped column has a value off the calendar; typed as string");
    }
    bad.is_none()
}

fn infer_type(vals: &[&str]) -> Datatype {
    if vals.is_empty() {
        return Datatype::String;
    }
    for dt in [
        Datatype::Boolean,
        Datatype::Integer,
        Datatype::Decimal,
        Datatype::Date,
        Datatype::DateTime,
    ] {
        if vals.iter().all(|v| matches(dt, v)) {
            let temporal = matches!(dt, Datatype::Date | Datatype::DateTime);
            if temporal && !on_calendar(vals) {
                return Datatype::String;
            }
            return dt;
        }
    }
    // A mix of dates and datetimes (midnight written as a bare date) is a DateTime.
    if vals
        .iter()
        .all(|v| matches(Datatype::Date, v) || matches(Datatype::DateTime, v))
    {
        if !on_calendar(vals) {
            return Datatype::String;
        }
        return Datatype::DateTime;
    }
    // Integers and decimals mixed are decimals.
    if vals.iter().all(|v| matches(Datatype::Decimal, v)) {
        return Datatype::Decimal;
    }
    Datatype::String
}

/// Lower-case alphanumerics only: `Customer ID` -> `customerid`.
pub fn compact(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

/// Singular, compact form of a table name: `Order Lines.csv` -> `orderline`.
pub fn table_stem(rel_path: &str) -> String {
    let file = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    // Drop duplicate-export suffixes such as `Product (2)`.
    let stem = stem.split(" (").next().unwrap_or(stem);
    singular(&compact(stem))
}

fn singular(s: &str) -> String {
    if let Some(b) = s.strip_suffix("ies") {
        return format!("{b}y");
    }
    for suf in ["sses", "xes", "ches", "shes"] {
        if s.ends_with(suf) {
            return s[..s.len() - 2].to_string();
        }
    }
    if s.len() > 3 && s.ends_with('s') && !s.ends_with("ss") {
        return s[..s.len() - 1].to_string();
    }
    s.to_string()
}

const KEY_SUFFIXES: &[&str] = &["id", "key", "code", "no", "nr", "number", "num", "sk", "pk"];

/// How much a column name reads like an identifier of its table.
pub fn key_name_score(col: &str, table: &str) -> i32 {
    let c = compact(col);
    let mut s = 0;
    if c == "id" || c == "key" {
        s += 5;
    } else if KEY_SUFFIXES.iter().any(|k| c.ends_with(k)) {
        s += 4;
    }
    if !table.is_empty() && c.starts_with(table) {
        s += 2;
    }
    s
}

pub fn profile_table(t: &RawTable) -> TableProfile {
    let columns: Vec<ColumnProfile> = t
        .columns
        .iter()
        .enumerate()
        .map(|(i, name)| profile_column(name, &t.values[i], t.type_hints[i]))
        .collect();
    let primary_key = infer_primary_key(t, &columns);
    debug!(file = %t.rel_path, pk = ?primary_key.iter().map(|i| &columns[*i].name).collect::<Vec<_>>(), "primary key inferred");
    TableProfile {
        columns,
        rows: t.rows,
        primary_key,
    }
}

fn keyable(c: &ColumnProfile) -> bool {
    !matches!(c.datatype, Datatype::Decimal | Datatype::Boolean)
}

/// The best minimal unique column set: one column if any is unique (preferring names that
/// read like identifiers and early positions), else the best unique pair, then triple.
fn infer_primary_key(t: &RawTable, cols: &[ColumnProfile]) -> Vec<usize> {
    if t.rows < 2 {
        return Vec::new();
    }
    let table = table_stem(&t.rel_path);
    let single = cols
        .iter()
        .enumerate()
        .filter(|(_, c)| c.unique && keyable(c))
        .max_by_key(|(i, c)| (key_name_score(&c.name, &table), -(*i as i64)));
    if let Some((i, c)) = single {
        // A unique free-text column in a tiny table is not much of a key; still the best
        // evidence there is, and grain scoring accepts any minimal unique key.
        if key_name_score(&c.name, &table) > 0 || t.rows >= 3 {
            return vec![i];
        }
    }
    let cand: Vec<usize> = (0..cols.len())
        .filter(|i| keyable(&cols[*i]) && cols[*i].nulls == 0 && cols[*i].distinct > 1)
        .take(24)
        .collect();
    let score_of = |set: &[usize]| {
        let names: i32 = set
            .iter()
            .map(|i| key_name_score(&cols[*i].name, &table))
            .sum();
        let temporal = set.iter().any(|i| {
            matches!(cols[*i].datatype, Datatype::Date | Datatype::DateTime) || cols[*i].is_year
        });
        (
            names + i32::from(temporal),
            -(set.iter().sum::<usize>() as i64),
        )
    };
    for size in [2usize, 3] {
        let pool: &[usize] = if size == 2 {
            &cand
        } else {
            &cand[..cand.len().min(12)]
        };
        let mut best: Option<((i32, i64), Vec<usize>)> = None;
        for set in combinations(pool, size) {
            // The product of distinct counts must reach the row count for the set to be unique.
            let reach = set
                .iter()
                .fold(1usize, |acc, i| acc.saturating_mul(cols[*i].distinct));
            if reach < t.rows {
                continue;
            }
            let score = score_of(&set);
            if best.as_ref().is_some_and(|(s, _)| *s >= score) {
                continue;
            }
            if set_unique(t, &set) && (size == 2 || !has_unique_subset(t, &set)) {
                best = Some((score, set));
            }
        }
        if let Some((_, k)) = best {
            return k;
        }
    }
    Vec::new()
}

fn combinations(pool: &[usize], k: usize) -> Vec<Vec<usize>> {
    let mut out = Vec::new();
    let mut idx: Vec<usize> = (0..k).collect();
    if pool.len() < k {
        return out;
    }
    loop {
        out.push(idx.iter().map(|i| pool[*i]).collect());
        let mut i = k;
        while i > 0 && idx[i - 1] == pool.len() - k + i - 1 {
            i -= 1;
        }
        if i == 0 {
            return out;
        }
        idx[i - 1] += 1;
        for j in i..k {
            idx[j] = idx[j - 1] + 1;
        }
    }
}

/// Is the tuple of these columns unique over the profiled rows?
pub fn set_unique(t: &RawTable, set: &[usize]) -> bool {
    let mut seen = HashSet::with_capacity(t.rows);
    (0..t.rows).all(|r| {
        let key: Vec<Option<&str>> = set.iter().map(|c| t.values[*c][r].as_deref()).collect();
        seen.insert(key)
    })
}

fn has_unique_subset(t: &RawTable, set: &[usize]) -> bool {
    (0..set.len()).any(|skip| {
        let sub: Vec<usize> = set
            .iter()
            .enumerate()
            .filter(|(i, _)| *i != skip)
            .map(|(_, c)| *c)
            .collect();
        set_unique(t, &sub)
    })
}

/// An inferred equi-join `from.from_cols -> to.to_cols` (many side -> one side).
#[derive(Debug, Clone, PartialEq)]
pub struct Join {
    pub from: usize,
    pub from_cols: Vec<usize>,
    pub to: usize,
    pub to_cols: Vec<usize>,
    /// `many_to_one` or `one_to_one`.
    pub cardinality: &'static str,
    /// Share of distinct `from` values (tuples) found in `to`.
    pub containment: f64,
    pub evidence: String,
}

impl Join {
    pub fn single(&self) -> Option<(usize, usize)> {
        (self.from_cols.len() == 1).then(|| (self.from_cols[0], self.to_cols[0]))
    }
}

const GENERIC: &[&str] = &[
    "id",
    "key",
    "code",
    "name",
    "value",
    "type",
    "description",
    "no",
    "number",
    "date",
    "time",
    "year",
    "month",
    "day",
    "amount",
    "status",
];

/// How strongly the names say `from_col` refers to `to_col` of table `to`
/// (0 = no name evidence).
fn name_signal(from_col: &str, to_col: &str, to_table: &str) -> u8 {
    let (f, t) = (compact(from_col), compact(to_col));
    if f.is_empty() || t.is_empty() {
        return 0;
    }
    let generic = GENERIC.contains(&t.as_str());
    if !generic && f == t {
        return 3;
    }
    if f == format!("{to_table}{t}") {
        return 3;
    }
    if !generic && t.len() >= 4 && f.ends_with(&t) {
        return 2;
    }
    if f == to_table
        || (to_table.len() >= 4
            && f.starts_with(to_table)
            && KEY_SUFFIXES.iter().any(|k| f.ends_with(k)))
    {
        return 2;
    }
    // Generic names (`Date`, `Year`) join only into a table named after them: a calendar.
    if generic && f == t && to_table.contains(t.as_str()) {
        return 1;
    }
    0
}

/// A calendar or period dimension: the only table dates may join into.
fn is_calendar(stem: &str) -> bool {
    [
        "calendar", "date", "time", "day", "month", "period", "year", "week",
    ]
    .iter()
    .any(|k| stem.contains(k))
}

/// `Product (2).csv` is an export copy; the original wins ties.
fn is_copy(rel_path: &str) -> bool {
    let file = rel_path.rsplit('/').next().unwrap_or(rel_path);
    let stem = file.rsplit_once('.').map_or(file, |(s, _)| s);
    stem.ends_with(')') && stem.contains(" (")
}

/// Inclusion dependencies between a column and a unique column of another table, plus
/// composite joins into multi-column keys whose column names all reappear in the referring
/// table. A join needs (a) almost all distinct values found on the one side and (b) either
/// name evidence or a non-trivial set of string codes, since small integer ranges and dates
/// overlap by accident everywhere.
pub fn infer_joins(tables: &[RawTable], profiles: &[TableProfile]) -> Vec<Join> {
    let mut joins = Vec::new();
    let stems: Vec<String> = tables.iter().map(|t| table_stem(&t.rel_path)).collect();
    for (a, pa) in profiles.iter().enumerate() {
        for (ci, c) in pa.columns.iter().enumerate() {
            if c.distinct == 0 || matches!(c.datatype, Datatype::Decimal | Datatype::Boolean) {
                continue;
            }
            let own_pk = pa.primary_key == [ci];
            let mut best: Option<((u8, u8, i64, i64), Join)> = None;
            for (b, pb) in profiles.iter().enumerate() {
                if a == b {
                    continue;
                }
                for (ki, k) in pb.columns.iter().enumerate() {
                    if !k.unique || k.datatype.join_class() != c.datatype.join_class() {
                        continue;
                    }
                    if k.distinct < c.distinct {
                        continue;
                    }
                    if c.datatype.join_class() == 1 && !is_calendar(&stems[b]) {
                        continue;
                    }
                    let signal = name_signal(&c.name, &k.name, &stems[b]);
                    let is_pk = pb.primary_key == [ki];
                    if signal == 0 && !is_pk {
                        continue;
                    }
                    let hit = c.keys.iter().filter(|v| k.keys.contains(*v)).count();
                    let containment = hit as f64 / c.distinct as f64;
                    let accept = if signal > 0 {
                        containment >= 0.9 && hit >= c.distinct.min(2)
                    } else {
                        containment >= 1.0
                            && c.datatype == Datatype::String
                            && c.distinct >= 3
                            && c.keys.iter().map(String::len).sum::<usize>() >= 3 * c.distinct
                    };
                    if !accept {
                        continue;
                    }
                    // Two primary keys with the same values: keep one direction only.
                    if own_pk && is_pk && (c.distinct, a) > (k.distinct, b) {
                        continue;
                    }
                    let named_after = compact(&c.name).starts_with(&stems[b])
                        || stems[b].starts_with(&compact(&c.name));
                    let score = (
                        signal + u8::from(is_pk),
                        u8::from(!is_copy(&tables[b].rel_path)) * 2 + u8::from(named_after),
                        (containment * 1000.0) as i64,
                        -(k.distinct as i64),
                    );
                    if best.as_ref().is_some_and(|(s, _)| *s >= score) {
                        continue;
                    }
                    let cardinality = if c.unique {
                        "one_to_one"
                    } else {
                        "many_to_one"
                    };
                    best = Some((
                        score,
                        Join {
                            from: a,
                            from_cols: vec![ci],
                            to: b,
                            to_cols: vec![ki],
                            cardinality,
                            containment,
                            evidence: format!(
                                "{hit}/{} distinct values found in the unique column; name evidence {signal}",
                                c.distinct
                            ),
                        },
                    ));
                }
            }
            if let Some((_, j)) = best {
                joins.push(j);
            }
        }
    }
    joins.extend(composite_joins(tables, profiles));
    joins
}

fn composite_joins(tables: &[RawTable], profiles: &[TableProfile]) -> Vec<Join> {
    let mut out = Vec::new();
    for (b, pb) in profiles.iter().enumerate() {
        if pb.primary_key.len() < 2 {
            continue;
        }
        let key_names: Vec<String> = pb
            .primary_key
            .iter()
            .map(|k| compact(&pb.columns[*k].name))
            .collect();
        for (a, pa) in profiles.iter().enumerate() {
            if a == b
                || pa.primary_key == pb.primary_key
                    && pa.columns.len() == pb.columns.len()
                    && is_copy(&tables[a].rel_path)
            {
                continue;
            }
            let from_cols: Option<Vec<usize>> = key_names
                .iter()
                .map(|kn| pa.columns.iter().position(|c| compact(&c.name) == *kn))
                .collect();
            let Some(from_cols) = from_cols else { continue };
            let tuple = |t: &RawTable, cols: &[usize], r: usize| -> Option<Vec<String>> {
                cols.iter()
                    .map(|c| t.values[*c][r].as_deref().map(norm_key))
                    .collect()
            };
            let target: HashSet<Vec<String>> = (0..tables[b].rows)
                .filter_map(|r| tuple(&tables[b], &pb.primary_key, r))
                .collect();
            let source: HashSet<Vec<String>> = (0..tables[a].rows)
                .filter_map(|r| tuple(&tables[a], &from_cols, r))
                .collect();
            if source.is_empty() || source.len() > target.len() {
                continue;
            }
            let hit = source.iter().filter(|x| target.contains(*x)).count();
            let containment = hit as f64 / source.len() as f64;
            if containment < 0.9 {
                continue;
            }
            // Two tables keyed the same way: keep one direction only.
            let a_keyed_same = pa.primary_key.len() == from_cols.len()
                && pa.primary_key.iter().all(|c| from_cols.contains(c));
            if a_keyed_same && (source.len(), a) > (target.len(), b) {
                continue;
            }
            let unique_from = set_unique(&tables[a], &from_cols);
            out.push(Join {
                from: a,
                from_cols,
                to: b,
                to_cols: pb.primary_key.clone(),
                cardinality: if unique_from {
                    "one_to_one"
                } else {
                    "many_to_one"
                },
                containment,
                evidence: format!(
                    "{hit}/{} distinct key tuples found in the composite key",
                    source.len()
                ),
            });
        }
    }
    out
}

/// Counts of how often each sentinel was found, for logging.
pub fn sentinel_summary(profiles: &[TableProfile]) -> HashMap<String, usize> {
    let mut m = HashMap::new();
    for p in profiles {
        for c in &p.columns {
            for v in &c.na_values {
                *m.entry(v.clone()).or_insert(0) += 1;
            }
        }
    }
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_types_dates_only_when_on_the_calendar() {
        assert_eq!(infer_type(&["2024-02-29", "2024-03-05"]), Datatype::Date);
        assert_eq!(infer_type(&["2024-02-30", "2024-03-05"]), Datatype::String);
        assert_eq!(infer_type(&["2023-13-01"]), Datatype::String);
        assert_eq!(infer_type(&["13/02/2024", "04/02/2024"]), Datatype::Date);
        // Day-first and month-first proofs in one column leave 13/13 nowhere to go.
        assert_eq!(infer_type(&["13/13/2024", "01/02/2024"]), Datatype::String);
        assert_eq!(
            infer_type(&["2024-03-05 14:30", "2024-03-05 2:30 PM"]),
            Datatype::DateTime
        );
        assert_eq!(infer_type(&["2024-03-05 24:30"]), Datatype::String);
        assert_eq!(
            infer_type(&["2024-03-05", "2024-03-05T09:00:00Z"]),
            Datatype::DateTime
        );
    }
}
