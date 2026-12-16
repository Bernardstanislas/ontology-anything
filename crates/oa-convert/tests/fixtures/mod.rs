//! Tiny documents built in memory, so binary fixtures stay rare (the only committed
//! ones are two real Word 97 files in `legacy/`, made once with macOS `textutil`).
//! Shared with the engine tests through `#[path]`.
#![allow(dead_code)]

use std::io::{Cursor, Write};
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A ZIP with the given entries; `mimetype` is stored first and uncompressed (EPUB rule).
pub fn zip_of(entries: &[(&str, String)]) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in entries {
        let method = if *name == "mimetype" {
            CompressionMethod::Stored
        } else {
            CompressionMethod::Deflated
        };
        w.start_file(
            *name,
            SimpleFileOptions::default().compression_method(method),
        )
        .unwrap();
        w.write_all(body.as_bytes()).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// A ZIP of binary entries (nested archives, zip bombs), all deflated.
pub fn zip_bytes(entries: &[(&str, &[u8])]) -> Vec<u8> {
    let mut w = ZipWriter::new(Cursor::new(Vec::new()));
    for (name, body) in entries {
        w.start_file(
            *name,
            SimpleFileOptions::default()
                .compression_method(CompressionMethod::Deflated)
                .large_file(body.len() > u32::MAX as usize / 2),
        )
        .unwrap();
        w.write_all(body).unwrap();
    }
    w.finish().unwrap().into_inner()
}

/// An OpenDocument text: `(heading?, text)` blocks, then a table (first row = header).
pub fn odt(title: &str, blocks: &[(bool, &str)], table: &[&[&str]]) -> Vec<u8> {
    let mut body = String::new();
    for (heading, text) in blocks {
        if *heading {
            body.push_str(&format!(
                "<text:h text:outline-level=\"1\">{}</text:h>",
                esc(text)
            ));
        } else {
            body.push_str(&format!("<text:p>{}</text:p>", esc(text)));
        }
    }
    if !table.is_empty() {
        body.push_str("<table:table table:name=\"T1\"><table:table-column/>");
        for row in table {
            body.push_str("<table:table-row>");
            for c in *row {
                body.push_str(&format!(
                    "<table:table-cell office:value-type=\"string\"><text:p>{}</text:p></table:table-cell>",
                    esc(c)
                ));
            }
            body.push_str("</table:table-row>");
        }
        body.push_str("</table:table>");
    }
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><office:body><office:text>{body}</office:text></office:body></office:document-content>"#
    );
    let meta = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?><office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:dc="http://purl.org/dc/elements/1.1/"><office:meta><dc:title>{}</dc:title></office:meta></office:document-meta>"#,
        esc(title)
    );
    zip_of(&[
        (
            "mimetype",
            "application/vnd.oasis.opendocument.text".to_string(),
        ),
        ("content.xml", content),
        ("meta.xml", meta),
    ])
}

const CT_HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/>"#;
const RELS_HEAD: &str = r#"<?xml version="1.0" encoding="UTF-8"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#;

/// DOCX paragraphs as `(style, text)`; style `Heading1`, `Heading2`, or `""` for body.
/// `table` rows are appended after the paragraphs.
pub fn docx(paras: &[(&str, &str)], table: &[&[&str]]) -> Vec<u8> {
    let mut body = String::new();
    for (style, text) in paras {
        body.push_str("<w:p>");
        if !style.is_empty() {
            body.push_str(&format!(r#"<w:pPr><w:pStyle w:val="{style}"/></w:pPr>"#));
        }
        body.push_str(&format!(
            r#"<w:r><w:t xml:space="preserve">{}</w:t></w:r></w:p>"#,
            esc(text)
        ));
    }
    if !table.is_empty() {
        body.push_str("<w:tbl>");
        for row in table {
            body.push_str("<w:tr>");
            for cell in *row {
                body.push_str(&format!(
                    "<w:tc><w:p><w:r><w:t>{}</w:t></w:r></w:p></w:tc>",
                    esc(cell)
                ));
            }
            body.push_str("</w:tr>");
        }
        body.push_str("</w:tbl>");
    }
    let document = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:body>{body}<w:sectPr/></w:body></w:document>"#
    );
    zip_of(&[
        (
            "[Content_Types].xml",
            format!(
                r#"{CT_HEAD}<Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/></Types>"#
            ),
        ),
        (
            "_rels/.rels",
            format!(
                r#"{RELS_HEAD}<Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/></Relationships>"#
            ),
        ),
        ("word/document.xml", document),
    ])
}

fn drawing(paras: &[&str]) -> String {
    paras
        .iter()
        .map(|p| format!("<a:p><a:r><a:t>{}</a:t></a:r></a:p>", esc(p)))
        .collect::<String>()
}

/// PPTX slides as `(lines, notes)`. Slide parts are numbered in reverse so the
/// reader has to follow `presentation.xml` for the order.
pub fn pptx(slides: &[(&[&str], Option<&str>)]) -> Vec<u8> {
    let ns = r#"xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:p="http://schemas.openxmlformats.org/presentationml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships""#;
    let n = slides.len();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut ids = String::new();
    let mut prels = String::from(RELS_HEAD);
    let mut ct = String::from(CT_HEAD);
    ct.push_str(r#"<Override PartName="/ppt/presentation.xml" ContentType="application/vnd.openxmlformats-officedocument.presentationml.presentation.main+xml"/>"#);
    for (i, (lines, notes)) in slides.iter().enumerate() {
        let file_no = n - i;
        ids.push_str(&format!(
            r#"<p:sldId id="{}" r:id="rId{}"/>"#,
            256 + i,
            i + 1
        ));
        prels.push_str(&format!(
            r#"<Relationship Id="rId{}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/slide" Target="slides/slide{file_no}.xml"/>"#,
            i + 1
        ));
        entries.push((
            format!("ppt/slides/slide{file_no}.xml"),
            format!(r#"<?xml version="1.0"?><p:sld {ns}><p:cSld><p:spTree><p:sp><p:txBody>{}</p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#, drawing(lines)),
        ));
        if let Some(note) = notes {
            entries.push((
                format!("ppt/slides/_rels/slide{file_no}.xml.rels"),
                format!(r#"{RELS_HEAD}<Relationship Id="rId9" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/notesSlide" Target="../notesSlides/notesSlide{file_no}.xml"/></Relationships>"#),
            ));
            entries.push((
                format!("ppt/notesSlides/notesSlide{file_no}.xml"),
                format!(
                    r#"<?xml version="1.0"?><p:notes {ns}><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:fld type="slidenum"><a:t>{file_no}</a:t></a:fld></a:p>{}</p:txBody></p:sp></p:spTree></p:cSld></p:notes>"#,
                    drawing(&[note])
                ),
            ));
        }
    }
    prels.push_str("</Relationships>");
    ct.push_str("</Types>");
    entries.push(("ppt/presentation.xml".into(), format!(r#"<?xml version="1.0"?><p:presentation {ns}><p:sldIdLst>{ids}</p:sldIdLst></p:presentation>"#)));
    entries.push(("ppt/_rels/presentation.xml.rels".into(), prels));
    entries.push(("[Content_Types].xml".into(), ct));
    let refs: Vec<(&str, String)> = entries
        .iter()
        .map(|(a, b)| (a.as_str(), b.clone()))
        .collect();
    zip_of(&refs)
}

/// XLSX sheets as `(name, rows)`. Numbers are stored as numbers, text as shared strings.
pub fn xlsx(sheets: &[(&str, &[&[&str]])]) -> Vec<u8> {
    let mut shared: Vec<String> = Vec::new();
    let mut entries: Vec<(String, String)> = Vec::new();
    let mut wb_sheets = String::new();
    let mut wrels = String::from(RELS_HEAD);
    for (si, (name, rows)) in sheets.iter().enumerate() {
        let mut data = String::new();
        for (ri, row) in rows.iter().enumerate() {
            data.push_str(&format!(r#"<row r="{}">"#, ri + 1));
            for (ci, v) in row.iter().enumerate() {
                if v.is_empty() {
                    continue;
                }
                let r = format!("{}{}", (b'A' + ci as u8) as char, ri + 1);
                if v.parse::<f64>().is_ok() {
                    data.push_str(&format!(r#"<c r="{r}"><v>{v}</v></c>"#));
                } else {
                    let idx = shared.iter().position(|s| s == v).unwrap_or_else(|| {
                        shared.push(v.to_string());
                        shared.len() - 1
                    });
                    data.push_str(&format!(r#"<c r="{r}" t="s"><v>{idx}</v></c>"#));
                }
            }
            data.push_str("</row>");
        }
        entries.push((
            format!("xl/worksheets/sheet{}.xml", si + 1),
            format!(r#"<?xml version="1.0"?><worksheet xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main"><sheetData>{data}</sheetData></worksheet>"#),
        ));
        wb_sheets.push_str(&format!(
            r#"<sheet name="{}" sheetId="{}" r:id="rId{}"/>"#,
            esc(name),
            si + 1,
            si + 1
        ));
        wrels.push_str(&format!(
            r#"<Relationship Id="rId{}" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet" Target="worksheets/sheet{}.xml"/>"#,
            si + 1,
            si + 1
        ));
    }
    wrels.push_str("</Relationships>");
    let sst: String = shared
        .iter()
        .map(|s| format!("<si><t>{}</t></si>", esc(s)))
        .collect();
    entries.push(("xl/sharedStrings.xml".into(), format!(r#"<?xml version="1.0"?><sst xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main">{sst}</sst>"#)));
    entries.push((
        "xl/workbook.xml".into(),
        format!(r#"<?xml version="1.0"?><workbook xmlns="http://schemas.openxmlformats.org/spreadsheetml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships"><sheets>{wb_sheets}</sheets></workbook>"#),
    ));
    entries.push(("xl/_rels/workbook.xml.rels".into(), wrels));
    entries.push((
        "[Content_Types].xml".into(),
        format!(r#"{CT_HEAD}<Override PartName="/xl/workbook.xml" ContentType="application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml"/></Types>"#),
    ));
    let refs: Vec<(&str, String)> = entries
        .iter()
        .map(|(a, b)| (a.as_str(), b.clone()))
        .collect();
    zip_of(&refs)
}

/// EPUB chapters as `(heading, paragraphs)`.
pub fn epub(title: &str, chapters: &[(&str, &[&str])]) -> Vec<u8> {
    let mut entries: Vec<(String, String)> = vec![
        ("mimetype".into(), "application/epub+zip".into()),
        (
            "META-INF/container.xml".into(),
            r#"<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#.into(),
        ),
    ];
    let mut manifest = String::new();
    let mut spine = String::new();
    for (i, (h, paras)) in chapters.iter().enumerate() {
        let body: String = paras.iter().map(|p| format!("<p>{}</p>", esc(p))).collect();
        entries.push((
            format!("OEBPS/text/ch{}.xhtml", i + 1),
            format!(r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml"><head><title>{0}</title></head><body><h1>{0}</h1>{body}</body></html>"#, esc(h)),
        ));
        manifest.push_str(&format!(
            r#"<item id="c{0}" href="text/ch{0}.xhtml" media-type="application/xhtml+xml"/>"#,
            i + 1
        ));
        spine.push_str(&format!(r#"<itemref idref="c{}"/>"#, i + 1));
    }
    entries.push((
        "OEBPS/content.opf".into(),
        format!(
            r#"<?xml version="1.0"?><package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{}</dc:title></metadata><manifest>{manifest}</manifest><spine>{spine}</spine></package>"#,
            esc(title)
        ),
    ));
    let refs: Vec<(&str, String)> = entries
        .iter()
        .map(|(a, b)| (a.as_str(), b.clone()))
        .collect();
    zip_of(&refs)
}

/// One PDF page: `Some(text)` draws Helvetica text lines, `None` paints a 48x48 gray
/// image and no text, like a scanned page.
pub fn pdf(pages: &[Option<&[&str]>]) -> Vec<u8> {
    let mut objs: Vec<Vec<u8>> = Vec::new();
    // 1: catalog, 2: pages, 3: font; pages follow.
    let n = pages.len();
    let first_page = 4;
    let kids: Vec<String> = (0..n)
        .map(|i| format!("{} 0 R", first_page + i * 3))
        .collect();
    objs.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
    objs.push(format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")).into_bytes());
    objs.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    for (i, page) in pages.iter().enumerate() {
        let page_id = first_page + i * 3;
        let content_id = page_id + 1;
        let extra_id = page_id + 2;
        match page {
            Some(lines) => {
                let mut cs = String::from("BT /F1 12 Tf 72 720 Td 14 TL\n");
                for l in *lines {
                    let e = l
                        .replace('\\', "\\\\")
                        .replace('(', "\\(")
                        .replace(')', "\\)");
                    cs.push_str(&format!("({e}) Tj T*\n"));
                }
                cs.push_str("ET");
                objs.push(
                    format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents {content_id} 0 R >>").into_bytes(),
                );
                objs.push(
                    format!("<< /Length {} >>\nstream\n{cs}\nendstream", cs.len()).into_bytes(),
                );
                objs.push(b"<< >>".to_vec());
            }
            None => {
                let cs = "q 300 0 0 300 100 400 cm /Im1 Do Q";
                objs.push(
                    format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /XObject << /Im1 {extra_id} 0 R >> >> /Contents {content_id} 0 R >>").into_bytes(),
                );
                objs.push(
                    format!("<< /Length {} >>\nstream\n{cs}\nendstream", cs.len()).into_bytes(),
                );
                let (w, h) = (48usize, 48usize);
                let pixels: Vec<u8> = (0..w * h).map(|p| ((p % w) * 5) as u8).collect();
                let mut img = format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n", pixels.len()).into_bytes();
                img.extend_from_slice(&pixels);
                img.extend_from_slice(b"\nendstream");
                objs.push(img);
            }
        }
    }
    let mut out = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// A one-page PDF with Helvetica text placed at `(x, y, size, text)`, y measured from the
/// bottom of a US Letter page, for layout tests that need exact positions.
#[allow(dead_code)]
pub fn pdf_placed(items: &[(f64, f64, f64, &str)]) -> Vec<u8> {
    let mut cs = String::new();
    for (x, y, size, t) in items {
        // Helvetica uses WinAnsiEncoding: escape everything past ASCII as an octal byte.
        let mut e = String::new();
        for c in t.chars() {
            match c {
                '\\' | '(' | ')' => {
                    e.push('\\');
                    e.push(c);
                }
                '\u{2013}' => e.push_str("\\226"),
                '\u{2014}' => e.push_str("\\227"),
                c if (c as u32) < 0x80 => e.push(c),
                c if (c as u32) < 0x100 => e.push_str(&format!("\\{:03o}", c as u32)),
                _ => e.push('?'),
            }
        }
        cs.push_str(&format!("BT /F1 {size} Tf {x} {y} Td ({e}) Tj ET\n"));
    }
    let objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [4 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 3 0 R >> >> /Contents 5 0 R >>".to_vec(),
        format!("<< /Length {} >>\nstream\n{cs}\nendstream", cs.len()).into_bytes(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objs.len() + 1
        )
        .as_bytes(),
    );
    out
}

/// A multipart e-mail: quoted-printable plain text, an HTML alternative and a base64
/// attachment.
pub fn eml() -> String {
    [
        "Received: from mx.example.com by mail.example.org; Mon, 7 Dec 2026 09:00:00 +0000",
        "From: Alice Park <alice@example.com>",
        "To: Bob Lee <bob@example.com>",
        "Cc: =?UTF-8?B?7ZWc6rWt?= <kr@example.com>",
        "Date: Mon, 7 Dec 2026 09:00:00 +0000",
        "Subject: =?UTF-8?Q?Q4_roadmap_=E2=80=93_Atlas?=",
        "MIME-Version: 1.0",
        "Content-Type: multipart/mixed; boundary=\"outer\"",
        "",
        "This is a multi-part message in MIME format.",
        "--outer",
        "Content-Type: multipart/alternative; boundary=\"inner\"",
        "",
        "--inner",
        "Content-Type: text/plain; charset=utf-8",
        "Content-Transfer-Encoding: quoted-printable",
        "",
        "Alice Park leads Project Atlas. The caf=C3=A9 launch is set for Ja=",
        "nuary.",
        "--inner",
        "Content-Type: text/html; charset=utf-8",
        "",
        "<p>HTML version</p>",
        "--inner--",
        "--outer",
        "Content-Type: application/pdf; name=\"plan.pdf\"",
        "Content-Disposition: attachment; filename=\"plan.pdf\"",
        "Content-Transfer-Encoding: base64",
        "",
        "JVBERi0xLjQK",
        "--outer--",
        "",
    ]
    .join("\r\n")
}

/// HWPX paragraphs as `(style, text)` with style `Outline1`/`Outline2` or `""`, then a
/// table; a page header that readers must skip comes first.
pub fn hwpx(title: &str, paras: &[(&str, &str)], table: &[&[&str]]) -> Vec<u8> {
    const NS: &str = r#"xmlns:hp="http://www.hancom.co.kr/hwpml/2011/paragraph" xmlns:hs="http://www.hancom.co.kr/hwpml/2011/section""#;
    let p = |style: u32, inner: &str| {
        format!(
            r#"<hp:p paraPrIDRef="0" styleIDRef="{style}"><hp:run charPrIDRef="0">{inner}</hp:run></hp:p>"#
        )
    };
    let mut body = p(
        0,
        r#"<hp:ctrl><hp:header><hp:subList><hp:p styleIDRef="0"><hp:run><hp:t>Page header</hp:t></hp:run></hp:p></hp:subList></hp:header></hp:ctrl>"#,
    );
    for (style, text) in paras {
        let id = match *style {
            "Outline1" => 1,
            "Outline2" => 2,
            _ => 0,
        };
        let inner = esc(text).replace('\n', "<hp:lineBreak/>");
        body.push_str(&p(id, &format!("<hp:t>{inner}</hp:t>")));
    }
    if !table.is_empty() {
        let mut t = String::from(r#"<hp:tbl rowCnt="1" colCnt="1">"#);
        for (r, row) in table.iter().enumerate() {
            t.push_str("<hp:tr>");
            for (c, cell) in row.iter().enumerate() {
                t.push_str(&format!(
                    r#"<hp:tc><hp:subList>{}</hp:subList><hp:cellAddr colAddr="{c}" rowAddr="{r}"/><hp:cellSpan colSpan="1" rowSpan="1"/></hp:tc>"#,
                    p(0, &format!("<hp:t>{}</hp:t>", esc(cell)))
                ));
            }
            t.push_str("</hp:tr>");
        }
        t.push_str("</hp:tbl>");
        body.push_str(&p(0, &t));
    }
    let style = |id: u32, name: &str, eng: &str| {
        format!(
            r#"<hh:style id="{id}" type="PARA" name="{name}" engName="{eng}" paraPrIDRef="0"/>"#
        )
    };
    zip_of(&[
        ("mimetype", "application/hwp+zip".into()),
        ("version.xml", r#"<?xml version="1.0" encoding="UTF-8"?><hv:HCFVersion xmlns:hv="http://www.hancom.co.kr/hwpml/2011/version" major="5" minor="1"/>"#.into()),
        (
            "Contents/content.hpf",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><opf:package xmlns:opf="http://www.idpf.org/2007/opf/"><opf:metadata><opf:title>{}</opf:title></opf:metadata><opf:manifest><opf:item id="header" href="Contents/header.xml" media-type="application/xml"/><opf:item id="section0" href="Contents/section0.xml" media-type="application/xml"/></opf:manifest><opf:spine><opf:itemref idref="header"/><opf:itemref idref="section0"/></opf:spine></opf:package>"#,
                esc(title)
            ),
        ),
        (
            "Contents/header.xml",
            format!(
                r#"<?xml version="1.0" encoding="UTF-8"?><hh:head xmlns:hh="http://www.hancom.co.kr/hwpml/2011/head"><hh:refList><hh:styles>{}{}{}</hh:styles></hh:refList></hh:head>"#,
                style(0, "바탕글", "Normal"),
                style(1, "개요 1", "Outline 1"),
                style(2, "개요 2", "Outline 2")
            ),
        ),
        ("Contents/section0.xml", format!(r#"<?xml version="1.0" encoding="UTF-8"?><hs:sec {NS}>{body}</hs:sec>"#)),
    ])
}

/// One HWP 5.0 record: tag (10 bits), level (10 bits), size (12 bits, or 0xFFF + u32).
fn hwp_record(out: &mut Vec<u8>, tag: u16, level: u16, body: &[u8]) {
    let small = body.len() < 0xFFF;
    let size = if small { body.len() as u32 } else { 0xFFF };
    out.extend_from_slice(&(tag as u32 | (level as u32) << 10 | size << 20).to_le_bytes());
    if !small {
        out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    }
    out.extend_from_slice(body);
}

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(|u| u.to_le_bytes()).collect()
}

/// `PARA_TEXT`: tabs become 8-unit inline controls and the paragraph ends with 13.
fn hwp_text(s: &str) -> Vec<u8> {
    let mut out = Vec::new();
    for c in s.chars() {
        if c == '\t' {
            out.extend_from_slice(&9u16.to_le_bytes());
            out.extend_from_slice(&[0u8; 12]);
            out.extend_from_slice(&9u16.to_le_bytes());
        } else {
            out.extend(utf16(&c.to_string()));
        }
    }
    out.extend_from_slice(&13u16.to_le_bytes());
    out
}

fn hwp_para(out: &mut Vec<u8>, level: u16, style: u8, text: &[u8]) {
    let mut h = Vec::new();
    h.extend_from_slice(&((text.len() / 2) as u32).to_le_bytes());
    h.extend_from_slice(&0u32.to_le_bytes());
    h.extend_from_slice(&0u16.to_le_bytes()); // para shape
    h.push(style);
    h.extend_from_slice(&[0u8; 11]);
    hwp_record(out, 0x10 + 50, level, &h);
    hwp_record(out, 0x10 + 51, level + 1, text);
}

/// An extended control char (`ch`) plus a `CTRL_HEADER` with a 4-char id, at `level`.
fn hwp_ctrl_para(out: &mut Vec<u8>, level: u16, ch: u16, id: &[u8; 4]) {
    let mut text = ch.to_le_bytes().to_vec();
    text.extend_from_slice(&[0u8; 12]);
    text.extend_from_slice(&ch.to_le_bytes());
    text.extend_from_slice(&13u16.to_le_bytes());
    hwp_para(out, level, 0, &text);
    let idv = (id[0] as u32) << 24 | (id[1] as u32) << 16 | (id[2] as u32) << 8 | id[3] as u32;
    hwp_record(out, 0x10 + 55, level + 1, &idv.to_le_bytes());
}

/// A minimal version-3 compound file (512-byte sectors). Streams under 4 KiB go to the
/// mini stream, larger ones to regular sectors, so readers exercise both paths.
pub fn cfb(streams: &[(&str, Vec<u8>)]) -> Vec<u8> {
    const END: u32 = 0xFFFF_FFFE;
    const FREE: u32 = 0xFFFF_FFFF;
    const FATSECT: u32 = 0xFFFF_FFFD;
    // Directory: root, then storages and streams with siblings chained to the right.
    struct E {
        name: String,
        kind: u8,
        child: u32,
        right: u32,
        start: u32,
        size: u32,
    }
    let mut dir = vec![E {
        name: "Root Entry".into(),
        kind: 5,
        child: FREE,
        right: FREE,
        start: END,
        size: 0,
    }];
    let mut last_child: std::collections::HashMap<usize, usize> = std::collections::HashMap::new();
    let mut storages: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
    let mut link = |dir: &mut Vec<E>, parent: usize, e: E| -> usize {
        let id = dir.len();
        dir.push(e);
        match last_child.insert(parent, id) {
            Some(prev) => dir[prev].right = id as u32,
            None => dir[parent].child = id as u32,
        }
        id
    };
    let mut stream_ids = Vec::new();
    for (path, _) in streams {
        let mut parent = 0;
        let parts: Vec<&str> = path.split('/').collect();
        for (i, part) in parts.iter().enumerate() {
            if i + 1 == parts.len() {
                stream_ids.push(link(
                    &mut dir,
                    parent,
                    E {
                        name: part.to_string(),
                        kind: 2,
                        child: FREE,
                        right: FREE,
                        start: END,
                        size: 0,
                    },
                ));
            } else {
                let key = parts[..=i].join("/");
                parent = match storages.get(&key) {
                    Some(&id) => id,
                    None => {
                        let id = link(
                            &mut dir,
                            parent,
                            E {
                                name: part.to_string(),
                                kind: 1,
                                child: FREE,
                                right: FREE,
                                start: END,
                                size: 0,
                            },
                        );
                        storages.insert(key, id);
                        id
                    }
                };
            }
        }
    }
    let mut sectors: Vec<Vec<u8>> = Vec::new();
    let mut fat: Vec<u32> = Vec::new();
    let alloc = |sectors: &mut Vec<Vec<u8>>, fat: &mut Vec<u32>, data: &[u8]| -> u32 {
        if data.is_empty() {
            return END;
        }
        let first = sectors.len() as u32;
        let n = data.len().div_ceil(512);
        for (i, chunk) in data.chunks(512).enumerate() {
            let mut s = chunk.to_vec();
            s.resize(512, 0);
            sectors.push(s);
            fat.push(if i + 1 == n {
                END
            } else {
                first + i as u32 + 1
            });
        }
        first
    };
    let mut mini = Vec::new();
    let mut minifat: Vec<u32> = Vec::new();
    for ((_, data), &id) in streams.iter().zip(&stream_ids) {
        dir[id].size = data.len() as u32;
        if data.len() < 4096 {
            let first = (mini.len() / 64) as u32;
            let n = data.len().div_ceil(64).max(1);
            for i in 0..n {
                minifat.push(if i + 1 == n {
                    END
                } else {
                    first + i as u32 + 1
                });
            }
            mini.extend_from_slice(data);
            mini.resize((first as usize + n) * 64, 0);
            dir[id].start = if data.is_empty() { END } else { first };
        } else {
            dir[id].start = alloc(&mut sectors, &mut fat, data);
        }
    }
    dir[0].start = alloc(&mut sectors, &mut fat, &mini);
    dir[0].size = mini.len() as u32;
    let minifat_bytes: Vec<u8> = minifat.iter().flat_map(|v| v.to_le_bytes()).collect();
    let first_minifat = alloc(&mut sectors, &mut fat, &minifat_bytes);
    let n_minifat = minifat_bytes.len().div_ceil(512) as u32;
    let mut dir_bytes = Vec::new();
    for e in &dir {
        let mut b = vec![0u8; 128];
        let name = utf16(&e.name);
        b[..name.len()].copy_from_slice(&name);
        b[64..66].copy_from_slice(&((name.len() + 2) as u16).to_le_bytes());
        b[66] = e.kind;
        b[67] = 1; // black
        b[68..72].copy_from_slice(&FREE.to_le_bytes());
        b[72..76].copy_from_slice(&e.right.to_le_bytes());
        b[76..80].copy_from_slice(&e.child.to_le_bytes());
        b[116..120].copy_from_slice(&e.start.to_le_bytes());
        b[120..124].copy_from_slice(&e.size.to_le_bytes());
        dir_bytes.extend(b);
    }
    let first_dir = alloc(&mut sectors, &mut fat, &dir_bytes);
    // FAT sectors go last; one FAT sector covers 128 sectors.
    let mut n_fat = 1;
    while (sectors.len() + n_fat) > n_fat * 128 {
        n_fat += 1;
    }
    let fat_start = sectors.len() as u32;
    fat.extend(std::iter::repeat_n(FATSECT, n_fat));
    fat.resize(n_fat * 128, FREE);
    for c in fat.chunks(128) {
        sectors.push(c.iter().flat_map(|v| v.to_le_bytes()).collect());
    }
    let mut h = vec![0u8; 512];
    h[..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
    h[0x18..0x1A].copy_from_slice(&0x3Eu16.to_le_bytes());
    h[0x1A..0x1C].copy_from_slice(&3u16.to_le_bytes());
    h[0x1C..0x1E].copy_from_slice(&0xFFFEu16.to_le_bytes());
    h[0x1E..0x20].copy_from_slice(&9u16.to_le_bytes());
    h[0x20..0x22].copy_from_slice(&6u16.to_le_bytes());
    h[0x2C..0x30].copy_from_slice(&(n_fat as u32).to_le_bytes());
    h[0x30..0x34].copy_from_slice(&first_dir.to_le_bytes());
    h[0x38..0x3C].copy_from_slice(&4096u32.to_le_bytes());
    h[0x3C..0x40].copy_from_slice(&first_minifat.to_le_bytes());
    h[0x40..0x44].copy_from_slice(&n_minifat.to_le_bytes());
    h[0x44..0x48].copy_from_slice(&END.to_le_bytes());
    for i in 0..109 {
        let v = if i < n_fat {
            fat_start + i as u32
        } else {
            FREE
        };
        h[0x4C + i * 4..0x50 + i * 4].copy_from_slice(&v.to_le_bytes());
    }
    let mut out = h;
    for s in sectors {
        out.extend(s);
    }
    out
}

/// HWP 5.0 options for [`hwp5`].
#[derive(Clone, Copy, Default)]
pub struct HwpOpts {
    pub compressed: bool,
    pub password: bool,
    /// Pads the section with filler paragraphs so it exceeds the 4 KiB mini-stream cutoff.
    pub large: bool,
}

/// An HWP 5.0 file: paragraphs as `(style, text)` (`Outline1`, `Outline2` or `""`), a
/// page header that readers must skip, then a table.
pub fn hwp5(paras: &[(&str, &str)], table: &[&[&str]], opts: HwpOpts) -> Vec<u8> {
    let mut header = b"HWP Document File".to_vec();
    header.resize(32, 0);
    header.extend_from_slice(&0x0501_0000u32.to_le_bytes());
    let flags = opts.compressed as u32 | (opts.password as u32) << 1;
    header.extend_from_slice(&flags.to_le_bytes());
    header.resize(256, 0);

    let mut doc_info = Vec::new();
    for (name, eng) in [
        ("바탕글", "Normal"),
        ("개요 1", "Outline 1"),
        ("개요 2", "Outline 2"),
    ] {
        let mut b = Vec::new();
        for s in [name, eng] {
            b.extend_from_slice(&(s.encode_utf16().count() as u16).to_le_bytes());
            b.extend(utf16(s));
        }
        b.extend_from_slice(&[0u8; 10]);
        hwp_record(&mut doc_info, 0x10 + 10, 0, &b);
    }

    let mut sec = Vec::new();
    hwp_ctrl_para(&mut sec, 0, 16, b"head");
    hwp_record(&mut sec, 0x10 + 56, 2, &[0u8; 8]);
    hwp_para(&mut sec, 2, 0, &hwp_text("Page header"));
    for (style, text) in paras {
        let id = match *style {
            "Outline1" => 1,
            "Outline2" => 2,
            _ => 0,
        };
        hwp_para(&mut sec, 0, id, &hwp_text(text));
    }
    if !table.is_empty() {
        hwp_ctrl_para(&mut sec, 0, 11, b"tbl ");
        hwp_record(&mut sec, 0x10 + 61, 2, &[0u8; 18]);
        for (r, row) in table.iter().enumerate() {
            for (c, cell) in row.iter().enumerate() {
                let mut lh = Vec::new();
                lh.extend_from_slice(&1u16.to_le_bytes());
                lh.extend_from_slice(&[0u8; 6]);
                lh.extend_from_slice(&(c as u16).to_le_bytes());
                lh.extend_from_slice(&(r as u16).to_le_bytes());
                lh.extend_from_slice(&[1, 0, 1, 0]);
                lh.extend_from_slice(&[0u8; 20]);
                hwp_record(&mut sec, 0x10 + 56, 2, &lh);
                hwp_para(&mut sec, 2, 0, &hwp_text(cell));
            }
        }
    }
    if opts.large {
        for i in 0..80 {
            hwp_para(
                &mut sec,
                0,
                0,
                &hwp_text(&format!(
                    "Filler paragraph number {i} keeps the section large."
                )),
            );
        }
    }
    let pack = |b: Vec<u8>| {
        if opts.compressed {
            let mut e =
                flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
            e.write_all(&b).unwrap();
            e.finish().unwrap()
        } else {
            b
        }
    };
    cfb(&[
        ("FileHeader", header),
        ("DocInfo", pack(doc_info)),
        ("BodyText/Section0", pack(sec)),
    ])
}

/// An OpenDocument spreadsheet (`.ods`) with named sheets of string/date/number rows.
pub fn ods(title: &str, sheets: &[(&str, &[&[&str]])]) -> Vec<u8> {
    let mut tables = String::new();
    for (name, rows) in sheets {
        tables.push_str(&format!(r#"<table:table table:name="{}">"#, esc(name)));
        for row in *rows {
            tables.push_str("<table:table-row>");
            for cell in *row {
                if cell.is_empty() {
                    tables.push_str("<table:table-cell/>");
                } else {
                    tables.push_str(&format!(
                        r#"<table:table-cell office:value-type="string"><text:p>{}</text:p></table:table-cell>"#,
                        esc(cell)
                    ));
                }
            }
            tables.push_str("</table:table-row>");
        }
        tables.push_str("</table:table>");
    }
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
 xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
<office:body><office:spreadsheet>{tables}</office:spreadsheet></office:body>
</office:document-content>"#
    );
    let meta = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:dc="http://purl.org/dc/elements/1.1/">
<office:meta><dc:title>{}</dc:title></office:meta></office:document-meta>"#,
        esc(title)
    );
    zip_of(&[
        (
            "mimetype",
            "application/vnd.oasis.opendocument.spreadsheet".into(),
        ),
        ("meta.xml", meta),
        ("content.xml", content),
    ])
}

/// An OpenDocument presentation (`.odp`) with slides (`(paragraphs, table_rows, notes)`).
#[allow(clippy::type_complexity)]
pub fn odp(title: &str, slides: &[(&[&str], &[&[&str]], Option<&str>)]) -> Vec<u8> {
    let mut pages = String::new();
    for (i, (paras, table, notes)) in slides.iter().enumerate() {
        pages.push_str(&format!(r#"<draw:page draw:name="page{}">"#, i + 1));
        if !paras.is_empty() {
            pages.push_str("<draw:frame><draw:text-box>");
            for p in *paras {
                pages.push_str(&format!("<text:p>{}</text:p>", esc(p)));
            }
            pages.push_str("</draw:text-box></draw:frame>");
        }
        if !table.is_empty() {
            pages.push_str("<draw:frame><table:table>");
            for row in *table {
                pages.push_str("<table:table-row>");
                for c in *row {
                    pages.push_str(&format!(
                        "<table:table-cell><text:p>{}</text:p></table:table-cell>",
                        esc(c)
                    ));
                }
                pages.push_str("</table:table-row>");
            }
            pages.push_str("</table:table></draw:frame>");
        }
        if let Some(n) = notes {
            pages.push_str(&format!(
                "<presentation:notes><draw:frame><draw:text-box><text:p>{}</text:p></draw:text-box></draw:frame></presentation:notes>",
                esc(n)
            ));
        }
        pages.push_str("</draw:page>");
    }
    let content = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0"
 xmlns:presentation="urn:oasis:names:tc:opendocument:xmlns:presentation:1.0"
 xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"
 xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0">
<office:body><office:presentation>{pages}</office:presentation></office:body>
</office:document-content>"#
    );
    let meta = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<office:document-meta xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0"
 xmlns:dc="http://purl.org/dc/elements/1.1/">
<office:meta><dc:title>{}</dc:title></office:meta></office:document-meta>"#,
        esc(title)
    );
    zip_of(&[
        (
            "mimetype",
            "application/vnd.oasis.opendocument.presentation".into(),
        ),
        ("meta.xml", meta),
        ("content.xml", content),
    ])
}

/// Builds a POSIX ustar TAR archive in memory.
pub fn tar_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let mut out = Vec::new();
    for (name, data) in files {
        let mut hdr = [0u8; 512];
        let nb = name.as_bytes();
        hdr[..nb.len().min(100)].copy_from_slice(&nb[..nb.len().min(100)]);
        hdr[100..107].copy_from_slice(b"0000644");
        hdr[108..115].copy_from_slice(b"0000000");
        hdr[116..123].copy_from_slice(b"0000000");
        let sz = format!("{:011o}", data.len());
        hdr[124..135].copy_from_slice(sz.as_bytes());
        hdr[136..147].copy_from_slice(b"00000000000");
        hdr[148..156].copy_from_slice(b"        ");
        hdr[156] = b'0';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let csum: u32 = hdr.iter().map(|&b| b as u32).sum();
        let cs = format!("{:06o}\0 ", csum);
        hdr[148..156].copy_from_slice(cs.as_bytes());
        out.extend_from_slice(&hdr);
        out.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            out.resize(out.len() + (512 - rem), 0);
        }
    }
    out.resize(out.len() + 1024, 0);
    out
}

/// Builds a gzip-compressed TAR archive (`.tar.gz` / `.tgz`) in memory.
pub fn tar_gz_bytes(files: &[(&str, &[u8])]) -> Vec<u8> {
    let raw = tar_bytes(files);
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(&raw).unwrap();
    enc.finish().unwrap()
}

// ---------------------------------------------------------------------------------
// Legacy (97-2003) Office binaries: Word .doc, Excel .xls, PowerPoint .ppt, Outlook .msg
// ---------------------------------------------------------------------------------

/// Options for [`doc`].
#[derive(Clone, Copy, Default)]
pub struct DocOpts {
    /// Stores the first paragraph as a "compressed" Windows-1252 piece and the rest
    /// as UTF-16, so readers handle both piece kinds in one file.
    pub compressed: bool,
    /// Sets `fEncrypted` in the FIB.
    pub encrypted: bool,
}

/// A Word 97 `.doc`: a FIB, a `1Table` stream with a piece table, and `paras` then
/// `table` (cells closed by `\x07`, rows by a second `\x07`) as text. No paragraph
/// properties are written, so table rows are found from the cell marks alone. Text
/// may hold field codes (`\x13code\x14result\x15`).
pub fn doc(paras: &[&str], table: &[&[&str]], opts: DocOpts) -> Vec<u8> {
    let mut text = String::new();
    for p in paras {
        text.push_str(p);
        text.push('\r');
    }
    for row in table {
        for c in *row {
            text.push_str(c);
            text.push('\x07');
        }
        text.push('\x07');
    }
    text.push('\r');
    let chars: Vec<char> = text.chars().collect();
    let split = if opts.compressed {
        chars.iter().position(|&c| c == '\r').map_or(0, |i| i + 1)
    } else {
        0
    };
    let mut wd = vec![0u8; 1024];
    // FibBase.
    wd[0..2].copy_from_slice(&0xA5ECu16.to_le_bytes());
    wd[2..4].copy_from_slice(&0x00C1u16.to_le_bytes());
    let flags: u16 = 0x0200 | if opts.encrypted { 0x0100 } else { 0 };
    wd[0x0A..0x0C].copy_from_slice(&flags.to_le_bytes());
    // csw = 14, cslw = 22, cbRgFcLcb = 93.
    let mut at = 32;
    wd[at..at + 2].copy_from_slice(&14u16.to_le_bytes());
    at += 2 + 28;
    wd[at..at + 2].copy_from_slice(&22u16.to_le_bytes());
    let rglw = at + 2;
    let ccp = chars.iter().map(|c| c.len_utf16()).sum::<usize>() as u32;
    wd[rglw + 12..rglw + 16].copy_from_slice(&ccp.to_le_bytes());
    at = rglw + 88;
    wd[at..at + 2].copy_from_slice(&93u16.to_le_bytes());
    let rg = at + 2;

    // Text pieces.
    let mut pieces: Vec<(u32, u32, u32)> = Vec::new(); // (cp, cp_end, fc raw)
    let mut cp = 0u32;
    if split > 0 {
        let fc = wd.len() as u32;
        for &c in &chars[..split] {
            let b = match c {
                '\u{201c}' => 0x93,
                '\u{201d}' => 0x94,
                '\u{2013}' => 0x96,
                c if (c as u32) < 0x100 => c as u8,
                c => panic!("{c:?} does not fit a compressed piece"),
            };
            wd.push(b);
        }
        pieces.push((0, split as u32, (fc * 2) | 0x4000_0000));
        cp = split as u32;
    }
    let fc = wd.len() as u32;
    let rest: String = chars[split..].iter().collect();
    let units: Vec<u16> = rest.encode_utf16().collect();
    for u in &units {
        wd.extend_from_slice(&u.to_le_bytes());
    }
    pieces.push((cp, cp + units.len() as u32, fc));

    let mut plc = Vec::new();
    for (cp, _, _) in &pieces {
        plc.extend_from_slice(&cp.to_le_bytes());
    }
    plc.extend_from_slice(&pieces.last().unwrap().1.to_le_bytes());
    for (_, _, fc) in &pieces {
        plc.extend_from_slice(&0u16.to_le_bytes());
        plc.extend_from_slice(&fc.to_le_bytes());
        plc.extend_from_slice(&0u16.to_le_bytes());
    }
    let mut table_stream = vec![0x02];
    table_stream.extend_from_slice(&(plc.len() as u32).to_le_bytes());
    table_stream.extend_from_slice(&plc);
    // fcClx = 0, lcbClx = whole table stream (pair 33).
    let clx = rg + 33 * 8;
    wd[clx..clx + 4].copy_from_slice(&0u32.to_le_bytes());
    wd[clx + 4..clx + 8].copy_from_slice(&(table_stream.len() as u32).to_le_bytes());
    cfb(&[("WordDocument", wd), ("1Table", table_stream)])
}

/// One BIFF record.
pub fn biff(ty: u16, data: &[u8]) -> Vec<u8> {
    let mut out = ty.to_le_bytes().to_vec();
    out.extend_from_slice(&(data.len() as u16).to_le_bytes());
    out.extend_from_slice(data);
    out
}

fn biff_cell_head(rw: u16, col: u16, xf: u16) -> Vec<u8> {
    [rw, col, xf].iter().flat_map(|v| v.to_le_bytes()).collect()
}

/// BIFF8 `XLUnicodeString` with a 2-byte count (UTF-16 when any char is past Latin-1).
fn biff8_str(s: &str, count_bytes: usize) -> Vec<u8> {
    let wide = s.chars().any(|c| c as u32 > 0xFF);
    let n = if wide {
        s.encode_utf16().count()
    } else {
        s.chars().count()
    };
    let mut out = if count_bytes == 1 {
        vec![n as u8]
    } else {
        (n as u16).to_le_bytes().to_vec()
    };
    out.push(wide as u8);
    if wide {
        out.extend(utf16(s));
    } else {
        out.extend(s.chars().map(|c| c as u8));
    }
    out
}

pub fn xls_labelsst(rw: u16, col: u16, xf: u16, isst: u32) -> Vec<u8> {
    let mut d = biff_cell_head(rw, col, xf);
    d.extend_from_slice(&isst.to_le_bytes());
    biff(0x00FD, &d)
}

/// LABEL: a BIFF8 string, or (with `raw`) BIFF5 code page bytes.
pub fn xls_label(rw: u16, col: u16, s: &str, raw: Option<&[u8]>) -> Vec<u8> {
    let mut d = biff_cell_head(rw, col, 0);
    match raw {
        Some(b) => {
            d.extend_from_slice(&(b.len() as u16).to_le_bytes());
            d.extend_from_slice(b);
        }
        None => d.extend(biff8_str(s, 2)),
    }
    biff(0x0204, &d)
}

pub fn xls_number(rw: u16, col: u16, xf: u16, v: f64) -> Vec<u8> {
    let mut d = biff_cell_head(rw, col, xf);
    d.extend_from_slice(&v.to_le_bytes());
    biff(0x0203, &d)
}

pub fn xls_rk(rw: u16, col: u16, xf: u16, rk: u32) -> Vec<u8> {
    let mut d = biff_cell_head(rw, col, xf);
    d.extend_from_slice(&rk.to_le_bytes());
    biff(0x027E, &d)
}

pub fn xls_mulrk(rw: u16, first: u16, cells: &[(u16, u32)]) -> Vec<u8> {
    let mut d = [rw, first]
        .iter()
        .flat_map(|v| v.to_le_bytes())
        .collect::<Vec<_>>();
    for (xf, rk) in cells {
        d.extend_from_slice(&xf.to_le_bytes());
        d.extend_from_slice(&rk.to_le_bytes());
    }
    d.extend_from_slice(&(first + cells.len() as u16 - 1).to_le_bytes());
    biff(0x00BD, &d)
}

pub fn xls_boolerr(rw: u16, col: u16, v: u8, is_error: bool) -> Vec<u8> {
    let mut d = biff_cell_head(rw, col, 0);
    d.push(v);
    d.push(is_error as u8);
    biff(0x0205, &d)
}

/// FORMULA with a cached number, or (with `text`) a cached string in a STRING record.
pub fn xls_formula(rw: u16, col: u16, xf: u16, v: f64, text: Option<&str>) -> Vec<u8> {
    let mut d = biff_cell_head(rw, col, xf);
    match text {
        Some(_) => d.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0xFF, 0xFF]),
        None => d.extend_from_slice(&v.to_le_bytes()),
    }
    d.extend_from_slice(&[0u8; 6]); // grbit, chn
    d.extend_from_slice(&3u16.to_le_bytes()); // formula: ptgInt 1
    d.extend_from_slice(&[0x1E, 1, 0]);
    let mut out = biff(0x0006, &d);
    if let Some(t) = text {
        out.extend(biff(0x0207, &biff8_str(t, 2)));
    }
    out
}

/// A BIFF8 or BIFF5 workbook, built record by record.
#[derive(Default)]
pub struct XlsBook {
    /// Writes Excel 5/95 (BIFF5) records in a `Book` stream instead of BIFF8 `Workbook`.
    pub biff5: bool,
    pub codepage: Option<u16>,
    pub date1904: bool,
    pub filepass: bool,
    /// Shared strings; empty writes no SST.
    pub sst: Vec<String>,
    /// Largest SST or CONTINUE payload, so strings split across CONTINUE records.
    pub sst_limit: usize,
    /// Custom number formats `(id, code)`.
    pub formats: Vec<(u16, String)>,
    /// Number format of each XF (cell style), by index.
    pub xf_fmts: Vec<u16>,
    /// `(name, raw BIFF5 name bytes, cell records)`.
    pub sheets: Vec<(String, Option<Vec<u8>>, Vec<u8>)>,
    /// Indexes of `sheets` written as chart sheets (BOUNDSHEET type 2).
    pub chart_sheets: Vec<usize>,
}

/// SST and CONTINUE records, splitting payloads at `limit` bytes the way Excel does:
/// a string's characters may break across records (the next one restarts with a
/// flags byte), its count and flags never do.
fn sst_records(strings: &[String], limit: usize) -> Vec<u8> {
    let mut chunks: Vec<Vec<u8>> = vec![Vec::new()];
    let n = strings.len() as u32;
    chunks[0].extend_from_slice(&n.to_le_bytes());
    chunks[0].extend_from_slice(&n.to_le_bytes());
    for s in strings {
        let wide = s.chars().any(|c| c as u32 > 0xFF);
        let units: Vec<u16> = s.encode_utf16().collect();
        if chunks.last().unwrap().len() + 3 > limit {
            chunks.push(Vec::new());
        }
        let c = chunks.last_mut().unwrap();
        c.extend_from_slice(&(units.len() as u16).to_le_bytes());
        c.push(wide as u8);
        let w = if wide { 2 } else { 1 };
        for u in units {
            if chunks.last().unwrap().len() + w > limit {
                chunks.push(vec![wide as u8]);
            }
            let c = chunks.last_mut().unwrap();
            if wide {
                c.extend_from_slice(&u.to_le_bytes());
            } else {
                c.push(u as u8);
            }
        }
    }
    let mut out = Vec::new();
    for (i, c) in chunks.iter().enumerate() {
        out.extend(biff(if i == 0 { 0x00FC } else { 0x003C }, c));
    }
    out
}

pub fn xls_book(b: &XlsBook) -> Vec<u8> {
    let vers: u16 = if b.biff5 { 0x0500 } else { 0x0600 };
    let bof = |dt: u16| {
        let mut d = vers.to_le_bytes().to_vec();
        d.extend_from_slice(&dt.to_le_bytes());
        d.extend_from_slice(&[0u8; 12]);
        biff(0x0809, &d)
    };
    let mut head = bof(0x0005);
    if b.filepass {
        head.extend(biff(0x002F, &[1, 0, 1, 0, 1, 0]));
    }
    if let Some(cp) = b.codepage {
        head.extend(biff(0x0042, &cp.to_le_bytes()));
    }
    if b.date1904 {
        head.extend(biff(0x0022, &1u16.to_le_bytes()));
    }
    for (id, code) in &b.formats {
        let mut d = id.to_le_bytes().to_vec();
        if b.biff5 {
            d.push(code.len() as u8);
            d.extend_from_slice(code.as_bytes());
        } else {
            d.extend(biff8_str(code, 2));
        }
        head.extend(biff(0x041E, &d));
    }
    for ifmt in &b.xf_fmts {
        let mut d = vec![0u8; 20];
        d[2..4].copy_from_slice(&ifmt.to_le_bytes());
        head.extend(biff(0x00E0, &d));
    }
    let names: Vec<Vec<u8>> = b
        .sheets
        .iter()
        .map(|(name, raw, _)| match raw {
            Some(r) => {
                let mut v = vec![r.len() as u8];
                v.extend_from_slice(r);
                v
            }
            None if b.biff5 => {
                let mut v = vec![name.len() as u8];
                v.extend_from_slice(name.as_bytes());
                v
            }
            None => biff8_str(name, 1),
        })
        .collect();
    let mut tail = Vec::new();
    if !b.sst.is_empty() {
        tail.extend(sst_records(&b.sst, b.sst_limit.max(16)));
    }
    tail.extend(biff(0x000A, &[]));
    let bs_len: usize = names.iter().map(|n| 4 + 6 + n.len()).sum();
    let mut pos = head.len() + bs_len + tail.len();
    let mut globals = head;
    let mut subs = Vec::new();
    for (i, ((_, _, cells), name)) in b.sheets.iter().zip(&names).enumerate() {
        let chart = b.chart_sheets.contains(&i);
        let mut d = (pos as u32).to_le_bytes().to_vec();
        d.extend_from_slice(&[0, if chart { 2 } else { 0 }]);
        d.extend_from_slice(name);
        globals.extend(biff(0x0085, &d));
        let mut sub = bof(if chart { 0x0020 } else { 0x0010 });
        sub.extend_from_slice(cells);
        sub.extend(biff(0x000A, &[]));
        pos += sub.len();
        subs.extend(sub);
    }
    globals.extend(tail);
    globals.extend(subs);
    cfb(&[(if b.biff5 { "Book" } else { "Workbook" }, globals)])
}

/// A BIFF8 workbook of plain sheets: numbers as NUMBER cells, other text through the SST.
pub fn xls(sheets: &[(&str, &[&[&str]])]) -> Vec<u8> {
    let mut book = XlsBook {
        codepage: Some(1200),
        xf_fmts: vec![0],
        sst_limit: 8224,
        ..XlsBook::default()
    };
    for (name, rows) in sheets {
        let mut cells = Vec::new();
        for (r, row) in rows.iter().enumerate() {
            for (c, v) in row.iter().enumerate() {
                if v.is_empty() {
                    continue;
                }
                if let Ok(n) = v.parse::<f64>() {
                    cells.extend(xls_number(r as u16, c as u16, 0, n));
                } else {
                    let i = match book.sst.iter().position(|s| s == v) {
                        Some(i) => i,
                        None => {
                            book.sst.push(v.to_string());
                            book.sst.len() - 1
                        }
                    };
                    cells.extend(xls_labelsst(r as u16, c as u16, 0, i as u32));
                }
            }
        }
        book.sheets.push((name.to_string(), None, cells));
    }
    xls_book(&book)
}

fn ppt_rec(container: bool, instance: u16, ty: u16, body: &[u8]) -> Vec<u8> {
    let vi: u16 = (instance << 4) | if container { 0xF } else { 0 };
    let mut out = vi.to_le_bytes().to_vec();
    out.extend_from_slice(&ty.to_le_bytes());
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(body);
    out
}

/// TextHeaderAtom plus a TextCharsAtom (UTF-16) or TextBytesAtom (Latin-1); lines in
/// `text` are joined with `\r` as PowerPoint stores paragraphs.
fn ppt_text(kind: u32, text: &str, bytes: bool) -> Vec<u8> {
    let mut out = ppt_rec(false, 0, 0x0F9F, &kind.to_le_bytes());
    let t = text.replace('\n', "\r");
    if bytes {
        out.extend(ppt_rec(
            false,
            0,
            0x0FA8,
            &t.chars().map(|c| c as u8).collect::<Vec<_>>(),
        ));
    } else {
        out.extend(ppt_rec(false, 0, 0x0FA0, &utf16(&t)));
    }
    out
}

/// A drawing holding one text box: PPDrawing > DgContainer > SpContainer > ClientTextbox.
fn ppt_drawing(text: Option<&str>) -> Vec<u8> {
    let tb = text
        .map(|t| ppt_rec(true, 0, 0xF00D, &ppt_text(4, t, false)))
        .unwrap_or_default();
    let sp = ppt_rec(true, 0, 0xF004, &tb);
    let dg = ppt_rec(true, 0, 0xF002, &sp);
    ppt_rec(true, 0, 0x040C, &dg)
}

/// Options for [`ppt`].
#[derive(Clone, Copy, Default)]
pub struct PptOpts {
    /// Marks the file encrypted (header token and a CryptSession10Container).
    pub encrypted: bool,
    /// Stores slide text as TextBytesAtom (Latin-1) instead of TextCharsAtom.
    pub bytes_atoms: bool,
    /// Leaves out `Current User`, so readers fall back to scanning records.
    pub no_current_user: bool,
}

/// A PowerPoint 97 `.ppt`. Each slide is `(placeholder texts, text box, notes)`;
/// placeholder text goes in the SlideListWithText, the text box in the slide's own
/// drawing, notes in a NotesContainer. Slide containers are written in reverse order,
/// so only the persist directory puts them right.
pub fn ppt(slides: &[(&[&str], Option<&str>, Option<&str>)], opts: PptOpts) -> Vec<u8> {
    let n = slides.len() as u32;
    // Persist ids: 1 document, 2..=n+1 slides, then one per notes page.
    let slide_id = |i: u32| 256 + i;
    let notes_id = |i: u32| 512 + i;
    let mut notes_persist: Vec<Option<u32>> = Vec::new();
    let mut next = n + 2;
    for s in slides {
        notes_persist.push(s.2.map(|_| {
            next += 1;
            next - 1
        }));
    }
    let persist_atom = |pid: u32, sid: u32| {
        let mut b = pid.to_le_bytes().to_vec();
        b.extend_from_slice(&[0u8; 8]);
        b.extend_from_slice(&sid.to_le_bytes());
        b.extend_from_slice(&[0u8; 4]);
        ppt_rec(false, 0, 0x03F3, &b)
    };
    let mut list = Vec::new();
    for (i, (texts, _, _)) in slides.iter().enumerate() {
        list.extend(persist_atom(i as u32 + 2, slide_id(i as u32)));
        for (k, t) in texts.iter().enumerate() {
            list.extend(ppt_text(if k == 0 { 0 } else { 1 }, t, opts.bytes_atoms));
        }
    }
    let mut notes_list = Vec::new();
    for (i, p) in notes_persist.iter().enumerate() {
        if let Some(p) = p {
            notes_list.extend(persist_atom(*p, notes_id(i as u32)));
        }
    }
    let mut docbody = ppt_rec(false, 0, 0x03E9, &[0u8; 40]);
    docbody.extend(ppt_rec(true, 0, 0x0FF0, &list));
    if !notes_list.is_empty() {
        docbody.extend(ppt_rec(true, 2, 0x0FF0, &notes_list));
    }
    let mut stream = Vec::new();
    let mut offsets: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();
    if opts.encrypted {
        stream.extend(ppt_rec(true, 0, 0x2F14, &[0u8; 16]));
    }
    offsets.insert(1, stream.len() as u32);
    stream.extend(ppt_rec(true, 0, 0x03E8, &docbody));
    for (i, (_, textbox, _)) in slides.iter().enumerate().rev() {
        let mut atom = vec![0u8; 24];
        if notes_persist[i].is_some() {
            atom[16..20].copy_from_slice(&notes_id(i as u32).to_le_bytes());
        }
        let mut body = ppt_rec(false, 2, 0x03EF, &atom);
        body.extend(ppt_drawing(*textbox));
        offsets.insert(i as u32 + 2, stream.len() as u32);
        stream.extend(ppt_rec(true, 0, 0x03EE, &body));
    }
    for (i, s) in slides.iter().enumerate() {
        if let (Some(p), Some(notes)) = (notes_persist[i], s.2) {
            let mut body = ppt_rec(false, 0, 0x03F1, &[0u8; 8]);
            body.extend(ppt_drawing(Some(notes)));
            offsets.insert(p, stream.len() as u32);
            stream.extend(ppt_rec(true, 0, 0x03F0, &body));
        }
    }
    let dir_at = stream.len() as u32;
    let mut dir = (1u32 | ((offsets.len() as u32) << 20))
        .to_le_bytes()
        .to_vec();
    for off in offsets.values() {
        dir.extend_from_slice(&off.to_le_bytes());
    }
    stream.extend(ppt_rec(false, 0, 0x1772, &dir));
    let edit_at = stream.len() as u32;
    let mut ue = Vec::new();
    ue.extend_from_slice(&0u32.to_le_bytes()); // lastSlideIdRef
    ue.extend_from_slice(&0x0000u16.to_le_bytes());
    ue.extend_from_slice(&[0, 3]);
    ue.extend_from_slice(&0u32.to_le_bytes()); // offsetLastEdit
    ue.extend_from_slice(&dir_at.to_le_bytes());
    ue.extend_from_slice(&1u32.to_le_bytes()); // docPersistIdRef
    ue.extend_from_slice(&next.to_le_bytes()); // persistIdSeed
    ue.extend_from_slice(&[0u8; 4]);
    stream.extend(ppt_rec(false, 0, 0x0FF5, &ue));

    let token: u32 = if opts.encrypted {
        0xF3D1_C4DF
    } else {
        0xE391_C05F
    };
    let mut cu = 0x14u32.to_le_bytes().to_vec();
    cu.extend_from_slice(&token.to_le_bytes());
    cu.extend_from_slice(&edit_at.to_le_bytes());
    cu.extend_from_slice(&0u16.to_le_bytes());
    cu.extend_from_slice(&0x03F4u16.to_le_bytes());
    cu.extend_from_slice(&[3, 0, 0, 0]);
    let current_user = ppt_rec(false, 0, 0x0FF6, &cu);
    if opts.no_current_user {
        cfb(&[("PowerPoint Document", stream)])
    } else {
        cfb(&[
            ("Current User", current_user),
            ("PowerPoint Document", stream),
        ])
    }
}

/// An Outlook `.msg` message. Strings are written as UTF-16 (`001F`) unless
/// `string8` is set, in which case they are Windows-1252 bytes (`001E`).
#[derive(Default)]
pub struct MsgSpec<'a> {
    pub subject: Option<&'a str>,
    pub from: Option<(&'a str, &'a str)>,
    /// `(display name, address, type)`: 1 To, 2 Cc, 3 Bcc.
    pub recipients: &'a [(&'a str, &'a str, u32)],
    pub body: Option<&'a str>,
    pub html: Option<&'a str>,
    pub attachments: &'a [&'a str],
    /// Seconds since 1970 for the sent time (PT_SYSTIME 0x0039).
    pub sent_unix: Option<u64>,
    pub string8: bool,
    pub codepage: Option<u32>,
    /// More raw streams, such as a `001E` subject in another code page.
    pub extra: Vec<(String, Vec<u8>)>,
}

fn msg_prop_entry(ty: u16, id: u16, value: [u8; 8]) -> Vec<u8> {
    let mut e = ty.to_le_bytes().to_vec();
    e.extend_from_slice(&id.to_le_bytes());
    e.extend_from_slice(&6u32.to_le_bytes());
    e.extend_from_slice(&value);
    e
}

pub fn msg(spec: &MsgSpec) -> Vec<u8> {
    let mut streams: Vec<(String, Vec<u8>)> = Vec::new();
    let string = |streams: &mut Vec<(String, Vec<u8>)>, prefix: &str, id: u16, s: &str| {
        if spec.string8 {
            streams.push((
                format!("{prefix}__substg1.0_{id:04X}001E"),
                s.chars().map(|c| c as u8).collect(),
            ));
        } else {
            streams.push((format!("{prefix}__substg1.0_{id:04X}001F"), utf16(s)));
        }
    };
    let mut props = vec![0u8; 32];
    if let Some(t) = spec.sent_unix {
        let ft = (t + 11_644_473_600) * 10_000_000;
        props.extend(msg_prop_entry(0x0040, 0x0039, ft.to_le_bytes()));
    }
    if let Some(cp) = spec.codepage {
        let mut v = [0u8; 8];
        v[..4].copy_from_slice(&cp.to_le_bytes());
        props.extend(msg_prop_entry(0x0003, 0x3FFD, v));
    }
    streams.push(("__properties_version1.0".into(), props));
    if let Some(s) = spec.subject {
        string(&mut streams, "", 0x0037, s);
    }
    if let Some((name, addr)) = spec.from {
        string(&mut streams, "", 0x0C1A, name);
        string(&mut streams, "", 0x0C1F, addr);
    }
    if let Some(b) = spec.body {
        string(&mut streams, "", 0x1000, b);
    }
    if let Some(h) = spec.html {
        streams.push(("__substg1.0_10130102".into(), h.as_bytes().to_vec()));
    }
    for (i, (name, addr, kind)) in spec.recipients.iter().enumerate() {
        let prefix = format!("__recip_version1.0_#{i:08X}/");
        let mut p = vec![0u8; 8];
        let mut v = [0u8; 8];
        v[..4].copy_from_slice(&kind.to_le_bytes());
        p.extend(msg_prop_entry(0x0003, 0x0C15, v));
        streams.push((format!("{prefix}__properties_version1.0"), p));
        string(&mut streams, &prefix, 0x3001, name);
        string(&mut streams, &prefix, 0x39FE, addr);
    }
    for (i, name) in spec.attachments.iter().enumerate() {
        let prefix = format!("__attach_version1.0_#{i:08X}/");
        streams.push((format!("{prefix}__properties_version1.0"), vec![0u8; 8]));
        string(&mut streams, &prefix, 0x3707, name);
        streams.push((
            format!("{prefix}__substg1.0_37010102"),
            b"attachment bytes".to_vec(),
        ));
    }
    streams.extend(spec.extra.iter().cloned());
    let refs: Vec<(&str, Vec<u8>)> = streams
        .iter()
        .map(|(p, d)| (p.as_str(), d.clone()))
        .collect();
    cfb(&refs)
}
