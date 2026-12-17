//! Tables with merged cells, headers written over two rows and group columns, read with
//! `--offline` and no schema: no value lands under another column's header, a merged or
//! inherited value cites the cell where it is written, two tables next to each other stay
//! two tables, and plain tables read as before. Fixtures are built here (XLSX and DOCX
//! from minimal XML). Offline: no API key, no network.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

// ----------------------------------------------------------------------------- fixtures

/// `지역` over two header rows, `2023` and `2024` over two columns each.
const SALES_HTML: &str = "<html><body><table>\n\
<tr><th rowspan=\"2\">지역</th><th colspan=\"2\">2023</th><th colspan=\"2\">2024</th></tr>\n\
<tr><th>매출</th><th>이익</th><th>매출</th><th>이익</th></tr>\n\
<tr><td>서울</td><td>100</td><td>10</td><td>120</td><td>12</td></tr>\n\
<tr><td>부산</td><td>80</td><td>8</td><td>90</td><td>9</td></tr>\n\
</table></body></html>\n";

/// The same table as a CSV: the merged cells are written once, the rest left blank.
const SALES_CSV: &str =
    "지역,2023,,2024,\n,매출,이익,매출,이익\n서울,100,10,120,12\n부산,80,8,90,9\n";

/// `영업부` written once over three rows.
const ORG_HTML: &str = "<html><body><table>\n\
<tr><th>부서</th><th>이름</th><th>직급</th></tr>\n\
<tr><td rowspan=\"3\">영업부</td><td>김철수</td><td>과장</td></tr>\n\
<tr><td>이영희</td><td>대리</td></tr>\n\
<tr><td>박민수</td><td>사원</td></tr>\n\
<tr><td>개발부</td><td>최지훈</td><td>부장</td></tr>\n\
</table></body></html>\n";

/// A vertical merge written out: the group value once, blank below.
const ORG_CSV: &str =
    "부서,이름,직급\n영업부,김철수,과장\n,이영희,대리\n,박민수,사원\n개발부,최지훈,부장\n";

/// Two tables with different headers and widths, one right after the other.
const TWO_HTML: &str = "<html><body>\
<table><tr><th>지역</th><th>매출</th><th>이익</th></tr><tr><td>서울</td><td>100</td><td>10</td></tr><tr><td>부산</td><td>80</td><td>8</td></tr></table>\
<table><tr><th>부서</th><th>이름</th></tr><tr><td>영업부</td><td>김철수</td></tr><tr><td>개발부</td><td>이영희</td></tr></table>\
</body></html>\n";

/// Plain tables: no merge, and chance blanks that must stay blank.
const PLAIN_CSV: &str = "name,city,age\nKim,Seoul,30\nLee,,40\nPark,Busan,\n";
const BLANKS_CSV: &str = "name,city,team\nKim,Seoul,Red\nLee,,Blue\n,Busan,Red\nCho,Daegu,Blue\n";
const PLAIN_HTML: &str = "<table><tr><th>name</th><th>city</th><th>team</th></tr>\
<tr><td>Kim</td><td>Seoul</td><td>Red</td></tr><tr><td>Lee</td><td></td><td>Blue</td></tr>\
<tr><td>Cho</td><td>Daegu</td><td>Red</td></tr></table>";

fn zip(entries: &[(&str, String)]) -> Vec<u8> {
    let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
    let opts = zip::write::SimpleFileOptions::default();
    for (name, body) in entries {
        zip.start_file(*name, opts).unwrap();
        zip.write_all(body.as_bytes()).unwrap();
    }
    zip.finish().unwrap().into_inner()
}

/// A one-sheet XLSX: `rows` of cells (`""` writes no cell; a number is a number cell)
/// and its merged ranges.
fn xlsx(sheet: &str, rows: &[&[&str]], merges: &[&str]) -> Vec<u8> {
    let col = |i: usize| ((b'A' + i as u8) as char).to_string();
    let mut data = String::new();
    for (r, row) in rows.iter().enumerate() {
        data += &format!("<row r=\"{}\">", r + 1);
        for (c, v) in row.iter().enumerate() {
            if v.is_empty() {
                continue;
            }
            let at = format!("{}{}", col(c), r + 1);
            data += &if v.parse::<f64>().is_ok() {
                format!("<c r=\"{at}\"><v>{v}</v></c>")
            } else {
                format!("<c r=\"{at}\" t=\"inlineStr\"><is><t>{v}</t></is></c>")
            };
        }
        data += "</row>";
    }
    let merges: String = if merges.is_empty() {
        String::new()
    } else {
        format!(
            "<mergeCells count=\"{}\">{}</mergeCells>",
            merges.len(),
            merges
                .iter()
                .map(|m| format!("<mergeCell ref=\"{m}\"/>"))
                .collect::<String>()
        )
    };
    let ns = "xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\"";
    zip(&[
        (
            "[Content_Types].xml",
            "<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/worksheets/sheet1.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/></Types>".to_string(),
        ),
        (
            "xl/workbook.xml",
            format!("<?xml version=\"1.0\"?><workbook {ns}><sheets><sheet name=\"{sheet}\" sheetId=\"1\" r:id=\"rId1\"/></sheets></workbook>"),
        ),
        (
            "xl/_rels/workbook.xml.rels",
            "<?xml version=\"1.0\"?><Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet1.xml\"/></Relationships>".to_string(),
        ),
        (
            "xl/worksheets/sheet1.xml",
            format!("<?xml version=\"1.0\"?><worksheet {ns}><sheetData>{data}</sheetData>{merges}</worksheet>"),
        ),
    ])
}

/// A DOCX cell: text, grid columns it spans, and its vertical merge (`restart`,
/// `continue` or none).
type DocxCell<'a> = (&'a str, u32, Option<&'a str>);

/// A DOCX whose body is one table.
fn docx(rows: &[&[DocxCell<'_>]]) -> Vec<u8> {
    let mut body = String::from("<w:tbl>");
    for row in rows {
        body += "<w:tr>";
        for (text, span, vmerge) in row.iter() {
            let mut pr = String::new();
            if *span > 1 {
                pr += &format!("<w:gridSpan w:val=\"{span}\"/>");
            }
            match vmerge {
                Some("restart") => pr += "<w:vMerge w:val=\"restart\"/>",
                Some(_) => pr += "<w:vMerge/>",
                None => {}
            }
            body += &format!(
                "<w:tc><w:tcPr>{pr}</w:tcPr><w:p><w:r><w:t>{text}</w:t></w:r></w:p></w:tc>"
            );
        }
        body += "</w:tr>";
    }
    body += "</w:tbl>";
    zip(&[
        (
            "[Content_Types].xml",
            "<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/word/document.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml\"/></Types>".to_string(),
        ),
        (
            "word/document.xml",
            format!("<?xml version=\"1.0\" encoding=\"UTF-8\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body>{body}</w:body></w:document>"),
        ),
    ])
}

fn sales_xlsx() -> Vec<u8> {
    xlsx(
        "Sales",
        &[
            &["지역", "2023", "", "2024", ""],
            &["", "매출", "이익", "매출", "이익"],
            &["서울", "100", "10", "120", "12"],
            &["부산", "80", "8", "90", "9"],
        ],
        &["A1:A2", "B1:C1", "D1:E1"],
    )
}

fn org_xlsx() -> Vec<u8> {
    xlsx(
        "Org",
        &[
            &["부서", "이름", "직급"],
            &["영업부", "김철수", "과장"],
            &["", "이영희", "대리"],
            &["", "박민수", "사원"],
            &["개발부", "최지훈", "부장"],
        ],
        &["A2:A4"],
    )
}

fn sales_docx() -> Vec<u8> {
    let c = |t, s, v| (t, s, v);
    docx(&[
        &[
            c("지역", 1, Some("restart")),
            c("2023", 2, None),
            c("2024", 2, None),
        ],
        &[
            c("", 1, Some("continue")),
            c("매출", 1, None),
            c("이익", 1, None),
            c("매출", 1, None),
            c("이익", 1, None),
        ],
        &[
            c("서울", 1, None),
            c("100", 1, None),
            c("10", 1, None),
            c("120", 1, None),
            c("12", 1, None),
        ],
        &[
            c("부산", 1, None),
            c("80", 1, None),
            c("8", 1, None),
            c("90", 1, None),
            c("9", 1, None),
        ],
    ])
}

fn org_docx() -> Vec<u8> {
    let c = |t, v| (t, 1, v);
    docx(&[
        &[c("부서", None), c("이름", None), c("직급", None)],
        &[
            c("영업부", Some("restart")),
            c("김철수", None),
            c("과장", None),
        ],
        &[c("", Some("continue")), c("이영희", None), c("대리", None)],
        &[c("", Some("continue")), c("박민수", None), c("사원", None)],
        &[c("개발부", None), c("최지훈", None), c("부장", None)],
    ])
}

// ------------------------------------------------------------------------------ helpers

fn run(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_ontology-anything"))
        .current_dir(dir)
        .env_remove("OPENROUTER_API_KEY")
        .env_remove("ONTOLOGY_CONFIG")
        .env_remove("ONTOLOGY_DEFAULT_STRATEGY")
        .env_remove("RUST_LOG")
        .args(args)
        .output()
        .expect("binary runs")
}

/// Runs `extract <name> --offline` on `data` in a new folder.
fn extract(name: &str, data: &[u8]) -> Value {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join(name), data).unwrap();
    let out = run(dir.path(), &["extract", name, "--offline"]);
    assert!(
        matches!(out.status.code(), Some(0 | 3)),
        "{name} failed ({:?}): {}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    let doc: Value = serde_json::from_slice(&out.stdout).expect("result is JSON");
    assert_eq!(doc["meta"]["ai_calls"], 0, "{name}");
    doc
}

fn list<'a>(doc: &'a Value, key: &str) -> &'a [Value] {
    doc[key].as_array().map_or(&[], Vec::as_slice)
}

fn name(e: &Value) -> &str {
    e["properties"]["name"].as_str().unwrap_or("")
}

fn entity<'a>(doc: &'a Value, n: &str) -> &'a Value {
    list(doc, "entities")
        .iter()
        .find(|e| name(e) == n)
        .unwrap_or_else(|| panic!("no entity {n}: {doc}"))
}

/// A property by its header as written (`2023 매출`), whatever key style it was stored
/// under.
fn prop<'a>(e: &'a Value, header: &str) -> &'a Value {
    let fold = |s: &str| -> String {
        s.chars()
            .filter(|c| c.is_alphanumeric())
            .flat_map(char::to_lowercase)
            .collect()
    };
    let want = fold(header);
    e["properties"]
        .as_object()
        .and_then(|o| o.iter().find(|(k, _)| fold(k) == want).map(|(_, v)| v))
        .unwrap_or(&Value::Null)
}

fn warnings(doc: &Value) -> String {
    doc["meta"]["warnings"].to_string()
}

/// The provenance places (char offsets, line, sheet cell, paragraph) of the links from
/// the entity named `from` to the one named `to`.
fn link_places(doc: &Value, from: &str, to: &str) -> Vec<Value> {
    let id = |n: &str| entity(doc, n)["id"].clone();
    let (s, t) = (id(from), id(to));
    list(doc, "relations")
        .iter()
        .filter(|r| r["source_id"] == s && r["target_id"] == t)
        .flat_map(|r| list(r, "provenance"))
        .map(place)
        .collect()
}

fn place(p: &Value) -> Value {
    serde_json::json!({
        "char_start": p["char_start"],
        "char_end": p["char_end"],
        "line": p["line"],
        "cell_range": p["cell_range"],
        "paragraph": p["paragraph"],
    })
}

// -------------------------------------------------------------------------------- tests

#[test]
fn merged_and_two_row_headers_keep_every_value_under_its_column() {
    let (xlsx, docx) = (sales_xlsx(), sales_docx());
    for (file, data) in [
        ("sales.html", SALES_HTML.as_bytes()),
        ("sales.csv", SALES_CSV.as_bytes()),
        ("sales.xlsx", xlsx.as_slice()),
        ("sales.docx", docx.as_slice()),
    ] {
        let doc = extract(file, data);
        let seoul = entity(&doc, "서울");
        for (h, v) in [
            ("2023 매출", 100),
            ("2023 이익", 10),
            ("2024 매출", 120),
            ("2024 이익", 12),
        ] {
            assert_eq!(prop(seoul, h), &Value::from(v), "{file} {h}: {seoul}");
        }
        assert_eq!(
            prop(entity(&doc, "부산"), "2024 이익"),
            &Value::from(9),
            "{file}"
        );
        // The sub-header row is no record, and no header is a year alone.
        let names: BTreeSet<&str> = list(&doc, "entities").iter().map(name).collect();
        for n in ["매출", "이익", "2023", "100", "지역"] {
            assert!(!names.contains(n), "{file}: entity {n}: {names:?}");
        }
        let types: BTreeSet<&str> = list(&doc, "entities")
            .iter()
            .filter_map(|e| e["type"].as_str())
            .collect();
        assert!(!types.contains("2023"), "{file}: {types:?}");
        assert!(
            warnings(&doc).contains("1 sub-header row merged into the header"),
            "{file}: {}",
            warnings(&doc)
        );
    }
}

#[test]
fn merged_and_blank_group_cells_keep_their_department_and_cite_it() {
    let (xlsx, docx) = (org_xlsx(), org_docx());
    for (file, data) in [
        ("org.html", ORG_HTML.as_bytes()),
        ("org.csv", ORG_CSV.as_bytes()),
        ("org.xlsx", xlsx.as_slice()),
        ("org.docx", docx.as_slice()),
    ] {
        let doc = extract(file, data);
        for person in ["김철수", "이영희", "박민수"] {
            let links = link_places(&doc, person, "영업부");
            assert_eq!(links.len(), 1, "{file} {person}: {doc}");
        }
        assert_eq!(link_places(&doc, "최지훈", "개발부").len(), 1, "{file}");
        // The department written once: every link to it cites that one cell.
        let origin = place(&list(entity(&doc, "영업부"), "provenance")[0]);
        for person in ["이영희", "박민수"] {
            assert_eq!(
                link_places(&doc, person, "영업부")[0],
                origin,
                "{file} {person}"
            );
        }
        match file {
            "org.xlsx" => assert_eq!(origin["cell_range"], "A2", "{file}"),
            "org.csv" => {
                let at = ORG_CSV.find("영업부").unwrap();
                assert_eq!(
                    origin["char_start"],
                    ORG_CSV[..at].chars().count(),
                    "{file}"
                );
                assert_eq!(origin["line"], 2, "{file}");
            }
            "org.html" => assert_eq!(origin["line"], 3, "{file}: {origin}"),
            _ => assert_eq!(origin["paragraph"], 2, "{file}: {origin}"),
        }
        // Each person's own row still cites the person.
        assert_ne!(
            place(&list(entity(&doc, "이영희"), "provenance")[0]),
            origin
        );
        let w = warnings(&doc);
        if file == "org.csv" {
            assert!(
                w.contains("2 blank group cells filled from the row above"),
                "{w}"
            );
        } else {
            assert!(w.contains("tables: 2 merged cells expanded"), "{file}: {w}");
        }
    }
}

#[test]
fn tables_next_to_each_other_become_two_types() {
    let doc = extract("two.html", TWO_HTML.as_bytes());
    let type_of = |n: &str| entity(&doc, n)["type"].as_str().unwrap().to_string();
    assert_eq!(type_of("서울"), type_of("부산"));
    assert_ne!(type_of("김철수"), type_of("서울"));
    assert_eq!(prop(entity(&doc, "부산"), "이익"), &Value::from(8));
    // The second table's header and rows are no regions.
    let regions: BTreeSet<&str> = list(&doc, "entities")
        .iter()
        .filter(|e| e["type"] == type_of("서울").as_str())
        .map(name)
        .collect();
    assert_eq!(regions, BTreeSet::from(["서울", "부산"]));
}

#[test]
fn plain_tables_read_as_before() {
    // No merge, no band, no group column: chance blanks stay blank.
    let doc = extract("plain.csv", PLAIN_CSV.as_bytes());
    assert_eq!(prop(entity(&doc, "Lee"), "city"), &Value::Null);
    assert_eq!(prop(entity(&doc, "Park"), "age"), &Value::Null);
    assert_eq!(prop(entity(&doc, "Kim"), "age"), &Value::from(30));

    let doc = extract("blanks.csv", BLANKS_CSV.as_bytes());
    let names: BTreeSet<&str> = list(&doc, "entities").iter().map(name).collect();
    assert!(names.contains("Lee") && names.contains("Cho"), "{names:?}");
    assert_eq!(prop(entity(&doc, "Lee"), "city"), &Value::Null);
    let busan_row = list(&doc, "entities")
        .iter()
        .find(|e| prop(e, "city") == "Busan")
        .expect("the row without a name is kept");
    assert_ne!(
        name(busan_row),
        "Lee",
        "a blank name is not taken from the row above"
    );

    let doc = extract("plain.html", PLAIN_HTML.as_bytes());
    assert_eq!(prop(entity(&doc, "Lee"), "city"), &Value::Null);
    for (d, f) in [(&doc, "plain.html")] {
        let w = warnings(d);
        for word in ["merged", "sub-header", "group cell"] {
            assert!(!w.contains(word), "{f}: {w}");
        }
    }
    for (f, text) in [("plain.csv", PLAIN_CSV), ("blanks.csv", BLANKS_CSV)] {
        let w = warnings(&extract(f, text.as_bytes()));
        for word in ["merged", "sub-header", "group cell"] {
            assert!(!w.contains(word), "{f}: {w}");
        }
    }
}

#[test]
fn warnings_count_expanded_merged_and_filled_cells_without_values() {
    let doc = extract("sales.html", SALES_HTML.as_bytes());
    let w = warnings(&doc);
    // rowspan 지역 (1) and the two colspans (1 each).
    assert!(w.contains("tables: 3 merged cells expanded"), "{w}");
    assert!(w.contains("1 sub-header row merged into the header"), "{w}");
    let w = warnings(&extract("sales.xlsx", &sales_xlsx()));
    assert!(w.contains("tables: 3 merged cells expanded"), "{w}");
    let w = warnings(&extract("org.csv", ORG_CSV.as_bytes()));
    assert!(
        w.contains("2 blank group cells filled from the row above"),
        "{w}"
    );
    // Counts only: no cell value is quoted.
    for v in ["영업부", "서울", "매출"] {
        assert!(!w.contains(v), "{w}");
    }
}
