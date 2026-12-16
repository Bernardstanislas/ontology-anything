//! Table reading from the trilogy sync: ragged CSV rows, title and header repairs,
//! decimal commas, and XLSX zero-padding. Offline, no API key, no network.

use serde_json::Value;
use std::io::{Cursor, Write};
use std::process::{Command, Output};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn extract(file: &std::path::Path, extra: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("RUST_LOG")
        .arg("extract")
        .arg(file)
        .args(extra)
        .output()
        .expect("binary runs")
}

fn run(file: &std::path::Path, extra: &[&str]) -> Value {
    let out = extract(file, extra);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).expect("json")
}

fn warnings(doc: &Value) -> Vec<&str> {
    doc["meta"]["warnings"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default()
}

fn entities(doc: &Value) -> &[Value] {
    doc["entities"].as_array().expect("entities")
}

fn zip_of(entries: &[(&str, &str)]) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in entries {
        w.start_file(
            *name,
            SimpleFileOptions::default().compression_method(CompressionMethod::Deflated),
        )
        .unwrap();
        w.write_all(body.as_bytes()).unwrap();
    }
    w.finish().unwrap().into_inner()
}

fn num(v: &Value) -> f64 {
    v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"))
}

#[test]
fn ragged_csv_rows_are_kept_and_counted() {
    let dir = tempfile::tempdir().unwrap();
    let mut csv = String::from("account_no,zip,name,amount\n");
    for i in 1..=20 {
        if i == 7 {
            csv.push_str("7,11111,LEAKSHORT\n");
        } else if i == 14 {
            csv.push_str("14,22222,Kim,10,LEAKLONG\n");
        } else {
            csv.push_str(&format!("{i},{i}0000,P{i},{i}.0\n"));
        }
    }
    let data = dir.path().join("accounts.csv");
    let schema = dir.path().join("accounts.yaml");
    std::fs::write(&data, csv).unwrap();
    std::fs::write(
        &schema,
        r#"entity_types:
  - name: Account
    keys: [account_no]
    properties:
      account_no: { type: string }
      zip: { type: string }
      name: { type: string }
      amount: { type: number }
"#,
    )
    .unwrap();
    let doc = run(
        &data,
        &[
            "--schema",
            schema.to_str().unwrap(),
            "--offline",
            "-m",
            "strict",
        ],
    );
    assert_eq!(entities(&doc).len(), 20, "{doc}");
    let w = warnings(&doc);
    let line = w
        .iter()
        .find(|s| s.starts_with("table:"))
        .copied()
        .unwrap_or_else(|| panic!("no table warning: {w:?}"));
    assert!(line.contains("1 row shorter than the header"), "{line}");
    assert!(line.contains("1 row longer than the header"), "{line}");
    assert!(
        !line.contains("LEAKSHORT") && !line.contains("LEAKLONG"),
        "{line}"
    );
}

#[test]
fn messy_headers_and_title_rows_parse_offline() {
    let dir = tempfile::tempdir().unwrap();
    let csv = dir.path().join("sales.csv");
    std::fs::write(
        &csv,
        "Sales report 2026\nname,,amount,name\nAlex,x,10,Kim\n",
    )
    .unwrap();
    let schema = dir.path().join("sales.yaml");
    std::fs::write(
        &schema,
        r#"entity_types:
  - name: Sale
    keys: [name]
    properties:
      name: { type: string }
      column_2: { type: string }
      amount: { type: number }
      name_2: { type: string }
      city: { type: string }
"#,
    )
    .unwrap();
    let doc = run(&csv, &["--schema", schema.to_str().unwrap(), "--offline"]);
    let row = entities(&doc)
        .iter()
        .find(|e| e["properties"]["name"] == "Alex")
        .unwrap_or_else(|| panic!("Alex missing: {doc}"));
    assert_eq!(row["properties"]["name_2"], "Kim");
    assert_eq!(num(&row["properties"]["amount"]), 10.0);
    let w = warnings(&doc).join("\n");
    assert!(w.contains("title row skipped"), "{w}");
    assert!(w.contains("blank header named by position"), "{w}");
    assert!(w.contains("duplicate header renamed"), "{w}");
    assert!(!w.contains("Kim") && !w.contains("Alex"), "{w}");

    let semi = dir.path().join("semi.csv");
    std::fs::write(&semi, "sep=;\nname;city;amount\nAlex;Seoul;10\n").unwrap();
    let doc = run(&semi, &["--schema", schema.to_str().unwrap(), "--offline"]);
    let row = entities(&doc)
        .iter()
        .find(|e| e["properties"]["name"] == "Alex")
        .unwrap_or_else(|| panic!("sep= file was not a table: {doc}"));
    assert_eq!(row["properties"]["city"], "Seoul");
    let w = warnings(&doc).join("\n");
    assert!(w.contains("sep= line skipped"), "{w}");
    assert!(!w.contains("Seoul"), "{w}");

    let xlsx = dir.path().join("titled.xlsx");
    let sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1" t="s"><v>0</v></c></row>
<row r="2"><c r="A2" t="s"><v>1</v></c><c r="B2" t="s"><v>2</v></c><c r="C2" t="s"><v>3</v></c></row>
<row r="3"><c r="A3" t="s"><v>4</v></c><c r="B3" t="s"><v>5</v></c><c r="C3"><v>10</v></c></row>
</sheetData></worksheet>"#;
    let sst = r#"<?xml version="1.0"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>Sales report 2026</t></si><si><t>name</t></si><si><t>city</t></si><si><t>amount</t></si><si><t>Alex</t></si><si><t>Seoul</t></si></sst>"#;
    std::fs::write(
        &xlsx,
        zip_of(&[
            ("xl/worksheets/sheet1.xml", sheet),
            ("xl/sharedStrings.xml", sst),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Sales" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#,
            ),
        ]),
    )
    .unwrap();
    let doc = run(&xlsx, &["--schema", schema.to_str().unwrap(), "--offline"]);
    let row = entities(&doc)
        .iter()
        .find(|e| e["properties"]["name"] == "Alex")
        .unwrap_or_else(|| panic!("xlsx title row was not skipped: {doc}"));
    assert_eq!(row["properties"]["city"], "Seoul");
}

#[test]
fn decimal_commas_keep_their_value() {
    let dir = tempfile::tempdir().unwrap();
    let csv = dir.path().join("balances.csv");
    std::fs::write(
        &csv,
        r#"id,eu,us
a,"1,5","1,200"
b,"2,5","1,200.50"
c,"1.200,50","1.200"
d,"1,200","1,234,567"
e,"1.200","15"
f,"1.234.567","10"
g,"1,200.50","0"
h,"1,2,3","8"
"#,
    )
    .unwrap();
    let schema = dir.path().join("balances.yaml");
    std::fs::write(
        &schema,
        r#"entity_types:
  - name: Balance
    keys: [id]
    properties:
      id: { type: string }
      eu: { type: number }
      us: { type: number }
"#,
    )
    .unwrap();
    let doc = run(
        &csv,
        &[
            "--schema",
            schema.to_str().unwrap(),
            "--offline",
            "-m",
            "strict",
        ],
    );
    let prop = |id: &str, key: &str| -> Option<f64> {
        let e = entities(&doc)
            .iter()
            .find(|e| e["properties"]["id"] == id)
            .unwrap_or_else(|| panic!("{id} missing: {doc}"));
        let v = &e["properties"][key];
        if v.is_null() {
            None
        } else {
            Some(num(v))
        }
    };
    let close = |got: Option<f64>, want: f64, label: &str| {
        let got = got.unwrap_or_else(|| panic!("{label} missing"));
        assert!((got - want).abs() < 1e-6, "{label}: {got} != {want}");
    };
    close(prop("a", "eu"), 1.5, "1,5");
    close(prop("b", "eu"), 2.5, "2,5");
    close(prop("c", "eu"), 1200.5, "1.200,50");
    close(prop("d", "eu"), 1.2, "eu 1,200");
    close(prop("e", "eu"), 1200.0, "eu 1.200");
    close(prop("f", "eu"), 1_234_567.0, "1.234.567");
    close(prop("g", "eu"), 1200.5, "eu 1,200.50");
    assert!(
        prop("h", "eu").is_none(),
        "1,2,3 must not be a number: {doc}"
    );
    close(prop("a", "us"), 1200.0, "us 1,200");
    close(prop("b", "us"), 1200.5, "us 1,200.50");
    close(prop("c", "us"), 1.2, "us 1.200");
    close(prop("d", "us"), 1_234_567.0, "us 1,234,567");
    close(prop("e", "us"), 15.0, "15 stays 15");
}

#[test]
fn xlsx_zero_padded_cells_keep_their_zeros() {
    let dir = tempfile::tempdir().unwrap();
    let xlsx = dir.path().join("codes.xlsx");
    let styles = r#"<?xml version="1.0"?><styleSheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><numFmts count="1"><numFmt numFmtId="164" formatCode="00000"/></numFmts><cellXfs count="2"><xf numFmtId="0"/><xf numFmtId="164" applyNumberFormat="1"/></cellXfs></styleSheet>"#;
    let sheet = r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>
<row r="1"><c r="A1" t="s"><v>0</v></c><c r="B1" t="s"><v>1</v></c></row>
<row r="2"><c r="A2" s="1"><v>123</v></c><c r="B2"><v>123</v></c></row>
</sheetData></worksheet>"#;
    let sst = r#"<?xml version="1.0"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><si><t>badge</t></si><si><t>plain</t></si></sst>"#;
    std::fs::write(
        &xlsx,
        zip_of(&[
            ("xl/styles.xml", styles),
            ("xl/worksheets/sheet1.xml", sheet),
            ("xl/sharedStrings.xml", sst),
            (
                "xl/workbook.xml",
                r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets><sheet name="Codes" sheetId="1" r:id="rId1"/></sheets></workbook>"#,
            ),
            (
                "xl/_rels/workbook.xml.rels",
                r#"<?xml version="1.0"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet1.xml"/></Relationships>"#,
            ),
            (
                "[Content_Types].xml",
                r#"<?xml version="1.0"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="xml" ContentType="application/xml"/><Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#,
            ),
        ]),
    )
    .unwrap();
    let schema = dir.path().join("codes.yaml");
    std::fs::write(
        &schema,
        r#"entity_types:
  - name: Item
    keys: [badge]
    properties:
      badge: { type: string }
      plain: { type: string }
"#,
    )
    .unwrap();
    let doc = run(
        &xlsx,
        &[
            "--schema",
            schema.to_str().unwrap(),
            "--offline",
            "-m",
            "strict",
        ],
    );
    let row = entities(&doc)
        .first()
        .unwrap_or_else(|| panic!("no row: {doc}"));
    assert_eq!(row["properties"]["badge"], "00123", "{row}");
    assert_eq!(row["properties"]["plain"], "123", "{row}");
}
