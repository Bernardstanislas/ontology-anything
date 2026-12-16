//! Meta Ontology Lean (MOL-89) matches classes with numbered IRIs across ontologies by
//! their name keys: `rdfs:label`, `skos:prefLabel` and `oboInOwl:hasExactSynonym`, never a
//! related synonym. These tests read a small numbered-IRI ontology (the inputs of MOL-89's
//! `testLabelCandidates`: mouse anatomy classes in Turtle, NCI classes in Functional
//! Syntax), write it as Turtle and JSON-LD, check that the label text and exact synonyms
//! travel in those predicates and related synonyms only in `oboInOwl:hasRelatedSynonym`,
//! and that `--schema` reads the output back to the same schema. Offline, no network.

use std::collections::BTreeSet;

use ontology_engine::ir::OntologyIR;
use ontology_engine::schema::load::schema_from_text;
use ontology_engine::schema::OntologySchema;
use ontology_engine::serializer::{json_ld, turtle};
use serde_json::{json, Value};

const MA: &str = r#"@prefix rdfs: <http://www.w3.org/2000/01/rdf-schema#> .
@prefix owl: <http://www.w3.org/2002/07/owl#> .
@prefix skos: <http://www.w3.org/2004/02/skos/core#> .
@prefix oio: <http://www.geneontology.org/formats/oboInOwl#> .
@prefix : <http://mo.test/obo/> .
:MA_0000001 a owl:Class ; rdfs:label "heart" .
:MA_0000002 a owl:Class ; skos:prefLabel "left lung" .
:MA_0000005 a owl:Class ; rdfs:label "eye" .
:MA_0000006 a owl:Class ; rdfs:label "eyeball" ; oio:hasExactSynonym "Eye" .
:MA_0000007 a owl:Class ; rdfs:label "renal organ" ; oio:hasRelatedSynonym "kidney" .
:MA_0000008 a owl:Class ; rdfs:label "lien" ; oio:hasExactSynonym [ a oio:Synonym ; rdfs:label "spleen" ] .
:MA_0000009 a owl:Class ; rdfs:label "heart wall" ; rdfs:subClassOf :MA_0000001 .
:BFO_0000050 a owl:ObjectProperty ; rdfs:label "part of" ;
    rdfs:domain :MA_0000009 ; rdfs:range :MA_0000001 .
"#;

const NCI: &str = r#"Prefix(:=<http://hu.test/nci#>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Prefix(skos:=<http://www.w3.org/2004/02/skos/core#>)
Prefix(oio:=<http://www.geneontology.org/formats/oboInOwl#>)
Ontology(<http://hu.test/nci>
  Declaration(Class(:NCI_C12727))
  Declaration(Class(:NCI_C12468))
  Declaration(Class(:NCI_C12401))
  Declaration(Class(:NCI_C12415))
  Declaration(Class(:NCI_C12432))
  AnnotationAssertion(rdfs:label :NCI_C12727 "Heart")
  AnnotationAssertion(oio:hasExactSynonym :NCI_C12468 "Left_Lung")
  AnnotationAssertion(skos:prefLabel :NCI_C12401 "Eye")
  AnnotationAssertion(rdfs:label :NCI_C12415 "Kidney")
  AnnotationAssertion(rdfs:label :NCI_C12432 "Spleen")
)
"#;

const RDFS_LABEL: &str = "http://www.w3.org/2000/01/rdf-schema#label";
const PREF_LABEL: &str = "http://www.w3.org/2004/02/skos/core#prefLabel";
const EXACT: &str = "http://www.geneontology.org/formats/oboInOwl#hasExactSynonym";
const RELATED: &str = "http://www.geneontology.org/formats/oboInOwl#hasRelatedSynonym";
const NAME_PREDICATES: [&str; 3] = [RDFS_LABEL, PREF_LABEL, EXACT];

fn read(text: &str, ext: &str) -> OntologySchema {
    let (s, _, _) = schema_from_text(text, ext).expect("reads");
    s
}

fn ir_with(schema: OntologySchema) -> OntologyIR {
    let meta = serde_json::from_value(json!({
        "input_modality": "text", "schema_mode": "strict", "extraction_strategy": "test",
        "cache_hit": false, "provider": "test", "model_used": "test", "elapsed_ms": 0
    }))
    .unwrap();
    OntologyIR {
        meta,
        schema,
        entities: Vec::new(),
        relations: Vec::new(),
        proposed_extensions: Default::default(),
        source: Default::default(),
        passages: Vec::new(),
        glossary: Vec::new(),
        held: Vec::new(),
    }
}

/// The class a type is written as: the subject whose `rdfs:label` is the type's name.
fn subject_named<'a>(triples: &'a [(String, String, String)], name: &str) -> &'a str {
    triples
        .iter()
        .find(|(_, p, o)| p == RDFS_LABEL && o == name)
        .map(|(s, ..)| s.as_str())
        .unwrap_or_else(|| panic!("no rdfs:label {name:?}"))
}

fn objects(triples: &[(String, String, String)], s: &str, preds: &[&str]) -> BTreeSet<String> {
    triples
        .iter()
        .filter(|(ts, p, _)| ts == s && preds.contains(&p.as_str()))
        .map(|(.., o)| o.clone())
        .collect()
}

/// The name keys Meta Ontology Lean reads for each type of `schema` from `triples`, and
/// its related terms, checked against what the schema holds.
fn assert_name_predicates(schema: &OntologySchema, triples: &[(String, String, String)]) {
    for et in &schema.entity_types {
        let s = subject_named(triples, &et.name);
        let mut want: BTreeSet<String> = et.synonyms.iter().cloned().collect();
        want.insert(et.name.clone());
        want.extend(et.label.clone());
        assert_eq!(
            objects(triples, s, &NAME_PREDICATES),
            want,
            "name keys of {}",
            et.name
        );
        let related: BTreeSet<String> = et.related_synonyms.iter().cloned().collect();
        assert_eq!(
            objects(triples, s, &[RELATED]),
            related,
            "related terms of {}",
            et.name
        );
    }
}

/// What a `--schema` round trip must keep: names, label texts, exact and related
/// synonyms, parents, descriptions, relation ends, and each public IRI (as the class's
/// `iri` or among its `same_as`).
fn assert_same_schema(want: &OntologySchema, got: &OntologySchema) {
    assert_eq!(want.entity_types.len(), got.entity_types.len(), "{got:#?}");
    for w in &want.entity_types {
        let g = got
            .entity_types
            .iter()
            .find(|g| g.name == w.name)
            .unwrap_or_else(|| panic!("{} lost: {:#?}", w.name, got.entity_types));
        assert_eq!(g.label, w.label, "label of {}", w.name);
        assert_eq!(g.synonyms, w.synonyms, "synonyms of {}", w.name);
        assert_eq!(
            g.related_synonyms, w.related_synonyms,
            "related synonyms of {}",
            w.name
        );
        assert_eq!(g.subclass_of, w.subclass_of, "parent of {}", w.name);
        assert_eq!(g.description, w.description, "description of {}", w.name);
        let iri = w.iri.as_deref().unwrap();
        assert!(
            g.iri.as_deref() == Some(iri) || g.same_as.iter().any(|s| s == iri),
            "{iri} lost: {g:#?}"
        );
    }
    assert_eq!(want.relation_types.len(), got.relation_types.len());
    for w in &want.relation_types {
        let g = got
            .relation_types
            .iter()
            .find(|g| g.name == w.name)
            .unwrap_or_else(|| panic!("{} lost", w.name));
        assert_eq!(g.label, w.label, "label of {}", w.name);
        assert_eq!((&g.source, &g.target), (&w.source, &w.target));
    }
}

fn jsonld_triples(doc: &Value) -> Vec<(String, String, String)> {
    // Through the engine's own JSON-LD reader, so prefixes expand as `--schema` sees them.
    let ctx = doc["@context"].as_object().unwrap();
    let expand = |k: &str| -> String {
        match k.split_once(':') {
            Some((p, l)) if ctx.get(p).and_then(Value::as_str).is_some() => {
                format!("{}{l}", ctx[p].as_str().unwrap())
            }
            _ => k.to_string(),
        }
    };
    let mut out = Vec::new();
    for node in doc["@graph"].as_array().unwrap() {
        let Some(id) = node["@id"].as_str() else {
            continue;
        };
        for (k, v) in node.as_object().unwrap() {
            let vals: Vec<&Value> = match v {
                Value::Array(a) => a.iter().collect(),
                other => vec![other],
            };
            for x in vals {
                if let Some(text) = x.as_str() {
                    out.push((expand(id), expand(k), text.to_string()));
                }
            }
        }
    }
    out
}

#[test]
fn numbered_classes_read_with_their_label_texts() {
    let ma = read(MA, "ttl");
    let by = |n: &str| ma.entity_types.iter().find(|e| e.name == n).unwrap();
    assert_eq!(by("Heart").label.as_deref(), Some("heart"));
    assert_eq!(by("LeftLung").label.as_deref(), Some("left lung"));
    assert_eq!(by("Lien").synonyms, ["spleen"]);
    assert_eq!(by("RenalOrgan").related_synonyms, ["kidney"]);
    let part_of = &ma.relation_types[0];
    assert_eq!(part_of.name, "PART_OF");
    assert_eq!(part_of.label.as_deref(), Some("part of"));

    let nci = read(NCI, "ofn");
    let names: Vec<&str> = nci.entity_types.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(names, ["Heart", "LeftLung", "Eye", "Kidney", "Spleen"]);
}

#[test]
fn turtle_output_writes_labels_and_exact_synonyms_as_names_and_reads_back() {
    for (text, ext) in [(MA, "ttl"), (NCI, "ofn")] {
        let schema = read(text, ext);
        let ttl = turtle::serialize(&ir_with(schema.clone()), "urn:ontology-anything:");
        assert!(ttl.contains("@prefix skos: <http://www.w3.org/2004/02/skos/core#> ."));
        assert!(ttl.contains("@prefix oboInOwl: <http://www.geneontology.org/formats/oboInOwl#> ."));
        let triples = ontology_engine::schema::turtle::parse_triples(&ttl).expect("parses");
        assert_name_predicates(&schema, &triples);
        let back = read(&ttl, "ttl");
        assert_same_schema(&schema, &back);
    }
    // The spelled-out predicates, as a reader of the file sees them.
    let ttl = turtle::serialize(&ir_with(read(MA, "ttl")), "urn:ontology-anything:");
    assert!(ttl.contains("skos:prefLabel \"heart\""), "{ttl}");
    assert!(ttl.contains("oboInOwl:hasExactSynonym \"spleen\""), "{ttl}");
    assert!(
        ttl.contains("oboInOwl:hasRelatedSynonym \"kidney\""),
        "{ttl}"
    );
    assert!(ttl.contains("skos:prefLabel \"part of\""), "{ttl}");
    let triples = ontology_engine::schema::turtle::parse_triples(&ttl).unwrap();
    let kidney_as_name = triples
        .iter()
        .any(|(_, p, o)| o == "kidney" && NAME_PREDICATES.contains(&p.as_str()));
    assert!(
        !kidney_as_name,
        "a related synonym written as a name: {ttl}"
    );
}

#[test]
fn json_ld_output_writes_the_same_name_keys_and_reads_back() {
    for (text, ext) in [(MA, "ttl"), (NCI, "ofn")] {
        let schema = read(text, ext);
        let doc = json_ld::serialize_with_base(&ir_with(schema.clone()), "urn:ontology-anything:");
        assert_eq!(
            doc["@context"]["skos"],
            "http://www.w3.org/2004/02/skos/core#"
        );
        assert_eq!(
            doc["@context"]["oboInOwl"],
            "http://www.geneontology.org/formats/oboInOwl#"
        );
        assert_name_predicates(&schema, &jsonld_triples(&doc));
        let back = read(&doc.to_string(), "jsonld");
        assert_same_schema(&schema, &back);
    }
    let doc = json_ld::serialize_with_base(&ir_with(read(MA, "ttl")), "urn:ontology-anything:");
    let node = |name: &str| {
        doc["@graph"]
            .as_array()
            .unwrap()
            .iter()
            .find(|n| n["rdfs:label"] == name)
            .unwrap_or_else(|| panic!("no node {name}"))
            .clone()
    };
    assert_eq!(node("Heart")["skos:prefLabel"], "heart");
    assert_eq!(node("Lien")["oboInOwl:hasExactSynonym"], json!(["spleen"]));
    let kidney = node("RenalOrgan");
    assert_eq!(kidney["oboInOwl:hasRelatedSynonym"], json!(["kidney"]));
    assert!(kidney.get("oboInOwl:hasExactSynonym").is_none());
    assert_eq!(node("PART_OF")["skos:prefLabel"], "part of");
}

#[test]
fn a_schema_without_label_texts_writes_no_new_name_keys() {
    // A plain schema keeps the output it had: `rdfs:label` only, and no extra triples.
    let schema: OntologySchema = serde_json::from_value(json!({
        "entity_types": [{"name": "Person", "properties": {"name": {"type": "string"}}}],
        "relation_types": []
    }))
    .unwrap();
    let ttl = turtle::serialize(&ir_with(schema.clone()), "urn:ontology-anything:");
    assert!(
        !ttl.contains("skos:prefLabel") && !ttl.contains("oboInOwl:has"),
        "{ttl}"
    );
    let back = read(&ttl, "ttl");
    let p = back
        .entity_types
        .iter()
        .find(|e| e.name == "Person")
        .unwrap();
    assert_eq!(p.label, None);
    assert!(p.synonyms.is_empty() && p.related_synonyms.is_empty());
}
