//! Record tables: a table whose headers are the properties of one entity type becomes one
//! entity of that type per row, with no model call.
//!
//! * The **row type** is the entity type whose properties and keys match the most headers
//!   (at least two). A header matches after case, spacing and punctuation are folded and a
//!   unit in brackets is dropped (`Price (USD)` -> `price`).
//! * Values are coerced to the declared type and enums snapped to the schema's spelling.
//! * A header that names another entity type (`company`), or the object of a relation from
//!   the row type (`supplier` for `WITH_SUPPLIER`), becomes an entity of that type and a
//!   relation from the row entity.
//! * Total rows (`Total`, `Subtotal`, `Average`, `합계`, ...) and footnote rows (`※ ...`,
//!   `Note: ...`) are not entities ([`crate::schema::table_rows`]); a warning says which
//!   rows were left out.
//! * A pivot table (row labels down, periods across) is unpivoted when one entity type has
//!   a property for the row label, one for the column header and a number for the cell;
//!   otherwise it is left out with a warning.
//!
//! Every value is a verbatim cell, so every fact is grounded at its cell's char range.

use serde_json::{Map, Value};
use std::collections::HashMap;
use tracing::{debug, info, warn};

use super::{
    decimal_comma_column, fold, normalize_properties, parse_number, read_number, temporal_kind,
    SchemaIndex,
};
use crate::ir::temporal::{self, DayMonthOrder};
use crate::ir::{Entity, Modality, Provenance, Relation};
use crate::pipeline::grounded_v2::structured::{Cell, Table};
use crate::pipeline::grounded_v3::structured_ext;
use crate::schema::table_rows::{is_total_label, LeftOut, LeftOutRows, RowScan};
use crate::schema::{EntityTypeDef, OntologySchema, SchemaMode};

/// What the record tables of one text yield.
#[derive(Debug, Default)]
pub struct TableFacts {
    pub entities: Vec<Entity>,
    pub relations: Vec<Relation>,
    pub warnings: Vec<String>,
    /// Char ranges of the text that are not a mapped table (prose, unmapped tables), for
    /// the model.
    pub prose: Vec<(usize, usize)>,
    pub tables_mapped: usize,
}

#[derive(Debug, Clone, PartialEq)]
enum Col {
    /// The row entity's name.
    Name,
    /// A declared property of the row entity.
    Prop(String),
    /// An entity of another type, linked to the row entity by `rel` (row entity is the
    /// source when the flag is true).
    Entity {
        ty: String,
        rel: Option<(String, bool)>,
    },
    /// A declared property of the referenced entity in column `owner_col` (wide row).
    EntityProp { owner_col: usize, prop: String },
    /// Nothing in the schema; kept as an undeclared property outside strict mode.
    Extra(String),
}

/// Header without a bracketed unit: `Price (USD)` -> `Price`, `Weight [kg]` -> `Weight`.
fn strip_unit(h: &str) -> &str {
    let t = h.trim();
    match t.find(['(', '[']) {
        Some(i) if i > 0 && t.ends_with([')', ']']) => t[..i].trim(),
        _ => t,
    }
}

fn type_names(et: &EntityTypeDef) -> Vec<String> {
    std::iter::once(fold(&et.name))
        .chain(et.synonyms.iter().map(|s| fold(s)))
        .collect()
}

/// The declared property (or key) of `et` that header `h` names.
fn prop_of(et: &EntityTypeDef, h: &str) -> Option<String> {
    let f = fold(strip_unit(h));
    let full = fold(h);
    if f.is_empty() && full.is_empty() {
        return None;
    }
    let tf = fold(&et.name);
    et.properties
        .keys()
        .chain(et.keys.iter())
        .find(|p| {
            let pf = fold(p);
            pf == f || pf == full || format!("{tf}{pf}") == f || format!("{tf}{pf}") == full
        })
        .cloned()
}

/// True when a relation name (folded, e.g. `ownedby`, `withsupplier`, `signedby`)
/// matches a column header base (e.g. `owner`, `supplier`, `signer`).
fn rel_matches_header(rel_folded: &str, base: &str) -> bool {
    if rel_folded.contains(base) {
        return true;
    }
    if let Some(stem) = base
        .strip_suffix("er")
        .or_else(|| base.strip_suffix("or"))
        .filter(|s| s.chars().count() >= 3)
    {
        return rel_folded.starts_with(stem) || rel_folded.contains(&format!("{stem}ed"));
    }
    false
}

/// Strips a trailing `name` or `id` suffix from a folded column header (`suppliername` -> `supplier`).
fn strip_name_id_suffix(f: &str) -> &str {
    f.strip_suffix("name")
        .or_else(|| f.strip_suffix("id"))
        .filter(|s| s.chars().count() >= 3)
        .unwrap_or(f)
}

/// The entity type a header names (`company`, `company_name`, `supplier`), other than
/// `row_ty`, and how it links to the row type.
fn entity_col(schema: &OntologySchema, row_ty: &str, h: &str) -> Option<Col> {
    let f = fold(strip_unit(h));
    let named = schema.entity_types.iter().find(|et| {
        et.name != row_ty
            && type_names(et).iter().any(|n| {
                *n == f
                    || format!("{n}name") == f
                    || format!("{n}id") == f
                    || format!("{n}title") == f
            })
    });
    let link = |ty: &str| -> Option<(String, bool)> {
        let base = strip_name_id_suffix(&f);
        let cands: Vec<(String, bool)> = schema
            .relation_types
            .iter()
            .filter_map(|r| {
                if (r.source == row_ty || r.source == "*") && r.target == ty {
                    Some((r.name.clone(), true))
                } else if r.source == ty && (r.target == row_ty || r.target == "*") {
                    Some((r.name.clone(), false))
                } else {
                    None
                }
            })
            .collect();
        match cands.len() {
            0 => None,
            1 => cands.into_iter().next(),
            _ => cands.into_iter().find(|(r, _)| {
                let rf = fold(r);
                rel_matches_header(&rf, &f) || rel_matches_header(&rf, base)
            }),
        }
    };
    if let Some(et) = named {
        return Some(Col::Entity {
            ty: et.name.clone(),
            rel: link(&et.name),
        });
    }
    // A relation from or to the row type named after the column:
    // `supplier` / `supplier_name` -> WITH_SUPPLIER, `owner` -> OWNED_BY, `signer` -> SIGNED_BY.
    let base = strip_name_id_suffix(&f);
    if base.chars().count() >= 4 {
        let hits: Vec<(String, String, bool)> = schema
            .relation_types
            .iter()
            .filter_map(|r| {
                if !rel_matches_header(&fold(&r.name), base) {
                    return None;
                }
                if r.source == row_ty && r.target != "*" {
                    Some((r.target.clone(), r.name.clone(), true))
                } else if r.target == row_ty && r.source != "*" {
                    Some((r.source.clone(), r.name.clone(), false))
                } else {
                    None
                }
            })
            .collect();
        if hits.len() == 1 {
            let (ty, rel, row_is_source) = hits.into_iter().next().unwrap();
            return Some(Col::Entity {
                ty,
                rel: Some((rel, row_is_source)),
            });
        }
    }
    None
}

/// Resolves an unmapped column in a wide row to a declared property of one of the row's
/// referenced entity columns (either prefixed like `Supplier Country` -> `Company.country`,
/// or uniquely owned by one referenced entity type like `language` -> `Project.language`).
fn ref_entity_prop(
    schema: &OntologySchema,
    headers: &[String],
    cols: &[Col],
    col_idx: usize,
) -> Option<Col> {
    let h = &headers[col_idx];
    let hf = fold(strip_unit(h));
    if hf.is_empty() {
        return None;
    }
    // 1. Prefixed with a referenced entity column's header or type name/synonym.
    let mut prefixed: Vec<(usize, String)> = Vec::new();
    for (i, col) in cols.iter().enumerate() {
        let Col::Entity { ty, .. } = col else {
            continue;
        };
        let Some(et) = schema.entity_types.iter().find(|e| e.name == *ty) else {
            continue;
        };
        let col_f = fold(strip_unit(&headers[i]));
        let col_base = strip_name_id_suffix(&col_f);
        let mut prefixes: Vec<String> = vec![col_f.clone()];
        if col_base != col_f {
            prefixes.push(col_base.to_string());
        }
        for tn in type_names(et) {
            if !prefixes.contains(&tn) {
                prefixes.push(tn);
            }
        }
        // Prefer longer prefixes first to avoid accidental partial matches.
        prefixes.sort_by_key(|p| std::cmp::Reverse(p.len()));
        for prefix in &prefixes {
            if prefix.is_empty() || hf.len() <= prefix.len() {
                continue;
            }
            if let Some(rest) = hf.strip_prefix(prefix.as_str()) {
                if let Some(prop) = et
                    .properties
                    .keys()
                    .chain(et.keys.iter())
                    .find(|p| fold(p) == rest && p.as_str() != "name")
                {
                    prefixed.push((i, prop.clone()));
                    break;
                }
            }
        }
    }
    if prefixed.len() == 1 {
        let (owner_col, prop) = prefixed.into_iter().next().unwrap();
        return Some(Col::EntityProp { owner_col, prop });
    }
    // 2. Unprefixed property declared on exactly one referenced entity column's type.
    let mut unprefixed: Vec<(usize, String)> = Vec::new();
    for (i, col) in cols.iter().enumerate() {
        let Col::Entity { ty, .. } = col else {
            continue;
        };
        let Some(et) = schema.entity_types.iter().find(|e| e.name == *ty) else {
            continue;
        };
        if let Some(prop) = prop_of(et, h) {
            if prop != "name" {
                unprefixed.push((i, prop));
            }
        }
    }
    if unprefixed.len() == 1 {
        let (owner_col, prop) = unprefixed.into_iter().next().unwrap();
        return Some(Col::EntityProp { owner_col, prop });
    }
    None
}

/// The row type of a table and each column's role, when at least two headers are its
/// properties or keys.
fn map_columns(schema: &OntologySchema, headers: &[String]) -> Option<(String, Vec<Col>)> {
    let mut best: Option<(&EntityTypeDef, usize)> = None;
    for et in &schema.entity_types {
        let n = headers.iter().filter(|h| prop_of(et, h).is_some()).count();
        if n >= 2 && best.is_none_or(|(_, b)| n > b) {
            best = Some((et, n));
        }
    }
    let (et, _) = best?;
    let names = type_names(et);
    let mut cols: Vec<Col> = headers
        .iter()
        .map(|h| {
            let f = fold(strip_unit(h));
            if names.contains(&f) {
                return Col::Name;
            }
            if let Some(p) = prop_of(et, h) {
                return if p == "name" { Col::Name } else { Col::Prop(p) };
            }
            entity_col(schema, &et.name, h).unwrap_or_else(|| Col::Extra(snake(h)))
        })
        .collect();
    // Second pass: attach wide-row secondary columns to their referenced entity columns.
    for j in 0..cols.len() {
        if matches!(cols[j], Col::Extra(_)) {
            if let Some(ep) = ref_entity_prop(schema, headers, &cols, j) {
                cols[j] = ep;
            }
        }
    }
    Some((et.name.clone(), cols))
}

fn snake(h: &str) -> String {
    let mut out = String::new();
    for c in strip_unit(h).chars() {
        if c.is_alphanumeric() {
            out.extend(c.to_lowercase());
        } else if !out.ends_with('_') && !out.is_empty() {
            out.push('_');
        }
    }
    out.trim_end_matches('_').to_string()
}

/// The 1-based line of char `at` of the text.
fn line_of(chars: &[char], at: usize) -> usize {
    chars[..at.min(chars.len())]
        .iter()
        .filter(|c| **c == '\n')
        .count()
        + 1
}

fn cell_prov(c: &Cell) -> Provenance {
    let mut p = Provenance::empty(Modality::Text);
    p.char_start = Some(c.char_start);
    p.char_end = Some(c.char_end);
    p.evidence = Some(c.value.clone());
    p.verified = Some(true);
    p
}

/// Provenance over a row's span: the verbatim row text as evidence.
fn row_prov(text_chars: &[char], cells: &[&Cell]) -> Provenance {
    let s = cells.iter().map(|c| c.char_start).min().unwrap_or(0);
    let e = cells.iter().map(|c| c.char_end).max().unwrap_or(s);
    let mut p = Provenance::empty(Modality::Text);
    p.char_start = Some(s);
    p.char_end = Some(e);
    p.evidence = Some(
        text_chars[s.min(text_chars.len())..e.min(text_chars.len())]
            .iter()
            .collect(),
    );
    p.verified = Some(true);
    p
}

fn is_number(et: Option<&EntityTypeDef>, prop: &str) -> bool {
    et.and_then(|d| d.properties.get(prop)).is_some_and(|p| {
        matches!(
            p.prop_type.to_lowercase().as_str(),
            "number" | "float" | "integer" | "int"
        )
    })
}

/// How a column's cells are read before the declared type is applied.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
enum CellRead {
    #[default]
    Text,
    /// Numbers written with a decimal comma.
    DecimalComma,
    /// Dates (or date-times) whose day-month order the column proves.
    Temporal {
        datetime: bool,
        order: DayMonthOrder,
    },
}

/// The cell's text, its number when the column writes a decimal comma, or its ISO date
/// when the column proves a day-month order. A cell that does not read that way stays
/// text and the declared type decides (a date the calendar lacks is left out).
fn cell_value(c: &Cell, read: CellRead) -> Value {
    match read {
        CellRead::DecimalComma => match read_number(&c.value, true) {
            Some((n, _)) => serde_json::json!(n),
            None => Value::String(c.value.clone()),
        },
        CellRead::Temporal { datetime, order } if order != DayMonthOrder::Unknown => {
            let raw = Value::String(c.value.clone());
            temporal::read_value(&raw, datetime, order)
                .map(Value::String)
                .unwrap_or(raw)
        }
        _ => Value::String(c.value.clone()),
    }
}

/// `date` or `datetime` when `prop` of `et` is declared as one.
fn temporal_of(et: Option<&EntityTypeDef>, prop: &str) -> Option<&'static str> {
    et.and_then(|d| d.properties.get(prop))
        .and_then(|p| temporal_kind(&p.prop_type))
}

struct Builder<'a> {
    idx: &'a SchemaIndex<'a>,
    mode: SchemaMode,
    out: TableFacts,
    next: usize,
}

impl Builder<'_> {
    fn entity(&mut self, ty: &str, raw: Map<String, Value>, prov: Provenance) -> String {
        let def = self.idx.entity_type(ty);
        let props = normalize_properties(self.idx, ty, def.map(|d| &d.properties), raw, self.mode);
        let id = format!("t{}", self.next);
        self.next += 1;
        self.out.entities.push(Entity {
            lineage: Default::default(),
            status: None,
            retracted_reason: None,
            id: id.clone(),
            entity_type: ty.to_string(),
            properties: props,
            aliases: Vec::new(),
            provenance: vec![prov],
            confidence: Some(1.0),
        });
        id
    }

    /// An entity named by one cell: `name` and, when the type is keyed by one property,
    /// that key too.
    fn named(&mut self, ty: &str, c: &Cell) -> String {
        let mut raw = Map::new();
        raw.insert("name".into(), Value::String(c.value.clone()));
        if let Some(def) = self.idx.entity_type(ty) {
            if let [k] = def.keys.as_slice() {
                raw.insert(k.clone(), Value::String(c.value.clone()));
            }
        }
        self.entity(ty, raw, cell_prov(c))
    }

    fn relation(&mut self, rel: &str, src: String, dst: String, prov: Provenance) {
        let id = format!("tr{}", self.out.relations.len());
        self.out.relations.push(Relation {
            lineage: Default::default(),
            status: None,
            retracted_reason: None,
            id,
            relation_type: rel.to_string(),
            source_id: src,
            target_id: dst,
            properties: Default::default(),
            provenance: vec![prov],
            confidence: Some(1.0),
        });
    }

    fn record_table(&mut self, t: &Table, row_ty: &str, cols: &[Col], chars: &[char]) {
        let def = self.idx.entity_type(row_ty);
        let keys: Vec<String> = def.map(|d| d.keys.clone()).unwrap_or_default();
        let (mut rows, mut totals) = (0usize, 0usize);
        // Columns of numbers written with a decimal comma, and date columns whose values
        // prove a day-month order (`13/02/2024` makes the column's `04/02/2024` 4 February).
        let reads: Vec<CellRead> = cols
            .iter()
            .enumerate()
            .map(|(i, col)| {
                let (owner, prop) = match col {
                    Col::Prop(p) => (def, p),
                    Col::EntityProp { owner_col, prop } => match &cols[*owner_col] {
                        Col::Entity { ty, .. } => (self.idx.entity_type(ty), prop),
                        _ => return CellRead::Text,
                    },
                    _ => return CellRead::Text,
                };
                let values = || {
                    t.rows
                        .iter()
                        .filter_map(move |r| r.get(i)?.as_ref())
                        .map(|c| c.value.as_str())
                };
                if let Some(kind) = temporal_of(owner, prop) {
                    let order = temporal::infer_day_month_order(values());
                    info!(column = %t.headers.get(i).map(String::as_str).unwrap_or(""), property = %prop, kind, order = order.as_str(), "date column read with its day-month order");
                    return CellRead::Temporal {
                        datetime: kind == "datetime",
                        order,
                    };
                }
                if is_number(owner, prop) && decimal_comma_column(values()) {
                    CellRead::DecimalComma
                } else {
                    CellRead::Text
                }
            })
            .collect();
        let left_out = RowScan::over(&t.rows);
        let mut left = LeftOutRows::default();
        for (k, row) in t.rows.iter().enumerate() {
            let cell = |i: usize| row.get(i).and_then(Option::as_ref);
            if let Some(why) = left_out.get(&k) {
                let cells: Vec<&Cell> = row.iter().flatten().collect();
                let place = cells
                    .first()
                    .map(|c| format!("line {}", line_of(chars, c.char_start)))
                    .unwrap_or_default();
                match why {
                    LeftOut::Total => {
                        totals += 1;
                        left.totals.push(place);
                    }
                    LeftOut::Footnote(_) => {
                        let text = row_prov(chars, &cells).evidence.unwrap_or_default();
                        left.footnotes.push((place, text));
                    }
                }
                continue;
            }
            let name_cell = cols.iter().position(|c| *c == Col::Name).and_then(cell);
            let key_cells: Vec<&Cell> = cols
                .iter()
                .enumerate()
                .filter(|(_, c)| matches!(c, Col::Prop(p) if keys.contains(p)))
                .filter_map(|(i, _)| cell(i))
                .collect();
            let mut raw = Map::new();
            let mut used: Vec<&Cell> = Vec::new();
            for (i, col) in cols.iter().enumerate() {
                let Some(c) = cell(i) else { continue };
                match col {
                    Col::Name => {
                        raw.insert("name".into(), Value::String(c.value.clone()));
                    }
                    Col::Prop(p) => {
                        raw.insert(p.clone(), cell_value(c, reads[i]));
                    }
                    Col::Extra(k) if !k.is_empty() => {
                        raw.insert(k.clone(), Value::String(c.value.clone()));
                    }
                    _ => continue,
                }
                used.push(c);
            }
            if used.is_empty() {
                continue;
            }
            // A row without a name column is named by its key (`C-2001`).
            if !raw.contains_key("name") {
                if let Some(k) = key_cells.first().or(used.first()) {
                    raw.insert("name".into(), Value::String(k.value.clone()));
                }
            }
            let anchor = name_cell.or(key_cells.first().copied()).unwrap_or(used[0]);
            let mut prov = cell_prov(anchor);
            prov.evidence = row_prov(chars, &used).evidence;
            let row_id = self.entity(row_ty, raw, prov);
            rows += 1;
            let mut ref_entities: Vec<(usize, &str, String, &Cell)> = Vec::new();
            for (i, col) in cols.iter().enumerate() {
                let (Col::Entity { ty, rel }, Some(c)) = (col, cell(i)) else {
                    continue;
                };
                // Collect wide-row properties owned by this referenced entity column.
                let mut extra_props: Vec<(&str, &Cell, CellRead)> = Vec::new();
                for (j, other_col) in cols.iter().enumerate() {
                    if let Col::EntityProp { owner_col, prop } = other_col {
                        if *owner_col == i {
                            if let Some(pc) = cell(j) {
                                extra_props.push((prop.as_str(), pc, reads[j]));
                            }
                        }
                    }
                }
                let other = if extra_props.is_empty() {
                    self.named(ty, c)
                } else {
                    let mut ref_raw = Map::new();
                    ref_raw.insert("name".into(), Value::String(c.value.clone()));
                    if let Some(def) = self.idx.entity_type(ty) {
                        if let [k] = def.keys.as_slice() {
                            ref_raw.insert(k.clone(), Value::String(c.value.clone()));
                        }
                    }
                    let mut ref_cells: Vec<&Cell> = vec![c];
                    for (prop, pc, comma) in extra_props {
                        ref_raw.insert(prop.to_string(), cell_value(pc, comma));
                        ref_cells.push(pc);
                    }
                    let mut ref_prov = cell_prov(c);
                    ref_prov.evidence = row_prov(chars, &ref_cells).evidence;
                    self.entity(ty, ref_raw, ref_prov)
                };
                if let Some((rel, row_is_source)) = rel {
                    let prov = row_prov(chars, &[anchor, c]);
                    let (s, d) = if *row_is_source {
                        (row_id.clone(), other.clone())
                    } else {
                        (other.clone(), row_id.clone())
                    };
                    self.relation(rel, s, d, prov);
                }
                ref_entities.push((i, ty.as_str(), other, c));
            }
            // Emit unambiguous relations between distinct referenced entity types in a wide row.
            for a_idx in 0..ref_entities.len() {
                for b_idx in (a_idx + 1)..ref_entities.len() {
                    let (_, ty_a, ref id_a, cell_a) = ref_entities[a_idx];
                    let (_, ty_b, ref id_b, cell_b) = ref_entities[b_idx];
                    if ty_a == ty_b {
                        continue;
                    }
                    let cands: Vec<(&str, bool)> = self
                        .idx
                        .schema
                        .relation_types
                        .iter()
                        .filter_map(|r| {
                            if r.source == ty_a && r.target == ty_b {
                                Some((r.name.as_str(), true))
                            } else if r.source == ty_b && r.target == ty_a {
                                Some((r.name.as_str(), false))
                            } else {
                                None
                            }
                        })
                        .collect();
                    if cands.len() == 1 {
                        let (rel_name, a_is_source) = cands[0];
                        let prov = row_prov(chars, &[cell_a, cell_b]);
                        let (s, d) = if a_is_source {
                            (id_a.clone(), id_b.clone())
                        } else {
                            (id_b.clone(), id_a.clone())
                        };
                        self.relation(rel_name, s, d, prov);
                    }
                }
            }
        }
        if let Some(w) = left.warning(row_ty) {
            self.out.warnings.push(w);
        }
        info!(
            row_type = row_ty,
            rows,
            total_rows_skipped = totals,
            footnote_rows_skipped = left.footnotes.len(),
            columns = ?cols,
            "record table extracted deterministically"
        );
    }

    /// Unpivots `label, period1, period2, ...` into one entity per cell. False when no
    /// entity type fits.
    fn pivot_table(&mut self, schema: &OntologySchema, t: &Table, chars: &[char]) -> bool {
        let label_h = fold(strip_unit(&t.headers[0]));
        for et in &schema.entity_types {
            let label_p = et.properties.keys().find(|p| fold(p) == label_h);
            let value_p = et.properties.iter().find(|(p, d)| {
                Some(*p) != label_p
                    && matches!(
                        d.prop_type.to_lowercase().as_str(),
                        "number" | "float" | "integer" | "int"
                    )
            });
            let col_p = et.properties.iter().find(|(p, d)| {
                Some(*p) != label_p
                    && Some(*p) != value_p.map(|v| v.0)
                    && p.as_str() != "name"
                    && matches!(
                        d.prop_type.to_lowercase().as_str(),
                        "string" | "text" | "date"
                    )
            });
            let (Some(label_p), Some((value_p, _)), Some((col_p, _))) = (label_p, value_p, col_p)
            else {
                continue;
            };
            let label_ty = schema
                .entity_types
                .iter()
                .find(|o| o.name != et.name && type_names(o).contains(&label_h))
                .map(|o| o.name.clone());
            let rel = label_ty.as_ref().and_then(|lt| {
                schema.relation_types.iter().find_map(|r| {
                    if r.source == et.name && &r.target == lt {
                        Some((r.name.clone(), true))
                    } else if &r.source == lt && r.target == et.name {
                        Some((r.name.clone(), false))
                    } else {
                        None
                    }
                })
            });
            let (mut cells, mut totals) = (0usize, 0usize);
            let mut labels: HashMap<String, String> = HashMap::new();
            let comma_read = if decimal_comma_column(
                t.rows
                    .iter()
                    .flat_map(|r| r.iter().skip(1).flatten())
                    .map(|c| c.value.as_str()),
            ) {
                CellRead::DecimalComma
            } else {
                CellRead::Text
            };
            for row in &t.rows {
                let Some(Some(lc)) = row.first() else {
                    continue;
                };
                if is_total_label(&lc.value) {
                    totals += 1;
                    continue;
                }
                for (j, h) in t.headers.iter().enumerate().skip(1) {
                    let Some(Some(vc)) = row.get(j) else { continue };
                    if is_total_label(h) {
                        continue;
                    }
                    let mut raw = Map::new();
                    raw.insert(label_p.clone(), Value::String(lc.value.clone()));
                    raw.insert(col_p.clone(), Value::String(h.clone()));
                    raw.insert(value_p.clone(), cell_value(vc, comma_read));
                    raw.insert(
                        "name".into(),
                        Value::String(format!("{} {}", lc.value, h.trim())),
                    );
                    let mut prov = cell_prov(vc);
                    prov.evidence = row_prov(chars, &[lc, vc]).evidence;
                    let fig = self.entity(&et.name, raw, prov);
                    cells += 1;
                    if let Some(lt) = &label_ty {
                        let lid = match labels.get(&lc.value) {
                            Some(id) => id.clone(),
                            None => {
                                let id = self.named(lt, lc);
                                labels.insert(lc.value.clone(), id.clone());
                                id
                            }
                        };
                        if let Some((r, fig_is_source)) = &rel {
                            let p = row_prov(chars, &[lc, vc]);
                            let (s, d) = if *fig_is_source {
                                (fig.clone(), lid)
                            } else {
                                (lid, fig.clone())
                            };
                            self.relation(r, s, d, p);
                        }
                    }
                }
            }
            info!(entity_type = %et.name, cells, total_rows_skipped = totals, "pivot table unpivoted");
            return true;
        }
        false
    }
}

/// A table with row labels down the first column and periods or other values across:
/// most headers after the first carry a digit and most cells are numbers.
fn is_pivot(t: &Table) -> bool {
    if t.headers.len() < 3 {
        return false;
    }
    let across = &t.headers[1..];
    let digit_heads = across
        .iter()
        .filter(|h| h.chars().any(|c| c.is_ascii_digit()))
        .count();
    let (mut num, mut all) = (0usize, 0usize);
    for row in &t.rows {
        for c in row.iter().skip(1).flatten() {
            all += 1;
            let words = c.value.chars().any(char::is_alphabetic);
            if !words && parse_number(&c.value).is_some() {
                num += 1;
            }
        }
    }
    digit_heads * 2 > across.len() && all > 0 && num * 10 >= all * 8
}

fn same_headers(a: &[String], b: &[String]) -> bool {
    a.len() == b.len()
        && a.iter()
            .zip(b)
            .all(|(x, y)| fold(strip_unit(x)) == fold(strip_unit(y)))
}

fn looks_like_data_row(cells: &[String]) -> bool {
    cells.iter().any(|c| {
        let t = c.trim();
        !t.is_empty()
            && (t.chars().any(|ch| ch.is_ascii_digit()) || t.starts_with('$') || t.ends_with('%'))
    })
}

/// Splits a PDF-layout pipe-delimited line (`A | B | C`) into cells with exact char offsets.
fn split_pipe_row(line: &str, line_start: usize) -> Option<Vec<Option<Cell>>> {
    if !line.contains(" | ") {
        return None;
    }
    let mut cells: Vec<Option<Cell>> = Vec::new();
    let mut byte_pos = 0usize;
    let mut char_pos = line_start;
    for part in line.split(" | ") {
        let lead = part.chars().take_while(|c| c.is_whitespace()).count();
        let trimmed = part.trim();
        if trimmed.is_empty() {
            cells.push(None);
        } else {
            let cs = char_pos + lead;
            let ce = cs + trimmed.chars().count();
            cells.push(Some(Cell {
                value: trimmed.to_string(),
                char_start: cs,
                char_end: ce,
            }));
        }
        let part_chars = part.chars().count();
        char_pos += part_chars + 3; // " | " is 3 chars
        byte_pos += part.len() + 3;
        let _ = byte_pos;
    }
    (cells.len() >= 2 && cells.iter().any(Option::is_some)).then_some(cells)
}

type TableSpans = Vec<(usize, usize)>;
type ParsedTables = (Vec<(Table, TableSpans)>, TableSpans);

/// Parses pipe-delimited tables emitted by `oa-convert`'s PDF layout (`cell | cell`),
/// stitching consecutive multi-page blocks (both repeated-header and headerless
/// continuations) into one logical table while preserving each cell's original char offsets
/// (and thus its original PDF page provenance via `LocatorMap`).
fn parse_pipe_tables(text: &str, schema: &OntologySchema) -> Option<ParsedTables> {
    let mut lines: Vec<(usize, &str, usize)> = Vec::new();
    let mut offset = 0usize;
    for raw in text.split('\n') {
        let line = raw.strip_suffix('\r').unwrap_or(raw);
        let len = raw.chars().count();
        lines.push((offset, line, offset + line.chars().count()));
        offset += len + 1;
    }

    let mut tables: Vec<(Table, Vec<(usize, usize)>)> = Vec::new();
    let mut prose: Vec<(usize, usize)> = Vec::new();
    let mut prose_start: Option<usize> = None;
    let mut prose_end: usize = 0;

    let flush_prose = |ps: &mut Option<usize>, pe: usize, prose: &mut Vec<(usize, usize)>| {
        if let Some(s) = ps.take() {
            if pe > s {
                prose.push((s, pe));
            }
        }
    };

    let mut i = 0usize;
    while i < lines.len() {
        let (off, line, end) = lines[i];
        if let Some(first_row) = split_pipe_row(line, off) {
            let width = first_row.len();
            let block_start = off;
            let mut block_end = end;
            let mut block_rows: Vec<Vec<Option<Cell>>> = vec![first_row];
            let mut j = i + 1;
            while j < lines.len() {
                let (roff, rline, rend) = lines[j];
                let Some(rcells) = split_pipe_row(rline, roff) else {
                    break;
                };
                if rcells.len() != width {
                    break;
                }
                block_end = rend;
                block_rows.push(rcells);
                j += 1;
            }
            let first_texts: Vec<String> = block_rows[0]
                .iter()
                .map(|c| c.as_ref().map(|x| x.value.clone()).unwrap_or_default())
                .collect();

            // Check if this pipe block continues the previous logical table across a page break.
            let stitched = if let Some((prev, prev_spans)) = tables.last_mut() {
                if prev.headers.len() == width {
                    if same_headers(&prev.headers, &first_texts) {
                        prev.rows.extend(block_rows.drain(1..));
                        prev_spans.push((block_start, block_end));
                        true
                    } else if map_columns(schema, &first_texts).is_none()
                        && looks_like_data_row(&first_texts)
                    {
                        prev.rows.append(&mut block_rows);
                        prev_spans.push((block_start, block_end));
                        true
                    } else {
                        false
                    }
                } else {
                    false
                }
            } else {
                false
            };

            if stitched {
                flush_prose(&mut prose_start, prose_end, &mut prose);
                i = j;
                continue;
            }

            if block_rows.len() >= 2 {
                flush_prose(&mut prose_start, prose_end, &mut prose);
                let data_rows = block_rows.split_off(1);
                tables.push((
                    Table {
                        headers: first_texts,
                        rows: data_rows,
                    },
                    vec![(block_start, block_end)],
                ));
                i = j;
                continue;
            }
            // A lone pipe line that does not continue a table stays prose.
        }
        if !line.trim().is_empty() {
            prose_start.get_or_insert(off);
            prose_end = end;
        }
        i += 1;
    }
    flush_prose(&mut prose_start, prose_end, &mut prose);
    (!tables.is_empty()).then_some((tables, prose))
}

/// Stitches consecutive structured tables (e.g. Markdown tables split across pages)
/// whose headers match after folding.
fn stitch_tables(tables: Vec<Table>) -> Vec<(Table, Vec<(usize, usize)>)> {
    let mut out: Vec<(Table, Vec<(usize, usize)>)> = Vec::new();
    for t in tables {
        let span = table_span(&t);
        if let Some((prev, spans)) = out.last_mut() {
            if same_headers(&prev.headers, &t.headers) {
                prev.rows.extend(t.rows);
                spans.push(span);
                continue;
            }
        }
        out.push((t, vec![span]));
    }
    out
}

fn parse_tables(text: &str, mime: &str, schema: &OntologySchema) -> Option<ParsedTables> {
    if let Some(parsed) = structured_ext::detect_and_parse_extended(text, mime) {
        return Some((stitch_tables(parsed.tables), parsed.prose));
    }
    parse_pipe_tables(text, schema)
}

/// The record tables of `text`, or `None` when it has no table the schema maps (the
/// caller then takes its usual route).
pub(super) fn extract(
    text: &str,
    mime: &str,
    schema: &OntologySchema,
    idx: &SchemaIndex,
    mode: SchemaMode,
) -> Option<TableFacts> {
    let (tables, mut prose) = parse_tables(text, mime, schema)?;
    let plans: Vec<Option<(String, Vec<Col>)>> = tables
        .iter()
        .map(|(t, _)| map_columns(schema, &t.headers))
        .collect();
    let pivots: Vec<bool> = tables
        .iter()
        .zip(&plans)
        .map(|((t, _), p)| p.is_none() && is_pivot(t))
        .collect();
    if plans.iter().all(Option::is_none) && !pivots.iter().any(|p| *p) {
        debug!(
            tables = tables.len(),
            "no table maps to one entity type; usual table route"
        );
        return None;
    }
    let chars: Vec<char> = text.chars().collect();
    let mut b = Builder {
        idx,
        mode,
        out: TableFacts::default(),
        next: 0,
    };
    for (((t, spans), plan), pivot) in tables.iter().zip(&plans).zip(&pivots) {
        let span = spans.first().copied().unwrap_or_else(|| table_span(t));
        match plan {
            Some((ty, cols)) => {
                b.record_table(t, ty, cols, &chars);
                b.out.tables_mapped += 1;
            }
            None if *pivot => {
                if b.pivot_table(schema, t, &chars) {
                    b.out.tables_mapped += 1;
                } else {
                    let msg = format!(
                        "pivot table with columns [{}] at chars {}-{} was not unpivoted: no entity type has a property for its row label, its column header and a number; its values are not in the result",
                        t.headers.join(", "),
                        span.0,
                        span.1
                    );
                    warn!("{msg}");
                    b.out.warnings.push(msg);
                }
            }
            None => {
                debug!(headers = ?t.headers, "table maps to no entity type; read as prose");
                prose.extend(spans.iter().copied());
            }
        }
    }
    prose.sort();
    b.out.prose = prose;
    Some(b.out)
}

/// Char range a table's cells cover.
fn table_span(t: &Table) -> (usize, usize) {
    let cells = t.rows.iter().flatten().flatten();
    let s = cells.clone().map(|c| c.char_start).min().unwrap_or(0);
    let e = cells.map(|c| c.char_end).max().unwrap_or(s);
    (s, e)
}

/// True when `text` holds a table this module reads (a record table or a pivot table).
pub fn applies(text: &str, mime: &str, schema: &OntologySchema) -> bool {
    let Some((tables, _)) = parse_tables(text, mime, schema) else {
        return false;
    };
    tables
        .iter()
        .any(|(t, _)| map_columns(schema, &t.headers).is_some() || is_pivot(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn units_and_totals() {
        assert_eq!(strip_unit("Price (USD)"), "Price");
        assert_eq!(strip_unit("(note)"), "(note)");
        assert!(is_total_label("Total"));
        assert!(is_total_label("Grand Total"));
        assert!(is_total_label("합계"));
        assert!(!is_total_label("Totalenergies Holdings Group"));
        assert_eq!(snake("Stock status"), "stock_status");
    }

    #[test]
    fn multipage_table_stitches_repeated_headers_and_continuations() {
        let schema: OntologySchema = serde_yaml::from_str(
            r#"
entity_types:
  - name: Contract
    properties:
      contract_id: { type: string, required: true }
      value_usd: { type: number }
      signed_on: { type: date }
    keys: [contract_id]
  - name: Company
    properties:
      name: { type: string, required: true }
    keys: [name]
relation_types:
  - { name: WITH_SUPPLIER, source: Contract, target: Company }
"#,
        )
        .unwrap();
        let idx = SchemaIndex::new(&schema);

        // Simulated multi-page PDF text joined with "\n\n" between pages:
        // Page 1 has the table header + 2 rows, page 2 repeats the header + 1 row,
        // page 3 continues without repeating the header + 1 row and trailing prose.
        let page1 = "Supplier contracts 2024\n\nContract ID | Supplier | Value (USD) | Signed on\nC-3001 | Borealis Metals | 480,000 | 2024-07-02\nC-3002 | Cobalt Freight | 125,000 | 2024-08-15";
        let page2 = "Contract ID | Supplier | Value (USD) | Signed on\nC-3003 | Delta Polymers | 92,500 | 2024-09-01";
        let page3 = "C-3004 | Ember Logistics | 310,000 | 2024-10-20\n\nContract C-3004 was signed by Tom Becker.";
        let text = format!("{page1}\n\n{page2}\n\n{page3}");
        let page2_start = page1.chars().count() + 2;
        let page3_start = page2_start + page2.chars().count() + 2;

        let facts = extract(&text, "application/pdf", &schema, &idx, SchemaMode::Strict)
            .expect("multipage PDF pipe table should be extracted");
        assert_eq!(
            facts.tables_mapped, 1,
            "all three pages stitch into one logical table"
        );

        let contracts: Vec<&Entity> = facts
            .entities
            .iter()
            .filter(|e| e.entity_type == "Contract")
            .collect();
        assert_eq!(
            contracts.len(),
            4,
            "repeated header must not become an entity"
        );
        assert_eq!(facts.relations.len(), 4);
        assert!(facts
            .relations
            .iter()
            .all(|r| r.relation_type == "WITH_SUPPLIER"));

        let pos = |cid: &str| {
            contracts
                .iter()
                .find(|e| e.properties.get("contract_id") == Some(&Value::String(cid.into())))
                .and_then(|e| e.provenance.first())
                .and_then(|p| p.char_start)
                .unwrap()
        };
        assert!(pos("C-3001") < page2_start);
        assert!(pos("C-3002") < page2_start);
        assert!(pos("C-3003") >= page2_start && pos("C-3003") < page3_start);
        assert!(pos("C-3004") >= page3_start);
        assert!(
            !facts.prose.is_empty(),
            "surrounding prose must be preserved"
        );
    }

    #[test]
    fn wide_row_decomposes_entities_properties_and_relations() {
        let schema: OntologySchema = serde_yaml::from_str(
            r#"
entity_types:
  - name: Contract
    properties:
      contract_id: { type: string, required: true }
      title: { type: string }
      value_usd: { type: number }
      signed_on: { type: date }
      status: { type: string }
    keys: [contract_id]
  - name: Company
    properties:
      name: { type: string, required: true }
      country: { type: string }
      industry: { type: string }
    keys: [name]
  - name: Person
    properties:
      name: { type: string, required: true }
      role: { type: string }
      email: { type: string }
    keys: [name]
relation_types:
  - { name: WITH_SUPPLIER, source: Contract, target: Company }
  - { name: OWNED_BY, source: Contract, target: Person }
  - { name: WORKS_FOR, source: Person, target: Company }
"#,
        )
        .unwrap();
        let idx = SchemaIndex::new(&schema);

        let csv = "\
Contract ID,Title,Value (USD),Signed On,Status,Supplier,Supplier Country,Supplier Industry,Owner,Owner Role,Owner Email
C-5001,Alloy Supply,480000,2024-07-02,Active,Borealis Metals,Sweden,Mining,Elena Vance,VP Procurement,elena@borealis.se
C-5002,Freight SLA,125000,2024-08-15,Pending,Cobalt Freight,Germany,Logistics,Jonas Lind,Director,jonas@cobalt.de
";
        let facts = extract(csv, "text/csv", &schema, &idx, SchemaMode::Strict)
            .expect("wide row CSV should be extracted");
        assert_eq!(facts.tables_mapped, 1);

        let c1 = facts
            .entities
            .iter()
            .find(|e| {
                e.entity_type == "Contract"
                    && e.properties.get("contract_id") == Some(&Value::String("C-5001".into()))
            })
            .expect("C-5001 contract");
        assert_eq!(
            c1.properties.get("title"),
            Some(&Value::String("Alloy Supply".into()))
        );
        assert_eq!(
            c1.properties.get("status"),
            Some(&Value::String("Active".into()))
        );
        assert!(c1.properties.get("value_usd").is_some_and(Value::is_number));
        assert!(!c1.properties.contains_key("supplier_country"));
        assert!(!c1.properties.contains_key("owner_email"));

        let company = facts
            .entities
            .iter()
            .find(|e| {
                e.entity_type == "Company"
                    && e.properties.get("name") == Some(&Value::String("Borealis Metals".into()))
            })
            .expect("Borealis Metals company");
        assert_eq!(
            company.properties.get("country"),
            Some(&Value::String("Sweden".into()))
        );
        assert_eq!(
            company.properties.get("industry"),
            Some(&Value::String("Mining".into()))
        );

        let person = facts
            .entities
            .iter()
            .find(|e| {
                e.entity_type == "Person"
                    && e.properties.get("name") == Some(&Value::String("Elena Vance".into()))
            })
            .expect("Elena Vance person");
        assert_eq!(
            person.properties.get("role"),
            Some(&Value::String("VP Procurement".into()))
        );
        assert_eq!(
            person.properties.get("email"),
            Some(&Value::String("elena@borealis.se".into()))
        );

        let rel_types: Vec<&str> = facts
            .relations
            .iter()
            .map(|r| r.relation_type.as_str())
            .collect();
        assert_eq!(
            rel_types.iter().filter(|&&t| t == "WITH_SUPPLIER").count(),
            2
        );
        assert_eq!(rel_types.iter().filter(|&&t| t == "OWNED_BY").count(), 2);
        assert_eq!(rel_types.iter().filter(|&&t| t == "WORKS_FOR").count(), 2);
    }
}
