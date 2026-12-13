//! Tiny documents built in memory, so no binary fixtures are committed.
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
