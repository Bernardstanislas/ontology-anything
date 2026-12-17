//! GraphML 1.0 for yEd, Gephi, Cytoscape and NetworkX (`nx.read_graphml`).
//!
//! Every attribute is declared with a `<key>`: the run's meta on the graph
//! (`extraction_strategy`...), `type`, `label`, `aliases`, `confidence`, `evidence`,
//! `locator` and each property on nodes (typed `long`, `double`, `boolean` or `string`),
//! and `type`, `confidence`, `evidence`, `locator` and properties on edges. `evidence` and
//! `locator` hold the first quote and place; `evidences` and `locators` hold every
//! distinct one, so a fact merged from page 3 and page 9 keeps both. Node ids are
//! document-independent ([`crate::ir::stable_id_map`]); lists are JSON text.

use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fmt::Write;

use super::neo4j_csv::Kind;
use super::stream::TextOut;
use super::{fact_evidences, fact_locators, json_list, meta_pairs, value_text};
use crate::ir::{stable_id_map, stable_relation_id, FactLineage, OntologyIR, Provenance};

/// XML text with `& < > " '` escaped and characters XML 1.0 forbids dropped.
pub(crate) fn esc(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            '\t' | '\n' | '\r' => out.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => out.push(c),
        }
    }
    out
}

fn attr_type(k: Kind) -> &'static str {
    match k {
        Kind::Long => "long",
        Kind::Double => "double",
        Kind::Boolean => "boolean",
        Kind::Text | Kind::TextList => "string",
    }
}

/// A `<data>` value in its key's type: numbers and booleans as is, mixed values as text.
fn data_text(v: &Value, kind: Kind) -> String {
    match (kind, v) {
        (Kind::Long | Kind::Double | Kind::Boolean, v) => v.to_string(),
        (_, v) => value_text(v),
    }
}

fn evidence(prov: &[Provenance]) -> Option<&str> {
    prov.iter()
        .filter(|p| p.verified != Some(false))
        .find_map(|p| p.evidence.as_deref())
}

struct Key {
    id: String,
    name: String,
    kind: Kind,
}

/// Property keys for one element kind: `<prefix><n>`, renamed `prop_<name>` when a
/// property shares a fixed attribute's name.
fn keys(props: &BTreeMap<&str, Vec<&Value>>, prefix: &str, fixed: &[&str]) -> Vec<(String, Key)> {
    props
        .iter()
        .enumerate()
        .map(|(i, (k, vs))| {
            let name = if fixed.contains(k) {
                format!("prop_{k}")
            } else {
                k.to_string()
            };
            (
                k.to_string(),
                Key {
                    id: format!("{prefix}{i}"),
                    name,
                    kind: Kind::infer(vs.iter().copied()),
                },
            )
        })
        .collect()
}

fn key_decl(out: &mut String, id: &str, for_: &str, name: &str, ty: &str) {
    let _ = writeln!(
        out,
        "  <key id=\"{}\" for=\"{for_}\" attr.name=\"{}\" attr.type=\"{ty}\"/>",
        esc(id),
        esc(name)
    );
}

fn data(out: &mut String, indent: &str, key: &str, text: &str) {
    let _ = writeln!(
        out,
        "{indent}<data key=\"{}\">{}</data>",
        esc(key),
        esc(text)
    );
}

/// `<prefix>locators` and `<prefix>evidences` (JSON lists) with every distinct source
/// location and quote; returns how many of each were written.
fn provenance_data(out: &mut String, prefix: &str, prov: &[Provenance]) -> (usize, usize) {
    let locators = fact_locators(prov);
    let evidences = fact_evidences(prov);
    if !locators.is_empty() {
        data(
            out,
            "      ",
            &format!("{prefix}locators"),
            &json_list(&locators),
        );
    }
    if !evidences.is_empty() {
        data(
            out,
            "      ",
            &format!("{prefix}evidences"),
            &json_list(&evidences),
        );
    }
    (locators.len(), evidences.len())
}

const NODE_FIXED: &[&str] = &[
    "type",
    "label",
    "aliases",
    "confidence",
    "evidence",
    "locator",
    "locators",
    "evidences",
    "source_blake3",
    "strategy",
    "models",
    "accepted_by",
];
const EDGE_FIXED: &[&str] = &[
    "type",
    "confidence",
    "evidence",
    "locator",
    "locators",
    "evidences",
    "source_blake3",
    "strategy",
    "models",
    "accepted_by",
];
/// Lineage attributes, the same on nodes (`n_`) and edges (`e_`).
const LINEAGE_KEYS: [&str; 4] = ["source_blake3", "strategy", "models", "accepted_by"];

fn lineage_data(out: &mut String, prefix: &str, l: Option<&FactLineage>) {
    if let Some(l) = l {
        for (k, v) in l.pairs() {
            data(out, "      ", &format!("{prefix}{k}"), &v);
        }
    }
}

pub fn serialize(ir: &OntologyIR) -> String {
    let mut bytes = Vec::new();
    let mut out = TextOut::new(&mut bytes, false);
    // Writing into a `Vec` cannot fail.
    let _ = write(ir.clone(), &mut out).and_then(|_| out.finish());
    String::from_utf8(bytes).unwrap_or_default()
}

/// Writes the GraphML document into `out` while consuming `ir`: each node and edge is
/// dropped once written.
pub(crate) fn write(mut ir: OntologyIR, out: &mut TextOut<'_>) -> std::io::Result<()> {
    let ids = stable_id_map(&ir);
    out.push_str("<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n");
    out.push_str(
        "<graphml xmlns=\"http://graphml.graphdrawing.org/xmlns\" \
         xmlns:xsi=\"http://www.w3.org/2001/XMLSchema-instance\" \
         xsi:schemaLocation=\"http://graphml.graphdrawing.org/xmlns \
         http://graphml.graphdrawing.org/xmlns/1.0/graphml.xsd\">\n",
    );

    let meta = meta_pairs(&ir);
    let meta_kinds: Vec<Kind> = meta
        .iter()
        .map(|(_, v)| Kind::infer([v].into_iter()))
        .collect();
    for ((k, _), kind) in meta.iter().zip(&meta_kinds) {
        key_decl(out, &format!("g_{k}"), "graph", k, attr_type(*kind));
    }
    for (id, name, ty) in [
        ("n_type", "type", "string"),
        ("n_label", "label", "string"),
        ("n_aliases", "aliases", "string"),
        ("n_confidence", "confidence", "double"),
        ("n_evidence", "evidence", "string"),
        ("n_locator", "locator", "string"),
        ("n_locators", "locators", "string"),
        ("n_evidences", "evidences", "string"),
    ] {
        key_decl(out, id, "node", name, ty);
    }
    for k in LINEAGE_KEYS {
        key_decl(out, &format!("n_{k}"), "node", k, "string");
    }
    let mut nprops: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for e in &ir.entities {
        for (k, v) in &e.properties {
            nprops.entry(k.as_str()).or_default().push(v);
        }
    }
    let nkeys = keys(&nprops, "np", NODE_FIXED);
    drop(nprops);
    for (_, k) in &nkeys {
        key_decl(out, &k.id, "node", &k.name, attr_type(k.kind));
    }
    for (id, name, ty) in [
        ("e_type", "type", "string"),
        ("e_confidence", "confidence", "double"),
        ("e_evidence", "evidence", "string"),
        ("e_locator", "locator", "string"),
        ("e_locators", "locators", "string"),
        ("e_evidences", "evidences", "string"),
    ] {
        key_decl(out, id, "edge", name, ty);
    }
    for k in LINEAGE_KEYS {
        key_decl(out, &format!("e_{k}"), "edge", k, "string");
    }
    let mut eprops: BTreeMap<&str, Vec<&Value>> = BTreeMap::new();
    for r in &ir.relations {
        for (k, v) in &r.properties {
            eprops.entry(k.as_str()).or_default().push(v);
        }
    }
    let ekeys = keys(&eprops, "ep", EDGE_FIXED);
    drop(eprops);
    for (_, k) in &ekeys {
        key_decl(out, &k.id, "edge", &k.name, attr_type(k.kind));
    }

    out.push_str("  <graph id=\"G\" edgedefault=\"directed\">\n");
    for ((k, v), kind) in meta.iter().zip(&meta_kinds) {
        data(out, "    ", &format!("g_{k}"), &data_text(v, *kind));
    }
    // (locators, evidence quotes) written, for the log.
    let mut written = (0usize, 0usize);
    let mut nodes: HashSet<&str> = HashSet::new();
    for e in std::mem::take(&mut ir.entities) {
        let Some(id) = ids.get(&e.id) else { continue };
        if !nodes.insert(id.as_str()) {
            continue;
        }
        let _ = writeln!(out, "    <node id=\"{}\">", esc(id));
        data(out, "      ", "n_type", &e.entity_type);
        if let Some(n) = e.display_name() {
            data(out, "      ", "n_label", &n);
        }
        if !e.aliases.is_empty() {
            data(
                out,
                "      ",
                "n_aliases",
                &serde_json::to_string(&e.aliases).unwrap_or_default(),
            );
        }
        if let Some(c) = e.confidence {
            data(out, "      ", "n_confidence", &c.to_string());
        }
        if let Some(ev) = evidence(&e.provenance) {
            data(out, "      ", "n_evidence", ev);
        }
        if let Some(p) = e.provenance.first() {
            data(out, "      ", "n_locator", &p.to_locator());
        }
        let (l, ev) = provenance_data(out, "n_", &e.provenance);
        written.0 += l;
        written.1 += ev;
        lineage_data(out, "n_", e.lineage.as_deref());
        for (name, k) in &nkeys {
            if let Some(v) = e.properties.get(name).filter(|v| !v.is_null()) {
                data(out, "      ", &k.id, &data_text(v, k.kind));
            }
        }
        out.push_str("    </node>\n");
        out.spill()?;
    }
    drop(nodes);
    let mut edge_ids: HashSet<String> = HashSet::new();
    for r in std::mem::take(&mut ir.relations) {
        let (Some(s), Some(t)) = (ids.get(&r.source_id), ids.get(&r.target_id)) else {
            continue;
        };
        let base = stable_relation_id(&r.relation_type, s, t);
        let mut eid = base.clone();
        let mut n = 2;
        while !edge_ids.insert(eid.clone()) {
            eid = format!("{base}_{n}");
            n += 1;
        }
        let _ = writeln!(
            out,
            "    <edge id=\"{}\" source=\"{}\" target=\"{}\">",
            esc(&eid),
            esc(s),
            esc(t)
        );
        data(out, "      ", "e_type", &r.relation_type);
        if let Some(c) = r.confidence {
            data(out, "      ", "e_confidence", &c.to_string());
        }
        if let Some(ev) = evidence(&r.provenance) {
            data(out, "      ", "e_evidence", ev);
        }
        if let Some(p) = r.provenance.first() {
            data(out, "      ", "e_locator", &p.to_locator());
        }
        let (l, ev) = provenance_data(out, "e_", &r.provenance);
        written.0 += l;
        written.1 += ev;
        lineage_data(out, "e_", r.lineage.as_deref());
        for (name, k) in &ekeys {
            if let Some(v) = r.properties.get(name).filter(|v| !v.is_null()) {
                data(out, "      ", &k.id, &data_text(v, k.kind));
            }
        }
        out.push_str("    </edge>\n");
        out.spill()?;
    }
    out.push_str("  </graph>\n</graphml>\n");
    tracing::debug!(
        format = "graphml",
        locators = written.0,
        evidence = written.1,
        "provenance written"
    );
    Ok(())
}
