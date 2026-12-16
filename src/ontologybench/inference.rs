//! Deterministic structural inference over tabular datasets without LLM calls (Task 8):
//!
//! * Composite keys (minimal multi-column unique keys)
//! * Partial and full inclusion dependencies (foreign-key / subset relationships)
//! * Functional dependencies (`X -> Y`)
//! * Hierarchies (`A -> B -> C` with strictly decreasing cardinalities)
//! * Units (from headers and value prefixes/suffixes)
//! * Temporal ordering rules (`start_date <= end_date`, etc.)
//! * Conditional rules (`IF col_a == v THEN col_b == w` / `< 0` / `>= 0`)
//! * Ambiguous-only model escalation queue (model is requested ONLY for ambiguous candidates)

use std::collections::{BTreeMap, HashMap, HashSet};

use serde::{Deserialize, Serialize};

use super::lake::RawTable;
use super::profile::{norm_key, Datatype, TableProfile};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompositeKey {
    pub table: String,
    pub columns: Vec<String>,
    pub row_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct InclusionDependency {
    pub child_table: String,
    pub child_columns: Vec<String>,
    pub parent_table: String,
    pub parent_columns: Vec<String>,
    pub containment: f64,
    pub is_partial: bool,
    pub unmatched_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct FunctionalDependency {
    pub table: String,
    pub determinant: String,
    pub dependent: String,
    pub distinct_determinants: usize,
    pub distinct_dependents: usize,
    pub satisfaction_rate: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HierarchyChain {
    pub table: String,
    /// Ordered from finest grain to coarsest grain (e.g. `["city", "state", "country"]`).
    pub levels: Vec<String>,
    pub cardinalities: Vec<usize>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct UnitInference {
    pub table: String,
    pub column: String,
    pub unit: String,
    pub source: String, // "header" | "value_affix"
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TemporalRule {
    pub table: String,
    pub earlier_column: String,
    pub later_column: String,
    pub expression: String,
    pub sample_size: usize,
    pub satisfaction_rate: f64,
    pub violations: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ConditionalRule {
    pub table: String,
    pub condition_column: String,
    pub condition_value: String,
    pub target_column: String,
    pub target_predicate: String,
    pub support: usize,
    pub confidence: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AmbiguousCandidate {
    pub kind: String,
    pub description: String,
    pub score: f64,
    pub needs_model: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct StructuralInferenceReport {
    pub ai_calls: usize,
    pub composite_keys: Vec<CompositeKey>,
    pub inclusion_dependencies: Vec<InclusionDependency>,
    pub functional_dependencies: Vec<FunctionalDependency>,
    pub hierarchies: Vec<HierarchyChain>,
    pub units: Vec<UnitInference>,
    pub temporal_rules: Vec<TemporalRule>,
    pub conditional_rules: Vec<ConditionalRule>,
    pub ambiguous_candidates: Vec<AmbiguousCandidate>,
}

/// Runs all deterministic structural inferences over `tables` and `profiles` with 0 AI calls.
pub fn infer_structure(
    tables: &[RawTable],
    profiles: &[TableProfile],
) -> StructuralInferenceReport {
    let mut rep = StructuralInferenceReport::default();

    for (ti, t) in tables.iter().enumerate() {
        let p = &profiles[ti];
        let tname = t.rel_path.clone();

        // 1. Composite keys (2-column minimal unique keys of non-unique columns).
        if t.rows >= 2 {
            let ncols = t.columns.len().min(12);
            'outer: for i in 0..ncols {
                if p.columns[i].nulls > 0 || p.columns[i].unique {
                    continue;
                }
                for j in (i + 1)..ncols {
                    if p.columns[j].nulls > 0 || p.columns[j].unique {
                        continue;
                    }
                    let mut seen: HashSet<(&str, &str)> = HashSet::with_capacity(t.rows);
                    let mut unique = true;
                    for r in 0..t.rows {
                        let a = t.values[i][r].as_deref().unwrap_or("");
                        let b = t.values[j][r].as_deref().unwrap_or("");
                        if !seen.insert((a, b)) {
                            unique = false;
                            break;
                        }
                    }
                    if unique {
                        rep.composite_keys.push(CompositeKey {
                            table: tname.clone(),
                            columns: vec![t.columns[i].clone(), t.columns[j].clone()],
                            row_count: t.rows,
                        });
                        break 'outer;
                    }
                }
            }
        }

        // 2. Functional dependencies (`X -> Y` where `distinct(X) > distinct(Y) > 1` or
        //    non-key column `X` uniquely determines `Y`).
        let mut fd_edges: Vec<(usize, usize)> = Vec::new();
        for x in 0..t.columns.len() {
            let px = &p.columns[x];
            if px.distinct < 2 || px.non_null < 2 {
                continue;
            }
            for y in 0..t.columns.len() {
                if x == y {
                    continue;
                }
                let py = &p.columns[y];
                if py.distinct < 2 || py.distinct > px.distinct {
                    continue;
                }
                let mut map: HashMap<&str, &str> = HashMap::new();
                let mut total = 0usize;
                let mut ok = 0usize;
                for r in 0..t.rows {
                    let (Some(vx), Some(vy)) = (&t.values[x][r], &t.values[y][r]) else {
                        continue;
                    };
                    total += 1;
                    match map.get(vx.as_str()) {
                        None => {
                            map.insert(vx.as_str(), vy.as_str());
                            ok += 1;
                        }
                        Some(&prev) if prev == vy.as_str() => ok += 1,
                        Some(_) => {}
                    }
                }
                if total >= 2 {
                    let rate = ok as f64 / total as f64;
                    if rate == 1.0 && !px.unique {
                        rep.functional_dependencies.push(FunctionalDependency {
                            table: tname.clone(),
                            determinant: t.columns[x].clone(),
                            dependent: t.columns[y].clone(),
                            distinct_determinants: px.distinct,
                            distinct_dependents: py.distinct,
                            satisfaction_rate: 1.0,
                        });
                        if px.distinct > py.distinct {
                            fd_edges.push((x, y));
                        }
                    } else if (0.85..1.0).contains(&rate) && !px.unique {
                        rep.ambiguous_candidates.push(AmbiguousCandidate {
                            kind: "functional_dependency".into(),
                            description: format!(
                                "{}: {} -> {} holds on {:.1}% of rows",
                                tname,
                                t.columns[x],
                                t.columns[y],
                                rate * 100.0
                            ),
                            score: rate,
                            needs_model: true,
                        });
                    }
                }
            }
        }

        // 3. Hierarchies: chains of >= 3 levels (`a -> b -> c` with strictly decreasing cardinalities).
        for &(a, b) in &fd_edges {
            for &(b2, c) in &fd_edges {
                if b == b2 && a != c {
                    let chain = vec![
                        t.columns[a].clone(),
                        t.columns[b].clone(),
                        t.columns[c].clone(),
                    ];
                    if !rep
                        .hierarchies
                        .iter()
                        .any(|h| h.table == tname && h.levels == chain)
                    {
                        rep.hierarchies.push(HierarchyChain {
                            table: tname.clone(),
                            levels: chain,
                            cardinalities: vec![
                                p.columns[a].distinct,
                                p.columns[b].distinct,
                                p.columns[c].distinct,
                            ],
                        });
                    }
                }
            }
        }

        // 4. Units (header suffix or value prefix/suffix).
        for (ci, col) in t.columns.iter().enumerate() {
            if let Some(u) = infer_unit_from_header(col) {
                rep.units.push(UnitInference {
                    table: tname.clone(),
                    column: col.clone(),
                    unit: u,
                    source: "header".into(),
                });
            } else if let Some(u) = infer_unit_from_values(&t.values[ci]) {
                rep.units.push(UnitInference {
                    table: tname.clone(),
                    column: col.clone(),
                    unit: u,
                    source: "value_affix".into(),
                });
            }
        }

        // 5. Temporal ordering rules between Date / DateTime columns.
        let date_cols: Vec<usize> = p
            .columns
            .iter()
            .enumerate()
            .filter(|(_, cp)| matches!(cp.datatype, Datatype::Date | Datatype::DateTime))
            .map(|(i, _)| i)
            .collect();
        for i in 0..date_cols.len() {
            for j in (i + 1)..date_cols.len() {
                let (a, b) = (date_cols[i], date_cols[j]);
                let mut total = 0usize;
                let mut a_le_b = 0usize;
                let mut b_le_a = 0usize;
                for r in 0..t.rows {
                    let (Some(va), Some(vb)) = (&t.values[a][r], &t.values[b][r]) else {
                        continue;
                    };
                    total += 1;
                    if va <= vb {
                        a_le_b += 1;
                    }
                    if vb <= va {
                        b_le_a += 1;
                    }
                }
                if total >= 2 {
                    if a_le_b == total {
                        rep.temporal_rules.push(TemporalRule {
                            table: tname.clone(),
                            earlier_column: t.columns[a].clone(),
                            later_column: t.columns[b].clone(),
                            expression: format!("{} <= {}", t.columns[a], t.columns[b]),
                            sample_size: total,
                            satisfaction_rate: 1.0,
                            violations: 0,
                        });
                    } else if b_le_a == total {
                        rep.temporal_rules.push(TemporalRule {
                            table: tname.clone(),
                            earlier_column: t.columns[b].clone(),
                            later_column: t.columns[a].clone(),
                            expression: format!("{} <= {}", t.columns[b], t.columns[a]),
                            sample_size: total,
                            satisfaction_rate: 1.0,
                            violations: 0,
                        });
                    }
                }
            }
        }

        // 6. Conditional rules (`IF cat_col == val THEN target_col == const | < 0 | >= 0`).
        for c_idx in 0..t.columns.len() {
            let pc = &p.columns[c_idx];
            if pc.datatype != Datatype::String || pc.distinct < 2 || pc.distinct > 10 {
                continue;
            }
            let mut groups: BTreeMap<&str, Vec<usize>> = BTreeMap::new();
            for r in 0..t.rows {
                if let Some(v) = t.values[c_idx][r].as_deref() {
                    groups.entry(v).or_default().push(r);
                }
            }
            for (gval, rows) in groups {
                if rows.len() < 2 {
                    continue;
                }
                for t_idx in 0..t.columns.len() {
                    if t_idx == c_idx {
                        continue;
                    }
                    let pt = &p.columns[t_idx];
                    if matches!(pt.datatype, Datatype::Integer | Datatype::Decimal) {
                        let nums: Vec<f64> = rows
                            .iter()
                            .filter_map(|&r| t.values[t_idx][r].as_deref()?.parse::<f64>().ok())
                            .collect();
                        if nums.len() >= 2 && nums.iter().all(|&x| x < 0.0) {
                            rep.conditional_rules.push(ConditionalRule {
                                table: tname.clone(),
                                condition_column: t.columns[c_idx].clone(),
                                condition_value: gval.to_string(),
                                target_column: t.columns[t_idx].clone(),
                                target_predicate: "< 0".into(),
                                support: nums.len(),
                                confidence: 1.0,
                            });
                        }
                    } else if pt.datatype == Datatype::String && pt.distinct >= 2 {
                        let vals: HashSet<&str> = rows
                            .iter()
                            .filter_map(|&r| t.values[t_idx][r].as_deref())
                            .collect();
                        if vals.len() == 1 {
                            let only = *vals.iter().next().unwrap();
                            rep.conditional_rules.push(ConditionalRule {
                                table: tname.clone(),
                                condition_column: t.columns[c_idx].clone(),
                                condition_value: gval.to_string(),
                                target_column: t.columns[t_idx].clone(),
                                target_predicate: format!("== '{only}'"),
                                support: rows.len(),
                                confidence: 1.0,
                            });
                        }
                    }
                }
            }
        }
    }

    // 7. Full & partial inclusion dependencies across tables (`child[c] ⊆ parent[p]`).
    for ci_t in 0..tables.len() {
        for pi_t in 0..tables.len() {
            if ci_t == pi_t {
                continue;
            }
            for cc in 0..tables[ci_t].columns.len() {
                let cprof = &profiles[ci_t].columns[cc];
                if cprof.keys.len() < 2 {
                    continue;
                }
                for pc in 0..tables[pi_t].columns.len() {
                    let pprof = &profiles[pi_t].columns[pc];
                    if !pprof.unique || pprof.keys.len() < 2 {
                        continue;
                    }
                    let matched = cprof
                        .keys
                        .iter()
                        .filter(|k| pprof.keys.contains(*k))
                        .count();
                    let containment = matched as f64 / cprof.keys.len() as f64;
                    let unmatched = cprof.keys.len() - matched;
                    if containment >= 0.75 {
                        rep.inclusion_dependencies.push(InclusionDependency {
                            child_table: tables[ci_t].rel_path.clone(),
                            child_columns: vec![tables[ci_t].columns[cc].clone()],
                            parent_table: tables[pi_t].rel_path.clone(),
                            parent_columns: vec![tables[pi_t].columns[pc].clone()],
                            containment: (containment * 10_000.0).round() / 10_000.0,
                            is_partial: containment < 1.0,
                            unmatched_count: unmatched,
                        });
                    } else if (0.50..0.75).contains(&containment) {
                        rep.ambiguous_candidates.push(AmbiguousCandidate {
                            kind: "partial_reference".into(),
                            description: format!(
                                "{}.{} -> {}.{} has {:.1}% containment",
                                tables[ci_t].rel_path,
                                tables[ci_t].columns[cc],
                                tables[pi_t].rel_path,
                                tables[pi_t].columns[pc],
                                containment * 100.0
                            ),
                            score: containment,
                            needs_model: true,
                        });
                    }
                }
            }
        }
    }

    // Silence unused norm_key warning if not needed elsewhere.
    let _ = norm_key;
    rep
}

fn infer_unit_from_header(col: &str) -> Option<String> {
    let l = col.to_lowercase();
    let suffixes = [
        ("_usd", "USD"),
        ("_eur", "EUR"),
        ("_krw", "KRW"),
        ("_kg", "kg"),
        ("_g", "g"),
        ("_lb", "lb"),
        ("_ms", "ms"),
        ("_sec", "s"),
        ("_s", "s"),
        ("_pct", "%"),
        ("_percent", "%"),
        ("_mm", "mm"),
        ("_cm", "cm"),
        ("_m", "m"),
        ("_km", "km"),
        ("_c", "°C"),
    ];
    for (suf, unit) in suffixes {
        if l.ends_with(suf) {
            return Some(unit.to_string());
        }
    }
    None
}

fn infer_unit_from_values(values: &[Option<String>]) -> Option<String> {
    let non_empty: Vec<&str> = values
        .iter()
        .flatten()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();
    if non_empty.len() < 2 {
        return None;
    }
    if non_empty.iter().all(|s| s.starts_with('$')) {
        return Some("USD".into());
    }
    if non_empty.iter().all(|s| s.starts_with('€')) {
        return Some("EUR".into());
    }
    if non_empty.iter().all(|s| s.starts_with('₩')) {
        return Some("KRW".into());
    }
    if non_empty.iter().all(|s| s.ends_with('%')) {
        return Some("%".into());
    }
    for suf in [" kg", " ms", " mm", " cm", " USD", " EUR", " KRW"] {
        if non_empty.iter().all(|s| s.ends_with(suf)) {
            return Some(suf.trim().to_string());
        }
    }
    None
}
