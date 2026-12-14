//! Exercise the default schema-driven extractor through the offline CLI.
use serde_json::Value;
use std::collections::BTreeMap;
use std::fs;
use std::process::Command;

fn extract(keys: &str, parts: &[&str]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let schema = dir.path().join("schema.yaml");
    fs::write(
        &schema,
        format!(
            r#"
entity_types:
  - name: Employee
    properties:
      name: {{ type: string }}
      employee_id: {{ type: string }}
      office: {{ type: string }}
    keys: [{keys}]
  - name: Department
    properties:
      name: {{ type: string }}
    keys: [name]
relation_types:
  - {{ name: IN_TEAM, source: Employee, target: Department }}
"#
        ),
    )
    .unwrap();
    let data = dir.path().join("data");
    fs::create_dir(&data).unwrap();
    for (i, rows) in parts.iter().enumerate() {
        fs::write(
            data.join(format!("{i}.csv")),
            format!("name,employee_id,office,department\n{rows}\n"),
        )
        .unwrap();
    }
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_ontology-anything"));
    cmd.env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .arg("extract");
    if parts.len() > 1 {
        cmd.arg(data).arg("--merge");
    } else {
        cmd.arg(data.join("0.csv"));
    }
    let out = cmd
        .arg("--offline")
        .arg("--schema")
        .arg(schema)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let graph: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(graph["meta"]["ai_calls"], 0);
    assert!(graph.get("held").is_none(), "{graph}");
    graph
}

// Department -> (employee graph id, employee number, source count).
fn assignments(doc: &Value) -> BTreeMap<String, (String, String, usize)> {
    let entities = doc["entities"].as_array().unwrap();
    let get = |id: &Value| entities.iter().find(|e| e["id"] == *id).unwrap();
    let mut result = BTreeMap::new();
    for r in doc["relations"].as_array().unwrap() {
        assert_eq!(r["type"], "IN_TEAM");
        let employee = get(&r["source_id"]);
        let department = get(&r["target_id"]);
        assert_eq!(employee["type"], "Employee");
        assert_eq!(department["type"], "Department");
        let prov = r["provenance"].as_array().unwrap();
        assert!(prov.iter().all(|p| p["verified"] == true));
        let key = department["properties"]["name"]
            .as_str()
            .unwrap()
            .to_owned();
        let row = (
            employee["id"].as_str().unwrap().to_owned(),
            employee["properties"]["employee_id"]
                .as_str()
                .unwrap_or_default()
                .to_owned(),
            prov.len(),
        );
        assert!(result.insert(key, row).is_none());
    }
    result
}

#[test]
fn offline_homonyms() {
    let a = "Alex Kim,E100,Seoul,Sales";
    let b = "Alex Kim,E200,Busan,Design";
    for doc in [
        extract("employee_id", &[&format!("{a}\n{b}\n{a}")]),
        extract("employee_id", &[a, b, a]),
    ] {
        let rows = assignments(&doc);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows["Sales"].1, "E100");
        assert_eq!(rows["Design"].1, "E200");
        assert_ne!(rows["Sales"].0, rows["Design"].0);
        assert_eq!(rows["Sales"].2, 2);
        assert_eq!(rows["Design"].2, 1);
        let entities = doc["entities"].as_array().unwrap();
        assert_eq!(entities.len(), 4);
        for e in entities.iter().filter(|e| e["type"] == "Employee") {
            let id = e["properties"]["employee_id"].as_str().unwrap();
            let p = e["provenance"].as_array().unwrap();
            assert_eq!(p.len(), if id == "E100" { 2 } else { 1 });
            assert!(p
                .iter()
                .all(|q| q["evidence"].as_str().unwrap().contains(id)));
        }
    }
}

#[test]
fn composite_keys() {
    let a = "Alex Kim,E100,Seoul,Sales";
    let b = "Min Lee,E100,Seoul,Design";
    let c = "Alex Kim,E100,Busan,Research";
    let expected = assignments(&extract("name, office", &[&format!("{a}\n{b}\n{c}\n{a}")]));
    assert_eq!(expected.len(), 3);
    assert_eq!(expected["Sales"].2, 2);
    assert_ne!(expected["Sales"].0, expected["Design"].0);
    assert_ne!(expected["Sales"].0, expected["Research"].0);
    assert_eq!(
        expected,
        assignments(&extract("name, office", &[&format!("{c}\n{b}\n{a}\n{a}")]))
    );
    assert_eq!(
        expected,
        assignments(&extract("name, office", &[a, b, c, a]))
    );
    // A shared part of an incomplete key does not establish identity.
    let partial = extract("employee_id, office", &["June,E100,,East\nMay,E100,,West"]);
    let rows = assignments(&partial);
    assert_ne!(rows["East"].0, rows["West"].0);
    // These tuples collide if key components are joined with an unescaped pipe.
    let doc = extract("employee_id, office", &["June,A|B,C,East\nMay,A,B|C,West"]);
    let rows = assignments(&doc);
    assert_ne!(rows["East"].0, rows["West"].0);
}

#[test]
fn ambiguous_mentions() {
    let a = "Alex Kim,E100,Seoul,Sales";
    let b = "Alex Kim,E200,Seoul,Design";
    let unknown = "Alex Kim,,Seoul,Lab";
    let one = assignments(&extract("employee_id", &[&format!("{unknown}\n{a}")]));
    assert_eq!(one["Lab"].0, one["Sales"].0);
    let mut previous = None;
    for rows in [[a, b, unknown], [unknown, b, a], [b, unknown, a]] {
        let got = assignments(&extract("employee_id", &[&rows.join("\n")]));
        assert_eq!(got, assignments(&extract("employee_id", &rows)));
        assert_eq!(got["Lab"].1, "");
        assert_ne!(got["Lab"].0, got["Sales"].0);
        assert_ne!(got["Lab"].0, got["Design"].0);
        assert_eq!(got["Sales"].1, "E100");
        assert_eq!(got["Design"].1, "E200");
        if let Some(expected) = previous {
            assert_eq!(got, expected);
        }
        previous = Some(got);
    }
}
