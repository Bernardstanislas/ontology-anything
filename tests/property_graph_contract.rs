//! The `property_graph` output is a contract with the tools that read it (Meta Ontology
//! Lean keeps `tests/fixtures/property_graph/example.json` as its copy). This file pins
//! that example's shape, the contract name and version in `meta`, where every `iri` came
//! from, the store names each entity type gets in auto-ontology-mcp (the same as the
//! `auto_ontology_mcp` output's), and two schema rules checked on the same group's input: the JSON-LD output never
//! states a rule about a public term, and an OWL schema's unread rules are reported in
//! `meta.warnings` while the rules it can hold are kept. Offline, no API key.

use serde_json::Value;
use std::collections::BTreeSet;
use std::process::Command;

use ontology_engine::serializer::property_graph::{CONTRACT, CONTRACT_VERSION};

const DIR: &str = "tests/fixtures/property_graph";

fn extract(args: &[&str]) -> Value {
    let out = Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .arg("extract")
        .args(args)
        .args(["-m", "strict"])
        .args(if args.contains(&"--strategy") {
            &[][..]
        } else {
            &["--offline"][..]
        })
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("stdout is JSON")
}

fn group_b(format: &str) -> Value {
    extract(&[
        &format!("{DIR}/team.csv"),
        "--schema",
        &format!("{DIR}/team.schema.yaml"),
        "-f",
        format,
    ])
}

fn example() -> Value {
    pinned("example.json")
}

fn pinned(file: &str) -> Value {
    let raw =
        std::fs::read_to_string(format!("{}/{DIR}/{file}", env!("CARGO_MANIFEST_DIR"))).unwrap();
    serde_json::from_str(&raw).unwrap()
}

/// `held.txt` read by `held_plugin.py`, a stand-in for a model that bends facts to the
/// schema, with `TAKES` ends swapped in `held.schema.yaml` and the direction check on.
fn held_run() -> Value {
    extract(&[
        &format!("{DIR}/held.txt"),
        "--schema",
        &format!("{DIR}/held.schema.yaml"),
        "--strategy",
        &format!("{DIR}/held_plugin.py"),
        "--check-direction",
    ])
}

/// Every path to a value with its JSON type (`/entities/[]/id: string`). Array items
/// share one path, so the shape does not depend on how many facts there are; keys under
/// `properties` are data, not shape.
fn shape(v: &Value, path: &str, out: &mut BTreeSet<String>) {
    let ty = match v {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    };
    out.insert(format!("{path}: {ty}"));
    match v {
        Value::Array(a) => a.iter().for_each(|x| shape(x, &format!("{path}/[]"), out)),
        Value::Object(m)
            if path.ends_with("/properties") || path.ends_with("/auto_ontology_mcp/columns") =>
        {
            for x in m.values() {
                shape(x, &format!("{path}/*"), out);
            }
        }
        Value::Object(m) => {
            for (k, x) in m {
                shape(x, &format!("{path}/{k}"), out);
            }
        }
        _ => {}
    }
}

fn shape_of(v: &Value) -> BTreeSet<String> {
    let mut s = BTreeSet::new();
    shape(v, "", &mut s);
    s
}

#[test]
fn the_example_states_its_contract() {
    let ex = example();
    assert_eq!(ex["meta"]["contract"], CONTRACT);
    assert_eq!(ex["meta"]["contract_version"], CONTRACT_VERSION);
    assert_eq!(CONTRACT, "ontology-anything-property-graph");
    assert_eq!(CONTRACT_VERSION, "1.3");
    for key in ["meta", "schema", "entities", "relations"] {
        assert!(ex.get(key).is_some(), "example has no {key}");
    }
}

#[test]
fn property_graph_output_keeps_the_example_shape() {
    let out = group_b("property_graph");
    let (now, pinned) = (shape_of(&out), shape_of(&example()));
    let added: Vec<_> = now.difference(&pinned).collect();
    let removed: Vec<_> = pinned.difference(&now).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "property_graph shape changed; update tests/fixtures/property_graph/example.json \
         (and CONTRACT_VERSION when a key is renamed or removed).\nadded: {added:#?}\nremoved: {removed:#?}"
    );
    assert_eq!(
        out["schema"],
        example()["schema"],
        "schema differs from the example"
    );
    assert_eq!(out["meta"]["contract"], CONTRACT);
    assert_eq!(out["meta"]["contract_version"], CONTRACT_VERSION);
    // Other formats keep their own meta: the property graph contract is not stamped there.
    assert!(group_b("json_ld")["meta"].get("contract").is_none());
}

#[test]
fn every_iri_says_whether_the_user_declared_it_or_the_table_guessed_it() {
    let out = group_b("property_graph");
    let src = |kind: &str, name: &str| -> (Option<String>, Option<String>) {
        let t = out["schema"][kind]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("no {name}"));
        (
            t["iri"].as_str().map(str::to_string),
            t["iri_source"].as_str().map(str::to_string),
        )
    };
    let s = |a: &str, b: &str| (Some(a.to_string()), Some(b.to_string()));
    assert_eq!(
        src("entity_types", "Employee"),
        s("https://schema.org/Person", "user")
    );
    assert_eq!(
        src("entity_types", "Team"),
        s("https://schema.org/Organization", "user")
    );
    assert_eq!(
        src("entity_types", "Product"),
        s("https://schema.org/Product", "builtin")
    );
    assert_eq!(src("entity_types", "Staff"), (None, None));
    assert_eq!(
        src("relation_types", "MEMBER_OF"),
        s("https://schema.org/memberOf", "builtin")
    );
    assert_eq!(src("relation_types", "MANAGES"), (None, None));
    // The schema that rides along in JSON-LD says the same.
    let ld = group_b("json_ld");
    let emp = ld["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Product")
        .unwrap();
    assert_eq!(emp["iri_source"], "builtin");
}

#[test]
fn json_ld_states_no_rule_about_a_public_term() {
    let ld = group_b("json_ld");
    let graph = ld["@graph"].as_array().unwrap();
    let rules = [
        "rdfs:subClassOf",
        "rdfs:domain",
        "rdfs:range",
        "rdfs:subPropertyOf",
    ];
    for n in graph {
        let id = n["@id"].as_str().unwrap_or_default();
        if id.starts_with("https://schema.org/") || id.starts_with("http://xmlns.com/") {
            for r in rules {
                assert!(n.get(r).is_none(), "{id} gets {r}: {n}");
            }
        }
    }
    let node = |id: &str| {
        graph
            .iter()
            .find(|n| n["@id"] == id)
            .unwrap_or_else(|| panic!("no {id}"))
    };
    let emp = node("urn:ontology-anything:vocab:Employee");
    assert_eq!(
        emp["rdfs:subClassOf"]["@id"],
        "urn:ontology-anything:vocab:Staff"
    );
    let eq: Vec<&str> = emp["owl:equivalentClass"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["@id"].as_str())
        .collect();
    assert_eq!(
        eq,
        [
            "https://schema.org/Person",
            "http://xmlns.com/foaf/0.1/Person"
        ]
    );
    let member = node("urn:ontology-anything:vocab:member_of");
    assert_eq!(
        member["rdfs:domain"]["@id"],
        "urn:ontology-anything:vocab:Employee"
    );
    assert_eq!(
        member["rdfs:range"]["@id"],
        "urn:ontology-anything:vocab:Team"
    );
    assert_eq!(
        member["owl:equivalentProperty"][0]["@id"],
        "https://schema.org/memberOf"
    );
    // Facts still read the public term.
    assert_eq!(ld["@context"]["Employee"], "https://schema.org/Person");
}

#[test]
fn owl_rules_the_schema_cannot_hold_are_reported() {
    let out = extract(&[
        &format!("{DIR}/team.csv"),
        "--schema",
        &format!("{DIR}/owl-schema.ttl"),
    ]);
    let warnings: Vec<&str> = out["meta"]["warnings"]
        .as_array()
        .expect("meta.warnings")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let find = |kind: &str| {
        warnings
            .iter()
            .find(|w| w.contains(kind))
            .unwrap_or_else(|| panic!("no warning for {kind}: {warnings:#?}"))
            .to_string()
    };
    assert!(find("owl:inverseOf").contains("manages inverseOf"));
    let restriction = find("owl:Restriction");
    assert!(
        restriction.contains("Manager (manages someValuesFrom Product)"),
        "{restriction}"
    );
    assert_eq!(warnings.len(), 2, "{warnings:#?}");
    // `owl:disjointWith` and `owl:equivalentClass` to a named class are kept, not reported.
    let et = |name: &str| {
        out["schema"]["entity_types"]
            .as_array()
            .unwrap()
            .iter()
            .find(|t| t["name"] == name)
            .unwrap_or_else(|| panic!("no entity type {name}"))
            .clone()
    };
    assert_eq!(et("Employee")["disjoint_with"], serde_json::json!(["Team"]));
    assert_eq!(
        et("Product")["disjoint_with"],
        serde_json::json!(["Employee"])
    );
    assert_eq!(
        et("Employee")["same_as"],
        serde_json::json!(["https://schema.org/Person"])
    );
}

/// Each `schema.entity_types[]` of the property graph against the `define_entity` the
/// `auto_ontology_mcp` output makes for the same input: same table, and every property
/// maps to a column that entity defines.
fn assert_store_names_agree(input: &str, schema: &str) -> Value {
    let pg = extract(&[input, "--schema", schema, "-f", "property_graph"]);
    let aom = extract(&[input, "--schema", schema, "-f", "auto_ontology_mcp"]);
    let types = pg["schema"]["entity_types"].as_array().unwrap();
    assert!(!types.is_empty());
    for t in types {
        let name = t["name"].as_str().unwrap();
        let def = aom["entities"]
            .as_array()
            .unwrap()
            .iter()
            .find(|e| e["name"] == name)
            .unwrap_or_else(|| panic!("{input}: no define_entity for {name}"));
        let store = &t["auto_ontology_mcp"];
        assert_eq!(store["table"], def["table"], "{input}: table of {name}");
        let defined: BTreeSet<&str> = def["columns"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|c| c["name"].as_str())
            .collect();
        let columns = store["columns"].as_object().unwrap();
        for prop in t["properties"].as_object().unwrap().keys() {
            let col = columns[prop]
                .as_str()
                .unwrap_or_else(|| panic!("{name}.{prop}"));
            assert!(
                defined.contains(col),
                "{input}: {name}.{prop} -> {col} is not a column"
            );
        }
        for k in def["keys"].as_array().unwrap() {
            assert!(
                columns.values().any(|c| c == k),
                "{input}: key column {k} of {name} has no property"
            );
        }
    }
    pg
}

#[test]
fn store_names_match_the_auto_ontology_mcp_output() {
    // Korean names have no ASCII left, so auto-ontology-mcp hashes them; a reader
    // cannot guess these and must take them from the output.
    let pg = assert_store_names_agree(
        &format!("{DIR}/names-a.csv"),
        &format!("{DIR}/names-a.schema.yaml"),
    );
    let staff = pg["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "직원")
        .unwrap();
    assert_eq!(staff["auto_ontology_mcp"]["table"], "entity_9fb47775s");
    assert_eq!(
        staff["auto_ontology_mcp"]["columns"]["직함"],
        "col_f4d600b7"
    );
    assert_eq!(staff["auto_ontology_mcp"]["columns"]["name"], "name");
    let company = pg["schema"]["entity_types"]
        .as_array()
        .unwrap()
        .iter()
        .find(|t| t["name"] == "Company")
        .unwrap();
    assert_eq!(company["auto_ontology_mcp"]["table"], "companies");

    // A key property named `id` is the column `external_id` in the store.
    let dir = tempfile::tempdir().unwrap();
    let (csv, yaml) = (dir.path().join("ids.csv"), dir.path().join("ids.yaml"));
    std::fs::write(&csv, "id,name\nP-1,Alex Chen\nP-2,Priya Natarajan\n").unwrap();
    std::fs::write(
        &yaml,
        "entity_types:\n  - {name: Person, properties: {id: {type: string, required: true}, name: {type: string}}, keys: [id]}\n",
    )
    .unwrap();
    let pg = assert_store_names_agree(csv.to_str().unwrap(), yaml.to_str().unwrap());
    let person = &pg["schema"]["entity_types"][0]["auto_ontology_mcp"];
    assert_eq!(person["table"], "persons");
    assert_eq!(person["columns"]["id"], "external_id");

    assert_store_names_agree(
        &format!("{DIR}/team.csv"),
        &format!("{DIR}/team.schema.yaml"),
    );
}

#[test]
fn the_example_pins_the_store_names_shape() {
    let ex = example();
    let types = ex["schema"]["entity_types"].as_array().unwrap();
    assert!(!types.is_empty());
    for t in types {
        let store = t["auto_ontology_mcp"]
            .as_object()
            .unwrap_or_else(|| panic!("{} has no auto_ontology_mcp", t["name"]));
        assert_eq!(
            store.keys().map(String::as_str).collect::<Vec<_>>(),
            ["columns", "table"]
        );
        assert!(store["table"].is_string());
        let columns = store["columns"].as_object().unwrap();
        assert!(columns.values().all(Value::is_string));
        // Every property has a column, and nothing else does.
        assert_eq!(
            columns.keys().collect::<Vec<_>>(),
            t["properties"]
                .as_object()
                .unwrap()
                .keys()
                .collect::<Vec<_>>()
        );
    }
    let emp = types.iter().find(|t| t["name"] == "Employee").unwrap();
    assert_eq!(emp["auto_ontology_mcp"]["table"], "employees");
    assert_eq!(emp["auto_ontology_mcp"]["columns"]["title"], "title");
    // The 1.0 keys are still there.
    for key in ["name", "properties", "keys", "synonyms", "description"] {
        assert!(emp.get(key).is_some(), "Employee lost {key}");
    }
}

#[test]
fn held_relations_carry_both_ends_typed() {
    let out = held_run();
    let (now, pinned_shape) = (shape_of(&out), shape_of(&pinned("held-example.json")));
    let added: Vec<_> = now.difference(&pinned_shape).collect();
    let removed: Vec<_> = pinned_shape.difference(&now).collect();
    assert!(
        added.is_empty() && removed.is_empty(),
        "held shape changed; update tests/fixtures/property_graph/held-example.json.\nadded: {added:#?}\nremoved: {removed:#?}"
    );
    assert_eq!(out["meta"]["contract_version"], CONTRACT_VERSION);
    let ids: BTreeSet<&str> = out["entities"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["id"].as_str().unwrap())
        .collect();
    let held = out["held"].as_array().expect("held");
    let rels: Vec<&Value> = held.iter().filter(|h| h["kind"] == "relation").collect();
    assert_eq!(rels.len(), 2, "{held:#?}");
    for h in &rels {
        for key in ["source_type", "target_type", "source_name", "target_name"] {
            assert!(h[key].is_string(), "{key} missing on {h}");
        }
        for key in ["source_id", "target_id"] {
            let id = h[key]
                .as_str()
                .unwrap_or_else(|| panic!("{key} missing on {h}"));
            assert!(ids.contains(id), "{key} {id} is not in entities");
        }
        assert_eq!(
            h["name"],
            format!(
                "{} -> {}",
                h["source_name"].as_str().unwrap(),
                h["target_name"].as_str().unwrap()
            ),
            "the old `name` key is kept"
        );
    }
    let prescribed = rels.iter().find(|h| h["type"] == "PRESCRIBED").unwrap();
    assert_eq!(prescribed["source_type"], "Patient");
    assert_eq!(prescribed["target_type"], "Medication");
}

/// Meta Ontology Lean (acb0c7d3) keeps `contracts/ontology-anything/different_from.example.json`,
/// written by this engine at e645e097 from `people.csv` (`name\nAlex Chen\nChen\n`) and
/// `people.ttl`, as the input its `different_from` -> `diffInd` reader is tested on.
/// `different_from.json` is that file byte for byte; the same command has to write it again.
#[test]
fn different_from_contract_copy_matches_meta_ontology_lean() {
    let dir = tempfile::tempdir().unwrap();
    // Written here, not checked in: a CRLF checkout would change `source_blake3` and offsets.
    let csv = dir.path().join("people.csv");
    std::fs::write(&csv, "name\nAlex Chen\nChen\n").unwrap();
    let ttl = format!("{}/{DIR}/people.ttl", env!("CARGO_MANIFEST_DIR"));
    let mut out = extract(&[
        csv.to_str().unwrap(),
        "--schema",
        &ttl,
        "-f",
        "property_graph",
    ]);
    let mut pinned = pinned("different_from.json");
    // Values that change from run to run, and the contract version, which later minor
    // versions raise without changing this document's keys (the copy stays MOL's file).
    for doc in [&mut out, &mut pinned] {
        doc["meta"]["elapsed_ms"] = Value::from(0);
        doc["meta"]["cache_hit"] = Value::from(false);
        doc["meta"]["contract_version"] = Value::from(CONTRACT_VERSION);
    }
    assert_eq!(
        out, pinned,
        "property_graph output drifted from Meta Ontology Lean's different_from contract copy"
    );
    let c = &out["schema"]["constraints"][0];
    assert_eq!(c["kind"], "different_from");
    assert_eq!(
        c["params"]["members"],
        serde_json::json!(["Alex Chen", "Chen"])
    );
}

/// Meta Ontology Lean (MOL-93, 222794e) checks SHACL shapes and `property_graph`
/// constraints in closed world. `closed_world/` holds its fixtures: `--schema` reads the
/// shapes with no warning and keeps every rule as the schema states it, and the staff
/// `property_graph.json` (and its violating variant) is a `property_graph` document: every
/// key path is one the example has, and its `required` email is the rule both sides check.
#[test]
fn mol_closed_world_fixtures() {
    use ontology_engine::ir::{Entity, Relation};
    use ontology_engine::pipeline::validator::validate_graph;
    use ontology_engine::schema::load::schema_from_text;
    use ontology_engine::schema::{OntologySchema, SchemaMode};

    let cw = format!("{DIR}/closed_world");
    let raw =
        std::fs::read_to_string(format!("{}/{cw}/shapes.ttl", env!("CARGO_MANIFEST_DIR"))).unwrap();
    let (schema, warnings, _) = schema_from_text(&raw, "ttl").unwrap();
    assert!(warnings.is_empty(), "{warnings:?}");
    let prop = |ty: &str, p: &str| {
        schema
            .entity_types
            .iter()
            .find(|t| t.name == ty)
            .and_then(|t| t.properties.get(p))
            .unwrap_or_else(|| panic!("{ty}.{p} in {schema:#?}"))
            .clone()
    };
    // sh:minCount 1 + sh:datatype xsd:string
    let email = prop("Customer", "email");
    assert!(email.required && email.prop_type == "string", "{email:?}");
    // sh:in
    assert_eq!(
        prop("Order", "status").enum_values,
        Some(vec!["open".into(), "paid".into(), "cancelled".into()])
    );
    // sh:datatype xsd:decimal
    assert_eq!(prop("Order", "total").prop_type, "number");
    // sh:class + sh:maxCount 1 -> a many_to_one relation; sh:minCount 1 -> relation_count
    let rel = schema
        .relation_types
        .iter()
        .find(|r| r.source == "Order" && r.target == "Customer")
        .expect("Order -> Customer relation");
    assert_eq!(rel.cardinality.as_deref(), Some("many_to_one"));
    assert!(
        schema.constraints.iter().any(|c| c.kind == "relation_count"
            && c.target == "Order"
            && c.params["min"] == 1
            && c.params["relation"] == rel.name.as_str()),
        "{:?}",
        schema.constraints
    );
    // The same through the CLI: no warning in meta.
    let out = extract(&[
        &format!("{cw}/../team.csv"),
        "--schema",
        &format!("{cw}/shapes.ttl"),
    ]);
    let ws = out["meta"]["warnings"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    assert!(ws.is_empty(), "{ws:?}");

    let example = shape_of(&example());
    for (file, broken) in [
        ("property_graph.json", false),
        ("violating/property_graph.json", true),
    ] {
        let doc = pinned(&format!("closed_world/{file}"));
        let extra: Vec<String> = shape_of(&doc).difference(&example).cloned().collect();
        assert!(
            extra.is_empty(),
            "{file}: key paths the contract does not have: {extra:?}"
        );
        let schema: OntologySchema = serde_json::from_value(doc["schema"].clone())
            .unwrap_or_else(|e| panic!("{file}: schema: {e}"));
        schema.validate().unwrap_or_else(|e| panic!("{file}: {e}"));
        let ents: Vec<Entity> = serde_json::from_value(doc["entities"].clone()).unwrap();
        let rels: Vec<Relation> = serde_json::from_value(doc["relations"].clone()).unwrap();
        assert_eq!(ents.len(), 2, "{file}");
        let missing: Vec<String> = validate_graph(&schema, SchemaMode::Strict, &ents, &rels)
            .into_iter()
            .filter(|v| v.code == "MISSING_REQUIRED_PROPERTY")
            .map(|v| v.item_id)
            .collect();
        let want: Vec<String> = if broken { vec!["e2".into()] } else { vec![] };
        assert_eq!(
            missing, want,
            "{file}: Ben Cho has no email in the violating copy"
        );
    }
}
