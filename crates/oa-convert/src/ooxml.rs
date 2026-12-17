//! DOCX, PPTX and XLSX: ZIP packages of XML parts.

use std::collections::BTreeMap;
use tracing::{debug, info};

use crate::grid::{self, Fill, FillFrom, SheetFills, SheetRows};
use crate::xml::{walk, Ev};
use crate::zipx::{rels, resolve, Archive};
use crate::{Document, Format, Locator, Role, Segment};

/// `dc:title` from `docProps/core.xml`, when set.
fn core_title(zip: &mut Archive) -> Option<String> {
    let xml = zip.text("docProps/core.xml").ok()?;
    let mut in_title = false;
    let mut title = String::new();
    let _ = walk(&xml, |ev| match ev {
        Ev::Start { name, .. } if name == "title" => in_title = true,
        Ev::End { name } if name == "title" => in_title = false,
        Ev::Text(t) if in_title => title.push_str(&t),
        _ => {}
    });
    let t = title.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Heading level from a paragraph style id such as `Heading2`, `heading 3` or `Title`.
fn heading_level(style: &str) -> Option<u8> {
    let s = style.to_ascii_lowercase().replace(' ', "");
    if s == "title" {
        return Some(1);
    }
    let digits = s.strip_prefix("heading")?;
    digits.parse::<u8>().ok().filter(|l| (1..=9).contains(l))
}

pub(crate) fn docx(data: &[u8]) -> crate::Result<Document> {
    let mut zip = Archive::open(data, "docx")?;
    let mut doc = Document::new(Format::Docx);
    doc.damage = zip.damage();
    doc.title = core_title(&mut zip);
    let main = if zip.has("word/document.xml") {
        "word/document.xml".to_string()
    } else {
        zip.names()
            .into_iter()
            .find(|n| n.starts_with("word/document"))
            .ok_or_else(|| crate::malformed("docx", "no word/document.xml"))?
    };
    let xml = zip.text(&main)?;

    let mut index = 0u32;
    let mut section: Option<String> = None;
    let mut table_depth = 0usize;
    let mut in_t = false;
    let mut para = String::new();
    let mut level: Option<u8> = None;
    let mut cell = String::new();
    // `(text, gridSpan, continues a vMerge)` of each cell of the row.
    let mut row: Vec<(String, u32, bool)> = Vec::new();
    let (mut span, mut vcont) = (1u32, false);
    // The table's previous row, as wide as its grid, for `vMerge` continuations.
    let mut above: Vec<String> = Vec::new();
    let mut first_row = false;
    let mut merged = 0usize;
    let mut segments: Vec<Segment> = Vec::new();

    let res = walk(&xml, |ev| match ev {
        Ev::Start { ref name, .. } => match name.as_str() {
            "t" => in_t = true,
            "tab" if !in_t => para.push('\t'),
            "br" | "cr" => para.push('\n'),
            "tbl" => {
                table_depth += 1;
                if table_depth == 1 {
                    above.clear();
                    first_row = true;
                }
            }
            "tc" if table_depth == 1 => {
                cell.clear();
                (span, vcont) = (1, false);
            }
            "gridSpan" if table_depth == 1 => {
                span = grid::span(ev.attr("val"), grid::MAX_COLSPAN);
            }
            // `<w:vMerge/>` (or `continue`) carries on the merge the cell above starts.
            "vMerge" if table_depth == 1 => vcont = ev.attr("val").is_none_or(|v| v == "continue"),
            "tr" if table_depth == 1 => row.clear(),
            "pStyle" => {
                if let Some(l) = ev.attr("val").and_then(heading_level) {
                    level = Some(l);
                }
            }
            "outlineLvl" => {
                if let Some(l) = ev
                    .attr("val")
                    .and_then(|v| v.parse::<u8>().ok())
                    .filter(|l| *l < 9)
                {
                    level = Some(l + 1);
                }
            }
            "p" => {
                para.clear();
                level = None;
            }
            _ => {}
        },
        Ev::Text(t) if in_t => para.push_str(&t),
        Ev::Text(_) => {}
        Ev::End { ref name } => match name.as_str() {
            "t" => in_t = false,
            "p" if table_depth > 0 => {
                let t = para.trim();
                if !t.is_empty() {
                    if !cell.is_empty() {
                        cell.push(' ');
                    }
                    cell.push_str(t);
                }
                para.clear();
            }
            "p" => {
                let text = para.trim().to_string();
                para.clear();
                if text.is_empty() {
                    return;
                }
                index += 1;
                let mut seg = Segment::text(
                    if level.is_some() {
                        Role::Heading
                    } else {
                        Role::Body
                    },
                    Locator {
                        paragraph: Some(index),
                        section: section.clone(),
                        ..Locator::default()
                    },
                    text.clone(),
                );
                if let Some(l) = level {
                    seg.level = Some(l);
                    seg.locator.section = None;
                    section = Some(text);
                }
                segments.push(seg);
            }
            "tc" if table_depth == 1 => row.push((std::mem::take(&mut cell), span, vcont)),
            "tr" if table_depth == 1 => {
                let (cells, fills) = docx_grid_row(std::mem::take(&mut row), &above);
                if cells.iter().any(|c| !c.is_empty()) {
                    index += 1;
                    merged += fills.len();
                    let mut seg = Segment::text(
                        Role::Table,
                        Locator {
                            paragraph: Some(index),
                            section: section.clone(),
                            ..Locator::default()
                        },
                        cells.join(" | "),
                    );
                    seg.fills = fills;
                    seg.table_start = std::mem::take(&mut first_row);
                    segments.push(seg);
                }
                above = cells;
            }
            "tbl" => table_depth = table_depth.saturating_sub(1),
            _ => {}
        },
    });
    if let Err(e) = res {
        if segments.is_empty() {
            return Err(crate::malformed("docx", e));
        }
        doc.warn(format!(
            "document.xml is damaged; kept the {} blocks read before the error: {e}",
            segments.len()
        ));
    }
    info!(
        blocks = segments.len(),
        headings = segments.iter().filter(|s| s.role == Role::Heading).count(),
        merged_cells = merged,
        "docx read"
    );
    doc.segments = segments;
    Ok(doc)
}

/// Lays a DOCX table row on its grid: a `gridSpan` cell repeats in every grid column
/// it covers and a `vMerge` continuation takes the value above it. Returns the cells and
/// the ones filled from a merge (`line` 0).
fn docx_grid_row(row: Vec<(String, u32, bool)>, above: &[String]) -> (Vec<String>, Vec<Fill>) {
    let mut cells: Vec<String> = Vec::with_capacity(row.len());
    let mut fills = Vec::new();
    for (text, span, vcont) in row {
        for k in 0..span as usize {
            let col = cells.len();
            let v = if vcont {
                above.get(col).cloned().unwrap_or_default()
            } else {
                text.clone()
            };
            if !v.is_empty() && (vcont || k > 0) {
                let from = if vcont {
                    FillFrom::Above
                } else {
                    FillFrom::Left
                };
                fills.push(Fill {
                    line: 0,
                    col: col as u32,
                    from,
                });
            }
            cells.push(v);
        }
    }
    (cells, fills)
}

type DrawingTables = Vec<Vec<Vec<String>>>;

/// Slide content: paragraphs outside tables, plus any `<a:tbl>` tables as row lists.
fn drawing_content(xml: &str) -> Result<(Vec<String>, DrawingTables), String> {
    let mut paras = Vec::new();
    let mut tables: Vec<Vec<Vec<String>>> = Vec::new();
    let mut para = String::new();
    let mut in_t = false;
    let mut fld = 0usize;
    let mut tbl_depth = 0usize;
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();

    walk(xml, |ev| match ev {
        Ev::Start { ref name, .. } => match name.as_str() {
            "tbl" => {
                tbl_depth += 1;
                if tbl_depth == 1 {
                    rows.clear();
                }
            }
            "tr" if tbl_depth == 1 => row.clear(),
            "tc" if tbl_depth == 1 => cell.clear(),
            "p" => para.clear(),
            "t" => in_t = true,
            "fld" => fld += 1,
            "br" => para.push('\n'),
            _ => {}
        },
        Ev::Text(t) if in_t && fld == 0 => para.push_str(&t),
        Ev::Text(_) => {}
        Ev::End { ref name } => match name.as_str() {
            "t" => in_t = false,
            "fld" => fld = fld.saturating_sub(1),
            "p" => {
                let t = para.trim();
                if !t.is_empty() {
                    if tbl_depth > 0 {
                        if !cell.is_empty() {
                            cell.push(' ');
                        }
                        cell.push_str(t);
                    } else {
                        paras.push(t.to_string());
                    }
                }
                para.clear();
            }
            "tc" if tbl_depth == 1 => row.push(std::mem::take(&mut cell)),
            "tr" if tbl_depth == 1 => {
                if row.iter().any(|c| !c.is_empty()) {
                    rows.push(std::mem::take(&mut row));
                } else {
                    row.clear();
                }
            }
            "tbl" => {
                tbl_depth = tbl_depth.saturating_sub(1);
                if tbl_depth == 0 && !rows.is_empty() {
                    tables.push(std::mem::take(&mut rows));
                }
            }
            _ => {}
        },
    })?;
    Ok((paras, tables))
}

/// Paragraph texts of a DrawingML part (a slide or a notes page), skipping fields such
/// as the slide number.
fn drawing_paragraphs(xml: &str) -> Result<Vec<String>, String> {
    Ok(drawing_content(xml)?.0)
}

fn trailing_number(path: &str) -> u32 {
    let stem = path
        .rsplit('/')
        .next()
        .unwrap_or(path)
        .trim_end_matches(".xml");
    let digits: String = stem
        .chars()
        .rev()
        .take_while(|c| c.is_ascii_digit())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    digits.parse().unwrap_or(u32::MAX)
}

pub(crate) fn pptx(data: &[u8]) -> crate::Result<Document> {
    let mut zip = Archive::open(data, "pptx")?;
    let mut doc = Document::new(Format::Pptx);
    doc.damage = zip.damage();
    doc.title = core_title(&mut zip);

    // Slide order comes from presentation.xml; fall back to slideN numbering.
    let mut slides: Vec<String> = Vec::new();
    if let (Ok(pres), Ok(prels)) = (
        zip.text("ppt/presentation.xml"),
        zip.text("ppt/_rels/presentation.xml.rels"),
    ) {
        let map: BTreeMap<String, String> = rels(&prels)
            .into_iter()
            .map(|(id, t, _)| (id, resolve("ppt", &t)))
            .collect();
        let _ = walk(&pres, |ev| {
            if let Ev::Start { ref name, .. } = ev {
                if name == "sldId" {
                    if let Some(p) = ev.attr("r:id").and_then(|id| map.get(id)) {
                        slides.push(p.clone());
                    }
                }
            }
        });
    }
    if slides.is_empty() {
        slides = zip
            .names()
            .into_iter()
            .filter(|n| n.starts_with("ppt/slides/slide") && n.ends_with(".xml"))
            .collect();
        slides.sort_by_key(|n| trailing_number(n));
        debug!(
            slides = slides.len(),
            "pptx slide order taken from file names"
        );
    }

    for (i, path) in slides.iter().enumerate() {
        let n = (i + 1) as u32;
        let xml = match zip.text(path) {
            Ok(x) => x,
            Err(e) => {
                doc.warn(format!("slide {n} skipped: {e}"));
                continue;
            }
        };
        match drawing_content(&xml) {
            Ok((paras, tables)) => {
                if !paras.is_empty() {
                    doc.segments.push(Segment::text(
                        Role::Body,
                        Locator {
                            slide: Some(n),
                            ..Locator::default()
                        },
                        paras.join("\n"),
                    ));
                }
                for tbl in tables {
                    doc.segments.push(Segment::text(
                        Role::Table,
                        Locator {
                            slide: Some(n),
                            ..Locator::default()
                        },
                        crate::odt::markdown_table(&tbl),
                    ));
                }
                if paras.is_empty()
                    && doc
                        .segments
                        .last()
                        .is_none_or(|s| s.locator.slide != Some(n))
                {
                    debug!(slide = n, "slide has no text");
                }
            }
            Err(e) => doc.warn(format!("slide {n} is damaged: {e}")),
        }
        // Speaker notes live in a notesSlide part linked from the slide's rels.
        let (dir, file) = path.rsplit_once('/').unwrap_or(("", path.as_str()));
        let rels_path = format!("{dir}/_rels/{file}.rels");
        let notes = zip.text(&rels_path).ok().and_then(|r| {
            rels(&r)
                .into_iter()
                .find(|(_, _, ty)| ty.ends_with("/notesSlide"))
                .map(|(_, t, _)| resolve(dir, &t))
        });
        if let Some(np) = notes {
            if let Ok(nx) = zip.text(&np) {
                if let Ok(paras) = drawing_paragraphs(&nx) {
                    if !paras.is_empty() {
                        doc.segments.push(Segment::text(
                            Role::Notes,
                            Locator {
                                slide: Some(n),
                                section: Some("notes".to_string()),
                                ..Locator::default()
                            },
                            paras.join("\n"),
                        ));
                    }
                }
            }
        }
    }
    info!(
        slides = slides.len(),
        segments = doc.segments.len(),
        "pptx read"
    );
    Ok(doc)
}

/// Column letters for a 1-based column index: 1 -> A, 27 -> AA.
pub(crate) fn col_name(mut col: u32) -> String {
    let mut s = Vec::new();
    while col > 0 {
        let r = ((col - 1) % 26) as u8;
        s.push(b'A' + r);
        col = (col - 1) / 26;
    }
    s.reverse();
    String::from_utf8(s).unwrap_or_default()
}

/// Parses a range `A2:B4` into 1-based `(row1, col1, row2, col2)`; one cell `C3` is
/// a range of one.
pub(crate) fn parse_range(r: &str) -> Option<(u32, u32, u32, u32)> {
    let (a, b) = r.split_once(':').unwrap_or((r, r));
    let ((c1, r1), (c2, r2)) = (parse_ref(a.trim())?, parse_ref(b.trim())?);
    Some((r1.min(r2), c1.min(c2), r1.max(r2), c1.max(c2)))
}

/// Parses `B12` into `(col, row)`, both 1-based.
fn parse_ref(r: &str) -> Option<(u32, u32)> {
    let letters: String = r.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let row: u32 = r[letters.len()..].parse().ok()?;
    let mut col = 0u32;
    for c in letters.chars() {
        col = col * 26 + (c.to_ascii_uppercase() as u32 - 'A' as u32 + 1);
    }
    (col > 0 && row > 0).then_some((col, row))
}

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Rows per XLSX segment, and a soft cap on its size.
const SHEET_ROWS_PER_SEGMENT: usize = 50;
const SHEET_CHARS_PER_SEGMENT: usize = 4000;

/// True when an Excel custom number format code represents a date/time (ignoring
/// quoted literals and bracketed color/locale tags).
pub(crate) fn is_excel_date_fmt(code: &str) -> bool {
    let mut clean = String::new();
    let mut in_quote = false;
    let mut in_bracket = false;
    let mut escape = false;
    for c in code.chars() {
        if escape {
            escape = false;
            continue;
        }
        if c == '\\' {
            escape = true;
            continue;
        }
        if c == '"' {
            in_quote = !in_quote;
            continue;
        }
        if !in_quote && c == '[' {
            in_bracket = true;
            continue;
        }
        if !in_quote && c == ']' {
            in_bracket = false;
            continue;
        }
        if !in_quote && !in_bracket {
            clean.push(c.to_ascii_lowercase());
        }
    }
    let has_date = clean.contains("yy")
        || clean.contains("dd")
        || (clean.contains('d') && clean.contains('m'));
    let has_num = clean.contains('#') || clean.contains('0');
    has_date && !has_num
}

/// How a cell style changes the number a reader of the sheet sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NumberStyle {
    /// An Excel serial date.
    Date,
    /// Zeros up to this many digits (`00000` shows 123 as 00123).
    ZeroPadded(usize),
}

/// Digits of a format that only pads with zeros: two or more `0` and nothing else.
pub(crate) fn zero_pad_width(code: &str) -> Option<usize> {
    (code.len() >= 2 && code.bytes().all(|b| b == b'0')).then_some(code.len())
}

/// A stored non-negative integer with the zeros its format shows; `None` for any other
/// value, which stays as stored.
pub(crate) fn zero_padded(value: &str, width: usize) -> Option<String> {
    let v = value.trim();
    (!v.is_empty() && v.bytes().all(|b| b.is_ascii_digit())).then(|| format!("{v:0>width$}"))
}

/// The styles of `xl/styles.xml` `<cellXfs>` that show a number as something else, by index.
fn excel_number_styles(zip: &mut Archive) -> std::collections::HashMap<usize, NumberStyle> {
    let mut out = std::collections::HashMap::new();
    let Ok(xml) = zip.text("xl/styles.xml") else {
        return out;
    };
    let mut custom = std::collections::HashMap::new();
    let mut in_cell_xfs = false;
    let mut xf_idx = 0usize;
    let _ = walk(&xml, |ev| match ev {
        Ev::Start { ref name, .. } => match name.as_str() {
            "numFmt" => {
                if let (Some(id), Some(code)) = (
                    ev.attr("numFmtId").and_then(|v| v.parse::<u32>().ok()),
                    ev.attr("formatCode"),
                ) {
                    if is_excel_date_fmt(code) {
                        custom.insert(id, NumberStyle::Date);
                    } else if let Some(width) = zero_pad_width(code) {
                        custom.insert(id, NumberStyle::ZeroPadded(width));
                    }
                }
            }
            "cellXfs" => in_cell_xfs = true,
            "xf" if in_cell_xfs => {
                if let Some(id) = ev.attr("numFmtId").and_then(|v| v.parse::<u32>().ok()) {
                    // Built-in Excel date/datetime formats: 14..=22, 45..=47.
                    if (14..=22).contains(&id) {
                        out.insert(xf_idx, NumberStyle::Date);
                    } else if let Some(style) = custom.get(&id) {
                        out.insert(xf_idx, *style);
                    }
                }
                xf_idx += 1;
            }
            _ => {}
        },
        Ev::End { ref name } if name == "cellXfs" => in_cell_xfs = false,
        _ => {}
    });
    out
}

/// Converts an Excel serial date number (1900 or 1904 date system) to ISO 8601.
pub(crate) fn excel_serial_to_iso(serial: f64, date1904: bool) -> Option<String> {
    if !serial.is_finite() || !(1.0..=2_958_465.0).contains(&serial) {
        return None;
    }
    let days_part = serial.floor() as i64;
    let frac = serial - (days_part as f64);
    // Unix epoch 1970-01-01 is Excel serial 25569 (1900 system, with Lotus 1-2-3 leap bug)
    // or 24107 (1904 Mac system).
    let unix_days = if date1904 {
        days_part - 24107
    } else if days_part < 60 {
        days_part - 25568
    } else {
        days_part - 25569
    };
    let z = unix_days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let year = if m <= 2 { y + 1 } else { y };
    let secs = (frac * 86_400.0).round() as u32;
    if secs > 0 && secs < 86_400 {
        Some(format!(
            "{year:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}",
            secs / 3600,
            (secs % 3600) / 60,
            secs % 60
        ))
    } else {
        Some(format!("{year:04}-{m:02}-{d:02}"))
    }
}

pub(crate) fn xlsx(data: &[u8]) -> crate::Result<Document> {
    let mut zip = Archive::open(data, "xlsx")?;
    let mut doc = Document::new(Format::Xlsx);
    doc.damage = zip.damage();
    doc.title = core_title(&mut zip);
    let number_styles = excel_number_styles(&mut zip);

    let mut shared: Vec<String> = Vec::new();
    if let Ok(xml) = zip.text("xl/sharedStrings.xml") {
        let mut cur: Option<String> = None;
        let mut in_t = false;
        let mut phonetic = 0usize;
        let _ = walk(&xml, |ev| match ev {
            Ev::Start { ref name, .. } => match name.as_str() {
                "si" => cur = Some(String::new()),
                "t" => in_t = true,
                "rPh" => phonetic += 1,
                _ => {}
            },
            Ev::Text(t) if in_t && phonetic == 0 => {
                if let Some(c) = cur.as_mut() {
                    c.push_str(&t);
                }
            }
            Ev::Text(_) => {}
            Ev::End { ref name } => match name.as_str() {
                "si" => shared.push(cur.take().unwrap_or_default()),
                "t" => in_t = false,
                "rPh" => phonetic = phonetic.saturating_sub(1),
                _ => {}
            },
        });
    }

    let wb = zip.text("xl/workbook.xml")?;
    let wrels = zip.text("xl/_rels/workbook.xml.rels").unwrap_or_default();
    let map: BTreeMap<String, String> = rels(&wrels)
        .into_iter()
        .map(|(id, t, _)| (id, resolve("xl", &t)))
        .collect();
    let mut sheets: Vec<(String, String)> = Vec::new();
    let mut date1904 = false;
    let _ = walk(&wb, |ev| {
        if let Ev::Start { ref name, .. } = ev {
            if name == "workbookPr" {
                if matches!(ev.attr("date1904"), Some("1" | "true" | "TRUE")) {
                    date1904 = true;
                }
            } else if name == "sheet" {
                let sname = ev.attr("name").unwrap_or("Sheet").to_string();
                if let Some(p) = ev.attr("r:id").and_then(|id| map.get(id)) {
                    sheets.push((sname, p.clone()));
                }
            }
        }
    });
    if sheets.is_empty() {
        let mut names: Vec<String> = zip
            .names()
            .into_iter()
            .filter(|n| n.starts_with("xl/worksheets/sheet") && n.ends_with(".xml"))
            .collect();
        names.sort_by_key(|n| trailing_number(n));
        sheets = names
            .into_iter()
            .enumerate()
            .map(|(i, p)| (format!("Sheet{}", i + 1), p))
            .collect();
    }

    for (sname, path) in &sheets {
        let xml = match zip.text(path) {
            Ok(x) => x,
            Err(e) => {
                doc.warn(format!("sheet {sname} skipped: {e}"));
                continue;
            }
        };
        let mut rows: BTreeMap<u32, BTreeMap<u32, String>> = BTreeMap::new();
        let (mut row_no, mut col_no) = (0u32, 0u32);
        let mut ctype = String::new();
        let mut number_style: Option<NumberStyle> = None;
        let mut value = String::new();
        let mut in_v = false;
        let mut in_inline = false;
        let mut in_t = false;
        let mut merges: Vec<(u32, u32, u32, u32)> = Vec::new();
        let res = walk(&xml, |ev| match ev {
            Ev::Start { ref name, .. } => match name.as_str() {
                "mergeCell" => {
                    if let Some(r) = ev.attr("ref").and_then(parse_range) {
                        merges.push(r);
                    }
                }
                "row" => {
                    row_no = ev
                        .attr("r")
                        .and_then(|r| r.parse().ok())
                        .unwrap_or(row_no + 1);
                    col_no = 0;
                }
                "c" => {
                    match ev.attr("r").and_then(parse_ref) {
                        Some((c, r)) => {
                            col_no = c;
                            row_no = r;
                        }
                        None => col_no += 1,
                    }
                    ctype = ev.attr("t").unwrap_or("n").to_string();
                    number_style = ev
                        .attr("s")
                        .filter(|_| ctype == "n")
                        .and_then(|s| s.parse::<usize>().ok())
                        .and_then(|idx| number_styles.get(&idx).copied());
                    value.clear();
                }
                "v" => in_v = true,
                "is" => in_inline = true,
                "t" if in_inline => in_t = true,
                _ => {}
            },
            Ev::Text(t) if in_v || in_t => value.push_str(&t),
            Ev::Text(_) => {}
            Ev::End { ref name } => match name.as_str() {
                "v" => in_v = false,
                "t" => in_t = false,
                "is" => in_inline = false,
                "c" => {
                    let v = match ctype.as_str() {
                        "s" => value
                            .trim()
                            .parse::<usize>()
                            .ok()
                            .and_then(|i| shared.get(i))
                            .cloned()
                            .unwrap_or_default(),
                        "b" => {
                            if value.trim() == "1" {
                                "TRUE".to_string()
                            } else {
                                "FALSE".to_string()
                            }
                        }
                        _ => match number_style {
                            Some(NumberStyle::Date) => value
                                .trim()
                                .parse::<f64>()
                                .ok()
                                .and_then(|serial| excel_serial_to_iso(serial, date1904)),
                            Some(NumberStyle::ZeroPadded(width)) => zero_padded(&value, width),
                            None => None,
                        }
                        .unwrap_or_else(|| value.clone()),
                    };
                    if !v.trim().is_empty() {
                        rows.entry(row_no).or_default().insert(col_no, v);
                    }
                }
                _ => {}
            },
        });
        if let Err(e) = res {
            doc.warn(format!(
                "sheet {sname} is damaged; kept {} rows: {e}",
                rows.len()
            ));
        }
        if rows.is_empty() {
            debug!(sheet = %sname, "empty sheet");
            continue;
        }
        let fills = grid::fill_sheet_merges(&mut rows, &merges);
        let cols = emit_sheet(&mut doc, sname, &rows, &fills);
        info!(sheet = %sname, rows = rows.len(), cols, merged_ranges = merges.len(), merged_cells = fills.len(), "xlsx sheet read");
    }
    Ok(doc)
}

/// Writes a sheet's cells (1-based `row -> col -> value`) as CSV table segments of at
/// most [`SHEET_ROWS_PER_SEGMENT`] rows, each located by sheet name and cell range.
/// `fills` are the cells a merged range filled, set on their segment. Returns the
/// column count. XLSX, XLS and ODS sheets all go through here.
pub(crate) fn emit_sheet(
    doc: &mut Document,
    sname: &str,
    rows: &SheetRows,
    fills: &SheetFills,
) -> u32 {
    let min_col = rows
        .values()
        .flat_map(|r| r.keys())
        .copied()
        .min()
        .unwrap_or(1);
    let max_col = rows
        .values()
        .flat_map(|r| r.keys())
        .copied()
        .max()
        .unwrap_or(1);

    let mut block: Vec<String> = Vec::new();
    let mut block_fills: Vec<Fill> = Vec::new();
    // Text lines the block holds so far: a quoted cell may span lines.
    let mut block_lines = 0u32;
    let mut block_chars = 0usize;
    let mut first_row = 0u32;
    let mut last_row = 0u32;
    let emit = |block: &mut Vec<String>,
                block_fills: &mut Vec<Fill>,
                first: u32,
                last: u32,
                doc: &mut Document| {
        if block.is_empty() {
            return;
        }
        let range = format!(
            "{}{}:{}{}",
            col_name(min_col),
            first,
            col_name(max_col),
            last
        );
        let mut seg = Segment::text(
            Role::Table,
            Locator {
                sheet: Some(sname.to_string()),
                cell_range: Some(range),
                ..Locator::default()
            },
            block.join("\n"),
        );
        seg.fills = std::mem::take(block_fills);
        doc.segments.push(seg);
        block.clear();
    };
    for (r, cells) in rows {
        if block.is_empty() {
            first_row = *r;
            block_chars = 0;
            block_lines = 0;
        }
        let line = (min_col..=max_col)
            .map(|c| cells.get(&c).map(|v| csv_field(v)).unwrap_or_default())
            .collect::<Vec<_>>()
            .join(",");
        if !fills.is_empty() {
            block_fills.extend(fills.range((*r, min_col)..=(*r, max_col)).map(
                |(&(_, c), &from)| Fill {
                    line: block_lines,
                    col: c - min_col,
                    from,
                },
            ));
        }
        block_chars += line.len() + 1;
        block_lines += 1 + line.matches('\n').count() as u32;
        block.push(line);
        last_row = *r;
        if block.len() >= SHEET_ROWS_PER_SEGMENT || block_chars >= SHEET_CHARS_PER_SEGMENT {
            emit(&mut block, &mut block_fills, first_row, last_row, doc);
        }
    }
    emit(&mut block, &mut block_fills, first_row, last_row, doc);
    max_col - min_col + 1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_all_zero_formats_pad() {
        assert_eq!(zero_pad_width("00000"), Some(5));
        for code in [
            "0",
            "0.00",
            "#,##0",
            "General",
            "yyyy-mm-dd",
            "000-0000",
            "",
        ] {
            assert_eq!(zero_pad_width(code), None, "{code}");
        }
        assert_eq!(zero_padded("123", 5).as_deref(), Some("00123"));
        assert_eq!(zero_padded("1234567", 5).as_deref(), Some("1234567"));
        for v in ["-5", "1.5", "1E+05", ""] {
            assert_eq!(zero_padded(v, 5), None, "{v}");
        }
    }

    #[test]
    fn docx_grid_span_and_vmerge_fill_the_grid() {
        let c = |t: &str, span: u32, vcont: bool| (t.to_string(), span, vcont);
        let (top, f) = docx_grid_row(vec![c("지역", 1, false), c("2023", 2, false)], &[]);
        assert_eq!(top, ["지역", "2023", "2023"]);
        assert_eq!(
            f,
            [Fill {
                line: 0,
                col: 2,
                from: FillFrom::Left
            }]
        );
        let (row, f) = docx_grid_row(
            vec![c("", 1, true), c("매출", 1, false), c("이익", 1, false)],
            &top,
        );
        assert_eq!(row, ["지역", "매출", "이익"]);
        assert_eq!(
            f,
            [Fill {
                line: 0,
                col: 0,
                from: FillFrom::Above
            }]
        );
    }

    #[test]
    fn merged_sheet_cells_fill_and_are_marked_on_their_segment() {
        let mut rows = SheetRows::new();
        rows.entry(1).or_default().insert(1, "부서".to_string());
        rows.entry(1).or_default().insert(2, "이름".to_string());
        rows.entry(2).or_default().insert(1, "영업부".to_string());
        rows.entry(2).or_default().insert(2, "김철수".to_string());
        rows.entry(3)
            .or_default()
            .insert(2, "\"Lee,\nYoung\"".to_string());
        rows.entry(4).or_default().insert(2, "박민수".to_string());
        let fills = grid::fill_sheet_merges(&mut rows, &[parse_range("A2:A4").unwrap()]);
        let mut doc = Document::new(Format::Xlsx);
        emit_sheet(&mut doc, "Org", &rows, &fills);
        let seg = &doc.segments[0];
        assert_eq!(
            seg.as_text().unwrap(),
            "부서,이름\n영업부,김철수\n영업부,\"\"\"Lee,\nYoung\"\"\"\n영업부,박민수"
        );
        // The quoted cell spans two lines: row 4 starts on line 4.
        let at: Vec<(u32, u32)> = seg.fills.iter().map(|f| (f.line, f.col)).collect();
        assert_eq!(at, [(2, 0), (4, 0)]);
        assert_eq!(parse_range("B3"), Some((3, 2, 3, 2)));
    }

    #[test]
    fn cell_refs_round_trip() {
        assert_eq!(parse_ref("B12"), Some((2, 12)));
        assert_eq!(parse_ref("AA1"), Some((27, 1)));
        assert_eq!(col_name(27), "AA");
        assert_eq!(col_name(1), "A");
        assert_eq!(heading_level("Heading2"), Some(2));
        assert_eq!(heading_level("Title"), Some(1));
        assert_eq!(heading_level("Normal"), None);
    }
}
