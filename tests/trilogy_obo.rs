//! OBO Foundry ontologies (BFO, RO, CL-base...) as `--schema`: a class or relation with an
//! OBO IRI goes by its `rdfs:label`, its `IAO:0000115` definition is its description, and
//! the oboInOwl synonyms are its synonyms. The fixture is hand-written in the shape of
//! those releases. Offline, no network.

use ontology_engine::schema::load::{schema_from_text, SchemaFormat};
use ontology_engine::schema::{EntityTypeDef, OntologySchema};

const CL_MINI: &str = include_str!("fixtures/obo/cl-mini.owl");
const OBO: &str = "http://purl.obolibrary.org/obo/";

fn read() -> (OntologySchema, Vec<String>) {
    let (s, w, format) = schema_from_text(CL_MINI, "owl").expect("reads");
    assert_eq!(format, SchemaFormat::RdfXml);
    (s, w)
}

fn by_iri<'a>(s: &'a OntologySchema, id: &str) -> &'a EntityTypeDef {
    let iri = format!("{OBO}{id}");
    s.entity_types
        .iter()
        .find(|e| e.iri.as_deref() == Some(iri.as_str()))
        .unwrap_or_else(|| panic!("no class {iri}: {:#?}", s.entity_types))
}

#[test]
fn obo_classes_go_by_their_labels_and_keep_their_iris() {
    let (s, _) = read();
    let names: Vec<&str> = s.entity_types.iter().map(|e| e.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "MaterialEntity",
            "Cell",
            "TCell",
            "Cell_GO_0005623",
            "HematopoieticSystem",
            "CL_0000001",
            "Sample",
        ]
    );
    let t = by_iri(&s, "CL_0000084");
    assert_eq!(t.name, "TCell");
    assert_eq!(t.subclass_of.as_deref(), Some("Cell"));
    assert_eq!(
        by_iri(&s, "CL_0000000").subclass_of.as_deref(),
        Some("MaterialEntity")
    );
    // No label: the OBO id stays the name, and the comment the description.
    let bare = by_iri(&s, "CL_0000001");
    assert_eq!(bare.subclass_of.as_deref(), Some("Cell"));
    assert!(bare.description.as_deref().unwrap().starts_with("No label"));
    // Not an OBO IRI: named as before, by its local name.
    let sample = s.entity_types.iter().find(|e| e.name == "Sample").unwrap();
    assert_eq!(sample.iri.as_deref(), Some("http://example.org/lab#Sample"));
    // The English label is the name when the class has several.
    assert_eq!(by_iri(&s, "UBERON_0002390").name, "HematopoieticSystem");
}

#[test]
fn a_label_two_classes_share_keeps_them_apart() {
    let (s, _) = read();
    assert_eq!(by_iri(&s, "CL_0000000").name, "Cell");
    let go = by_iri(&s, "GO_0005623");
    assert_eq!(go.name, "Cell_GO_0005623");
    assert!(go.same_as.is_empty(), "two terms, not one: {go:#?}");
    s.validate().expect("valid schema");
}

#[test]
fn definitions_and_synonyms_are_read() {
    let (s, _) = read();
    let cell = by_iri(&s, "CL_0000000");
    assert_eq!(
        cell.description.as_deref(),
        Some("The smallest living unit of an organism, closed by its own membrane.")
    );
    assert_eq!(cell.synonyms, ["cell in vivo"]);
    let t = by_iri(&s, "CL_0000084");
    assert_eq!(
        t.description.as_deref(),
        Some("A lymphocyte that carries a T cell receptor on its surface.")
    );
    // Exact, related, broad, then narrow; each once.
    assert_eq!(
        t.synonyms,
        [
            "T-cell",
            "T lymphocyte",
            "T-lymphocyte",
            "lymphocyte",
            "mature T cell"
        ]
    );
    // No definition: the label is the description, as before.
    assert_eq!(
        by_iri(&s, "GO_0005623").description.as_deref(),
        Some("cell")
    );
}

#[test]
fn obo_relations_go_by_their_labels_too() {
    let (s, w) = read();
    let part_of = s
        .relation_types
        .iter()
        .find(|r| r.iri.as_deref() == Some("http://purl.obolibrary.org/obo/BFO_0000050"))
        .expect("part of");
    assert_eq!(part_of.name, "PART_OF");
    assert_eq!(
        part_of.description.as_deref(),
        Some("A relation that holds between a part and the whole it is part of.")
    );
    let develops = s
        .relation_types
        .iter()
        .find(|r| r.name == "DEVELOPS_FROM")
        .expect("develops from");
    assert_eq!(
        (develops.source.as_str(), develops.target.as_str()),
        ("MaterialEntity", "MaterialEntity")
    );
    // A second property labelled `part of` keeps its id after the name.
    assert!(s
        .relation_types
        .iter()
        .any(|r| r.name == "PART_OF_RO_0009999"));
    // `T cell part_of some hematopoietic system` is read with the labelled names.
    assert!(
        s.constraints.iter().any(|c| c.kind == "relation_count"
            && c.target == "TCell"
            && c.params["relation"] == "PART_OF"
            && c.params["class"] == "HematopoieticSystem"),
        "{:#?}",
        s.constraints
    );
    // The annotated axiom is reported, not dropped quietly.
    assert!(w.iter().any(|w| w.contains("owl:Axiom")), "{w:#?}");
}
