//! An OBO ontology the size of CL-base (5,701 terms, 21,100 rules) reads in seconds: 6,000
//! labelled and defined classes with 21,000 `rdfs:subClassOf` links, made here, read in a
//! debug build in under 30 seconds. Offline, no network.

use ontology_engine::schema::load::schema_from_text;
use std::collections::HashSet;
use std::fmt::Write as _;
use std::time::{Duration, Instant};

const CLASSES: usize = 6_000;
const LINKS: usize = 21_000;

fn iri(i: usize) -> String {
    format!("http://purl.obolibrary.org/obo/CL_{i:07}")
}

/// Child -> parent links, each parent before its child: (c-1)·m/4 for m = 4, 3, 2, 1.
fn links() -> Vec<(usize, usize)> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(LINKS);
    'all: for c in 1..CLASSES {
        for m in (1..=4).rev() {
            let p = (c - 1) * m / 4;
            if seen.insert((c, p)) {
                out.push((c, p));
                if out.len() == LINKS {
                    break 'all;
                }
            }
        }
    }
    assert_eq!(out.len(), LINKS);
    out
}

fn ontology() -> String {
    let mut parents: Vec<Vec<usize>> = vec![Vec::new(); CLASSES];
    for (c, p) in links() {
        parents[c].push(p);
    }
    let mut x = String::with_capacity(CLASSES * 700);
    x.push_str(
        r#"<?xml version="1.0"?>
<rdf:RDF xmlns:obo="http://purl.obolibrary.org/obo/"
     xmlns:owl="http://www.w3.org/2002/07/owl#"
     xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"
     xmlns:rdfs="http://www.w3.org/2000/01/rdf-schema#"
     xmlns:oboInOwl="http://www.geneontology.org/formats/oboInOwl#">
    <owl:Ontology rdf:about="http://purl.obolibrary.org/obo/cl/cl-base.owl"/>
"#,
    );
    for (i, ps) in parents.iter().enumerate() {
        let _ = writeln!(x, "    <owl:Class rdf:about=\"{}\">", iri(i));
        for p in ps {
            let _ = writeln!(x, "        <rdfs:subClassOf rdf:resource=\"{}\"/>", iri(*p));
        }
        let _ = writeln!(
            x,
            "        <obo:IAO_0000115>Cell type number {i}, defined for the scale test.</obo:IAO_0000115>"
        );
        let _ = writeln!(
            x,
            "        <oboInOwl:hasExactSynonym>type {i} cell</oboInOwl:hasExactSynonym>"
        );
        let _ = writeln!(
            x,
            "        <rdfs:label xml:lang=\"en\">cell type {i}</rdfs:label>"
        );
        x.push_str("    </owl:Class>\n");
    }
    x.push_str("</rdf:RDF>\n");
    x
}

#[test]
fn a_cl_sized_obo_ontology_reads_in_seconds() {
    let text = ontology();
    let started = Instant::now();
    let (s, _, _) = schema_from_text(&text, "owl").expect("reads");
    let took = started.elapsed();
    eprintln!(
        "read {} classes and {LINKS} subClassOf links in {} ms",
        s.entity_types.len(),
        took.as_millis()
    );
    assert!(took < Duration::from_secs(30), "took {took:?}");
    assert_eq!(s.entity_types.len(), CLASSES);
    let c42 = s
        .entity_types
        .iter()
        .find(|e| e.iri.as_deref() == Some(iri(42).as_str()))
        .expect("class 42");
    assert_eq!(c42.name, "CellType42");
    // The first parent in the file: (42 - 1) * 4 / 4 = 41.
    assert_eq!(c42.subclass_of.as_deref(), Some("CellType41"));
    assert_eq!(
        c42.description.as_deref(),
        Some("Cell type number 42, defined for the scale test.")
    );
    assert_eq!(c42.synonyms, ["type 42 cell"]);
}
