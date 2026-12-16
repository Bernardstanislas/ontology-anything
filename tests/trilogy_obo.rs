//! OBO Foundry ontologies (BFO, RO, CL-base...) as `--schema`: a class or relation with a
//! numbered IRI (OBO `CL_0000084`, NCI `NCI_C12727`) goes by its `rdfs:label`, else its
//! `skos:prefLabel`, else its first exact synonym; its `IAO:0000115` definition is its
//! description, exact synonyms are its `synonyms`, related ones its `related_synonyms`
//! (weaker synonym evidence for Meta Ontology Lean, MOL-99), and broad and narrow ones its
//! `broad_synonyms` and `narrow_synonyms` (not equivalent terms, which MOL does not read).
//! The fixture is hand-written in the shape of those releases.
//! Offline, no network.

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
    // Exact synonyms are names; related, broad and narrow ones are kept apart from them
    // and from each other, each once.
    assert_eq!(t.synonyms, ["T-cell", "T lymphocyte"]);
    assert_eq!(t.related_synonyms, ["T-lymphocyte"]);
    assert_eq!(t.broad_synonyms, ["lymphocyte"]);
    assert_eq!(t.narrow_synonyms, ["mature T cell"]);
    // The label text the name was made from stays with the type.
    assert_eq!(t.label.as_deref(), Some("T cell"));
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

/// MOL-89's numbered-IRI inputs (meta-ontology-lean `testLabelCandidates`): mouse anatomy
/// classes in Turtle under an OBO-style namespace.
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
:MA_0000010 a owl:Class ; rdfs:label "eye" .
"#;

fn ma() -> OntologySchema {
    let (s, _, format) = schema_from_text(MA, "ttl").expect("reads");
    assert_eq!(format, SchemaFormat::Turtle);
    s
}

fn ma_class<'a>(s: &'a OntologySchema, id: &str) -> &'a EntityTypeDef {
    let iri = format!("http://mo.test/obo/{id}");
    s.entity_types
        .iter()
        .find(|e| e.iri.as_deref() == Some(iri.as_str()))
        .unwrap_or_else(|| panic!("no class {iri}"))
}

#[test]
fn a_numbered_class_without_a_label_goes_by_its_preferred_label() {
    let s = ma();
    let lung = ma_class(&s, "MA_0000002");
    assert_eq!(lung.name, "LeftLung");
    assert_eq!(lung.label.as_deref(), Some("left lung"));
    assert_eq!(
        lung.iri.as_deref(),
        Some("http://mo.test/obo/MA_0000002"),
        "the IRI stays"
    );
    let wall = ma_class(&s, "MA_0000009");
    assert_eq!(wall.name, "HeartWall");
    assert_eq!(wall.subclass_of.as_deref(), Some("Heart"));
}

#[test]
fn exact_synonyms_are_names_and_related_ones_are_not() {
    let s = ma();
    let kidney = ma_class(&s, "MA_0000007");
    assert_eq!(kidney.name, "RenalOrgan");
    assert!(kidney.synonyms.is_empty(), "{kidney:#?}");
    assert_eq!(kidney.related_synonyms, ["kidney"]);
    // An exact synonym written as a node with its own label.
    let spleen = ma_class(&s, "MA_0000008");
    assert_eq!(spleen.name, "Lien");
    assert_eq!(spleen.synonyms, ["spleen"]);
    assert!(spleen.related_synonyms.is_empty());
}

#[test]
fn a_non_obo_numbered_iri_goes_by_its_label_too() {
    let ofn = r#"Prefix(:=<http://hu.test/nci#>)
Prefix(rdfs:=<http://www.w3.org/2000/01/rdf-schema#>)
Prefix(skos:=<http://www.w3.org/2004/02/skos/core#>)
Prefix(oio:=<http://www.geneontology.org/formats/oboInOwl#>)
Ontology(<http://hu.test/nci>
  Declaration(Class(:NCI_C12727))
  Declaration(Class(:NCI_C12468))
  Declaration(Class(:NCI_C12401))
  AnnotationAssertion(rdfs:label :NCI_C12727 "Heart")
  AnnotationAssertion(oio:hasExactSynonym :NCI_C12468 "Left_Lung")
  AnnotationAssertion(skos:prefLabel :NCI_C12401 "Eye")
)
"#;
    let (s, _, format) = schema_from_text(ofn, "ofn").expect("reads");
    assert_eq!(format, SchemaFormat::OwlFunctional);
    let by = |id: &str| {
        let iri = format!("http://hu.test/nci#{id}");
        s.entity_types
            .iter()
            .find(|e| e.iri.as_deref() == Some(iri.as_str()))
            .unwrap_or_else(|| panic!("no class {iri}: {:#?}", s.entity_types))
    };
    let eye = by("NCI_C12401");
    assert_eq!(eye.name, "Eye");
    assert_eq!(eye.label, None, "the label is the name itself");
    assert_eq!(by("NCI_C12727").name, "Heart");
    // No label at all: the first exact synonym names it and stays a synonym.
    let lung = by("NCI_C12468");
    assert_eq!(lung.name, "LeftLung");
    assert_eq!(lung.synonyms, ["Left_Lung"]);
}

#[test]
fn a_label_two_classes_of_one_ontology_share_keeps_them_apart() {
    let s = ma();
    // `eye` labels two classes: the second keeps its id after the name.
    let a = ma_class(&s, "MA_0000005");
    let b = ma_class(&s, "MA_0000010");
    assert_eq!(a.name, "Eye");
    assert_eq!(b.name, "Eye_MA_0000010");
    assert_eq!(b.label.as_deref(), Some("eye"));
    // `Eye` is also an exact synonym of the eyeball: still its own class.
    let eyeball = ma_class(&s, "MA_0000006");
    assert_eq!(eyeball.name, "Eyeball");
    assert_eq!(eyeball.synonyms, ["Eye"]);
    for t in [a, b, eyeball] {
        assert!(t.same_as.is_empty(), "{t:#?}");
    }
    assert_eq!(s.entity_types.len(), 8);
    s.validate().expect("valid schema");
}
