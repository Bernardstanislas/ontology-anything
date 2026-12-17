//! A Mermaid flowchart (`graph LR`) that GitHub, GitLab, Notion and Obsidian render.
//!
//! The run's meta comes first as `%% meta.<key>: <value>` comments, then each fact's
//! lineage as `%% lineage.<node or edge>: accepted_by=...; strategy=...` comments and its
//! source locations as `%% provenance.<node or edge>: page 3; page 9` comments. Evidence
//! quotes are not written (the loss report counts them as lost). Node ids are
//! `n_<stable id>` (ASCII letters, digits and `_` only); labels are quoted and their
//! quotes, angle brackets, `#` and `|` written as Mermaid entity codes.

use std::collections::HashSet;
use std::fmt::Write;

use super::stream::TextOut;
use super::{meta_pairs, positional_locators, value_text};
use crate::ir::{stable_id_map, FactLineage, OntologyIR, Provenance};

/// A label safe inside `["..."]` and `|"..."|`.
pub(crate) fn label(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("#quot;"),
            '#' => out.push_str("#35;"),
            '<' => out.push_str("#lt;"),
            '>' => out.push_str("#gt;"),
            '|' => out.push_str("#124;"),
            '`' => out.push_str("#96;"),
            '\n' | '\r' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
}

/// `n_` + the id with anything but ASCII letters, digits and `_` turned into `_`.
pub(crate) fn node_id(id: &str) -> String {
    let mut out = String::with_capacity(id.len() + 2);
    out.push_str("n_");
    out.extend(id.chars().map(|c| {
        if c.is_ascii_alphanumeric() || c == '_' {
            c
        } else {
            '_'
        }
    }));
    out
}

pub(crate) fn comment(s: &str) -> String {
    s.replace(['\n', '\r'], " ")
}

pub fn serialize(ir: &OntologyIR) -> String {
    let mut bytes = Vec::new();
    let mut out = TextOut::new(&mut bytes, false);
    // Writing into a `Vec` cannot fail.
    let _ = write(ir.clone(), &mut out).and_then(|_| out.finish());
    String::from_utf8(bytes).unwrap_or_default()
}

/// Writes the flowchart into `out` while consuming `ir`: each node and edge is dropped
/// once its line is written.
pub(crate) fn write(mut ir: OntologyIR, out: &mut TextOut<'_>) -> std::io::Result<()> {
    let ids = stable_id_map(&ir);
    out.push_str("%% ontology-anything Mermaid export\n");
    for (k, v) in meta_pairs(&ir) {
        let _ = writeln!(out, "%% meta.{k}: {}", comment(&value_text(&v)));
    }
    // Lineage and source locations of each fact as comments, so the diagram stays auditable.
    let mut locators = 0usize;
    let mut audit = |out: &mut TextOut<'_>,
                     key: &str,
                     l: Option<&FactLineage>,
                     prov: &[Provenance]|
     -> std::io::Result<()> {
        if let Some(l) = l {
            let _ = writeln!(
                out,
                "%% lineage.{key}: accepted_by={}; strategy={}; models={}; source_blake3={}",
                comment(&l.accepted_by),
                comment(&l.strategy),
                comment(&l.models.join(",")),
                l.source_blake3
            );
        }
        let places = positional_locators(prov);
        if !places.is_empty() {
            locators += places.len();
            let places: Vec<String> = places.iter().map(|p| comment(p)).collect();
            let _ = writeln!(out, "%% provenance.{key}: {}", places.join("; "));
        }
        out.spill()
    };
    let mut seen: HashSet<String> = HashSet::new();
    for e in &ir.entities {
        if let Some(id) = ids.get(&e.id) {
            let nid = node_id(id);
            if seen.insert(nid.clone()) {
                audit(out, &nid, e.lineage.as_deref(), &e.provenance)?;
            }
        }
    }
    drop(seen);
    for r in &ir.relations {
        if let (Some(s), Some(t)) = (ids.get(&r.source_id), ids.get(&r.target_id)) {
            let key = format!(
                "{}-{}->{}",
                node_id(s),
                comment(&r.relation_type),
                node_id(t)
            );
            audit(out, &key, r.lineage.as_deref(), &r.provenance)?;
        }
    }
    tracing::debug!(
        format = "mermaid",
        locators,
        evidence = 0usize,
        "provenance written"
    );
    out.push_str("graph LR\n");
    let mut written: HashSet<String> = HashSet::new();
    for e in std::mem::take(&mut ir.entities) {
        let Some(id) = ids.get(&e.id) else { continue };
        let nid = node_id(id);
        if !written.insert(nid.clone()) {
            continue;
        }
        let name = e.display_name().unwrap_or_else(|| id.clone());
        let _ = writeln!(
            out,
            "  {nid}[\"{}<br/><i>{}</i>\"]",
            label(&name),
            label(&e.entity_type)
        );
        out.spill()?;
    }
    drop(written);
    for r in std::mem::take(&mut ir.relations) {
        let (Some(s), Some(t)) = (ids.get(&r.source_id), ids.get(&r.target_id)) else {
            continue;
        };
        let _ = writeln!(
            out,
            "  {} -->|\"{}\"| {}",
            node_id(s),
            label(&r.relation_type),
            node_id(t)
        );
        out.spill()?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_and_ids_are_safe() {
        assert_eq!(
            label("a \"b\" <c> #1 | d"),
            "a #quot;b#quot; #lt;c#gt; #35;1 #124; d"
        );
        assert_eq!(node_id("person_ab-c d"), "n_person_ab_c_d");
    }
}
