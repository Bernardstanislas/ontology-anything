//! OpenDocument text (`.odt`), spreadsheets (`.ods`) and presentations (`.odp`):
//! headings, paragraphs, sheets, slides, speaker notes and tables from `content.xml`
//! become located segments.

use std::collections::BTreeMap;
use tracing::{debug, info};

use crate::ooxml::col_name;
use crate::xml::{walk, Ev};
use crate::zipx::Archive;
use crate::{Document, Format, Locator, Role, Segment};

pub(crate) const ODT_MIMETYPE: &str = "application/vnd.oasis.opendocument.text";
pub(crate) const ODS_MIMETYPE: &str = "application/vnd.oasis.opendocument.spreadsheet";
pub(crate) const ODP_MIMETYPE: &str = "application/vnd.oasis.opendocument.presentation";

/// Repeated empty cells beyond this are not expanded.
const MAX_REPEAT: usize = 64;
const SHEET_ROWS_PER_SEGMENT: usize = 50;
const SHEET_CHARS_PER_SEGMENT: usize = 4000;

fn csv_field(s: &str) -> String {
    if s.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", s.replace('"', "\"\""))
    } else {
        s.to_string()
    }
}

/// Rows as a Markdown table: the first row is the header. Pipes in cells become `/`.
pub(crate) fn markdown_table(rows: &[Vec<String>]) -> String {
    let width = rows.iter().map(Vec::len).max().unwrap_or(0).max(1);
    let line = |r: &[String]| {
        let mut s = String::from("|");
        for i in 0..width {
            let c = r.get(i).map(String::as_str).unwrap_or("");
            s.push(' ');
            s.push_str(&c.replace('|', "/").replace('\n', " "));
            s.push_str(" |");
        }
        s
    };
    let mut out = Vec::with_capacity(rows.len() + 1);
    for (i, r) in rows.iter().enumerate() {
        out.push(line(r));
        if i == 0 {
            out.push(format!("|{}", " --- |".repeat(width)));
        }
    }
    out.join("\n")
}

fn meta_title(zip: &mut Archive) -> Option<String> {
    let xml = zip.text("meta.xml").ok()?;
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

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let mut zip = Archive::open(data, "odt")?;
    let mut doc = Document::new(Format::Odt);
    doc.title = meta_title(&mut zip);
    let xml = zip.text("content.xml")?;

    let mut segments: Vec<Segment> = Vec::new();
    let mut index = 0u32;
    let mut section: Option<String> = None;
    let mut para = String::new();
    let mut heading = false;
    let mut skip = 0usize;
    let mut table_depth = 0usize;
    let mut cell = String::new();
    let mut repeat = 1usize;
    let mut row: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();
    let mut in_body = false;

    let res = walk(&xml, |ev| match ev {
        Ev::Start { ref name, .. } => match name.as_str() {
            "text" if !in_body => in_body = true,
            "annotation" | "note" | "tracked-changes" => skip += 1,
            _ if skip > 0 => {}
            "h" | "p" if table_depth == 0 => {
                para.clear();
                heading = name == "h";
            }
            "s" => {
                let n = ev.attr("c").and_then(|c| c.parse().ok()).unwrap_or(1usize);
                let target = if table_depth > 0 {
                    &mut cell
                } else {
                    &mut para
                };
                target.push_str(&" ".repeat(n.min(64)));
            }
            "tab" => {
                if table_depth > 0 {
                    cell.push(' ')
                } else {
                    para.push('\t')
                }
            }
            "line-break" => {
                if table_depth > 0 {
                    cell.push(' ')
                } else {
                    para.push('\n')
                }
            }
            "table" => {
                table_depth += 1;
                if table_depth == 1 {
                    rows.clear();
                }
            }
            "table-row" if table_depth == 1 => row.clear(),
            "table-cell" | "covered-table-cell" if table_depth == 1 => {
                cell.clear();
                repeat = ev
                    .attr("number-columns-repeated")
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(1);
            }
            _ => {}
        },
        Ev::Text(t) if skip == 0 && in_body => {
            if table_depth > 0 {
                cell.push_str(&t);
            } else {
                para.push_str(&t);
            }
        }
        Ev::Text(_) => {}
        Ev::End { ref name } => match name.as_str() {
            "annotation" | "note" | "tracked-changes" => skip = skip.saturating_sub(1),
            _ if skip > 0 => {}
            "p" | "h" if table_depth > 0 => {
                if !cell.is_empty() && !cell.ends_with(' ') {
                    cell.push(' ');
                }
            }
            "h" | "p" => {
                let text = para.trim().to_string();
                para.clear();
                if text.is_empty() {
                    return;
                }
                index += 1;
                let mut seg = Segment::text(
                    if heading { Role::Heading } else { Role::Body },
                    Locator {
                        paragraph: Some(index),
                        section: if heading { None } else { section.clone() },
                        ..Locator::default()
                    },
                    text.clone(),
                );
                if heading {
                    seg.level = Some(1);
                    section = Some(text);
                }
                segments.push(seg);
                heading = false;
            }
            "table-cell" | "covered-table-cell" if table_depth == 1 => {
                let c = cell.trim().to_string();
                let n = if c.is_empty() {
                    repeat.min(1)
                } else {
                    repeat.min(MAX_REPEAT)
                };
                for _ in 0..n {
                    row.push(c.clone());
                }
                cell.clear();
            }
            "table-row" if table_depth == 1 => {
                while row.last().is_some_and(String::is_empty) {
                    row.pop();
                }
                if !row.is_empty() {
                    rows.push(std::mem::take(&mut row));
                }
            }
            "table" => {
                table_depth = table_depth.saturating_sub(1);
                if table_depth == 0 && !rows.is_empty() {
                    index += 1;
                    segments.push(Segment::text(
                        Role::Table,
                        Locator {
                            paragraph: Some(index),
                            section: section.clone(),
                            ..Locator::default()
                        },
                        markdown_table(&rows),
                    ));
                    rows.clear();
                }
            }
            _ => {}
        },
    });
    if let Err(e) = res {
        if segments.is_empty() {
            return Err(crate::malformed("odt", e));
        }
        doc.warn(format!(
            "content.xml is damaged; kept the {} blocks read before the error: {e}",
            segments.len()
        ));
    }
    info!(
        blocks = segments.len(),
        tables = segments.iter().filter(|s| s.role == Role::Table).count(),
        "odt read"
    );
    doc.segments = segments;
    Ok(doc)
}

/// OpenDocument spreadsheet (`.ods`): one or more CSV segments per sheet, with
/// `sheet` and `cell_range` locators identical to XLSX.
pub(crate) fn ods(data: &[u8]) -> crate::Result<Document> {
    let mut zip = Archive::open(data, "ods")?;
    let mut doc = Document::new(Format::Ods);
    doc.title = meta_title(&mut zip);
    let xml = zip.text("content.xml")?;

    let mut sheet_name = String::new();
    let mut sheet_idx = 0usize;
    let mut in_table = false;
    let mut row_no = 0u32;
    let mut row_repeat = 1usize;
    let mut col_no = 0u32;
    let mut col_repeat = 1usize;
    let mut in_cell = false;
    let mut cell_text = String::new();
    let mut cell_attr_val: Option<String> = None;
    let mut cur_row: BTreeMap<u32, String> = BTreeMap::new();
    let mut rows: BTreeMap<u32, BTreeMap<u32, String>> = BTreeMap::new();
    let mut skip = 0usize;

    let flush_sheet =
        |sname: &str, rows: &mut BTreeMap<u32, BTreeMap<u32, String>>, doc: &mut Document| {
            if rows.is_empty() {
                debug!(sheet = sname, "empty ods sheet");
                return;
            }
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
            let mut block_chars = 0usize;
            let mut first_row = 0u32;
            let mut last_row = 0u32;
            let emit = |block: &mut Vec<String>, first: u32, last: u32, doc: &mut Document| {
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
                doc.segments.push(Segment::text(
                    Role::Table,
                    Locator {
                        sheet: Some(sname.to_string()),
                        cell_range: Some(range),
                        ..Locator::default()
                    },
                    block.join("\n"),
                ));
                block.clear();
            };
            for (r, cells) in rows.iter() {
                if block.is_empty() {
                    first_row = *r;
                    block_chars = 0;
                }
                let line = (min_col..=max_col)
                    .map(|c| cells.get(&c).map(|v| csv_field(v)).unwrap_or_default())
                    .collect::<Vec<_>>()
                    .join(",");
                block_chars += line.len() + 1;
                block.push(line);
                last_row = *r;
                if block.len() >= SHEET_ROWS_PER_SEGMENT || block_chars >= SHEET_CHARS_PER_SEGMENT {
                    emit(&mut block, first_row, last_row, doc);
                }
            }
            emit(&mut block, first_row, last_row, doc);
            info!(
                sheet = sname,
                rows = rows.len(),
                cols = max_col - min_col + 1,
                "ods sheet read"
            );
            rows.clear();
        };

    let res = walk(&xml, |ev| match ev {
        Ev::Start { ref name, .. } => match name.as_str() {
            "annotation" | "tracked-changes" => skip += 1,
            _ if skip > 0 => {}
            "table" if !in_table => {
                in_table = true;
                sheet_idx += 1;
                sheet_name = ev
                    .attr("name")
                    .map(str::to_string)
                    .filter(|s| !s.trim().is_empty())
                    .unwrap_or_else(|| format!("Sheet{sheet_idx}"));
                row_no = 0;
                rows.clear();
            }
            "table-row" if in_table => {
                row_repeat = ev
                    .attr("number-rows-repeated")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                col_no = 0;
                cur_row.clear();
            }
            "table-cell" | "covered-table-cell" if in_table => {
                in_cell = true;
                cell_text.clear();
                col_repeat = ev
                    .attr("number-columns-repeated")
                    .and_then(|v| v.parse().ok())
                    .unwrap_or(1);
                let vtype = ev.attr("value-type").unwrap_or("");
                cell_attr_val = match vtype {
                    "date" => ev.attr("date-value").map(str::to_string),
                    "boolean" => ev.attr("boolean-value").map(|b| b.to_ascii_uppercase()),
                    "float" | "currency" | "percentage" => ev.attr("value").map(str::to_string),
                    _ => None,
                };
            }
            "s" if in_cell => {
                let n = ev.attr("c").and_then(|c| c.parse().ok()).unwrap_or(1usize);
                cell_text.push_str(&" ".repeat(n.min(64)));
            }
            "tab" | "line-break" if in_cell => cell_text.push(' '),
            _ => {}
        },
        Ev::Text(t) if skip == 0 && in_cell => {
            cell_text.push_str(&t);
        }
        Ev::Text(_) => {}
        Ev::End { ref name } => match name.as_str() {
            "annotation" | "tracked-changes" => skip = skip.saturating_sub(1),
            _ if skip > 0 => {}
            "p" if in_cell => {
                if !cell_text.is_empty() && !cell_text.ends_with(' ') {
                    cell_text.push(' ');
                }
            }
            "table-cell" | "covered-table-cell" if in_table => {
                in_cell = false;
                let displayed = cell_text.trim().to_string();
                // Prefer ISO date-value for date cells, else displayed text, else raw value.
                let val = match (&cell_attr_val, displayed.is_empty()) {
                    (Some(attr), _)
                        if attr.len() >= 10 && attr.as_bytes().get(4) == Some(&b'-') =>
                    {
                        attr.clone()
                    }
                    (_, false) => displayed,
                    (Some(attr), true) => attr.clone(),
                    (None, true) => String::new(),
                };
                if val.is_empty() {
                    // Advance column cursor without storing empty cells; cap huge trailing repeats.
                    col_no = col_no.saturating_add(col_repeat.min(1024) as u32);
                } else {
                    let rep = col_repeat.min(MAX_REPEAT);
                    for _ in 0..rep {
                        col_no = col_no.saturating_add(1);
                        cur_row.insert(col_no, val.clone());
                    }
                }
                cell_text.clear();
                cell_attr_val = None;
            }
            "table-row" if in_table => {
                if cur_row.is_empty() {
                    row_no = row_no.saturating_add(row_repeat.min(1024) as u32);
                } else {
                    let rep = row_repeat.min(MAX_REPEAT);
                    for _ in 0..rep {
                        row_no = row_no.saturating_add(1);
                        rows.insert(row_no, cur_row.clone());
                    }
                }
                cur_row.clear();
            }
            "table" if in_table => {
                in_table = false;
                flush_sheet(&sheet_name, &mut rows, &mut doc);
            }
            _ => {}
        },
    });
    if let Err(e) = res {
        if doc.segments.is_empty() {
            return Err(crate::malformed("ods", e));
        }
        doc.warn(format!(
            "content.xml is damaged; kept {} segments: {e}",
            doc.segments.len()
        ));
    }
    Ok(doc)
}

/// OpenDocument presentation (`.odp`): slides, slide tables (as Markdown tables) and
/// speaker notes, with `slide` and `section: "notes"` locators identical to PPTX.
pub(crate) fn odp(data: &[u8]) -> crate::Result<Document> {
    let mut zip = Archive::open(data, "odp")?;
    let mut doc = Document::new(Format::Odp);
    doc.title = meta_title(&mut zip);
    let xml = zip.text("content.xml")?;

    let mut slide_no = 0u32;
    let mut in_page = false;
    let mut in_notes = false;
    let mut table_depth = 0usize;
    let mut skip = 0usize;
    let mut para = String::new();
    let mut slide_paras: Vec<String> = Vec::new();
    let mut note_paras: Vec<String> = Vec::new();
    let mut slide_tables: Vec<Vec<Vec<String>>> = Vec::new();
    let mut cell = String::new();
    let mut repeat = 1usize;
    let mut row: Vec<String> = Vec::new();
    let mut rows: Vec<Vec<String>> = Vec::new();

    let res = walk(&xml, |ev| match ev {
        Ev::Start { ref name, .. } => match name.as_str() {
            "annotation" | "tracked-changes" => skip += 1,
            _ if skip > 0 => {}
            "page" => {
                in_page = true;
                slide_no += 1;
                slide_paras.clear();
                note_paras.clear();
                slide_tables.clear();
            }
            "notes" if in_page => in_notes = true,
            "table" if in_page && !in_notes => {
                table_depth += 1;
                if table_depth == 1 {
                    rows.clear();
                }
            }
            "table-row" if table_depth == 1 => row.clear(),
            "table-cell" | "covered-table-cell" if table_depth == 1 => {
                cell.clear();
                repeat = ev
                    .attr("number-columns-repeated")
                    .and_then(|c| c.parse().ok())
                    .unwrap_or(1);
            }
            "p" | "h" if in_page && table_depth == 0 => para.clear(),
            "s" if in_page => {
                let n = ev.attr("c").and_then(|c| c.parse().ok()).unwrap_or(1usize);
                let target = if table_depth > 0 {
                    &mut cell
                } else {
                    &mut para
                };
                target.push_str(&" ".repeat(n.min(64)));
            }
            "tab" | "line-break" if in_page => {
                if table_depth > 0 {
                    cell.push(' ');
                } else {
                    para.push('\n');
                }
            }
            _ => {}
        },
        Ev::Text(t) if skip == 0 && in_page => {
            if table_depth > 0 {
                cell.push_str(&t);
            } else {
                para.push_str(&t);
            }
        }
        Ev::Text(_) => {}
        Ev::End { ref name } => match name.as_str() {
            "annotation" | "tracked-changes" => skip = skip.saturating_sub(1),
            _ if skip > 0 => {}
            "p" | "h" if in_page && table_depth > 0 => {
                if !cell.is_empty() && !cell.ends_with(' ') {
                    cell.push(' ');
                }
            }
            "p" | "h" if in_page => {
                let t = para.trim().to_string();
                para.clear();
                if !t.is_empty() {
                    if in_notes {
                        note_paras.push(t);
                    } else {
                        slide_paras.push(t);
                    }
                }
            }
            "table-cell" | "covered-table-cell" if table_depth == 1 => {
                let c = cell.trim().to_string();
                let n = if c.is_empty() {
                    repeat.min(1)
                } else {
                    repeat.min(MAX_REPEAT)
                };
                for _ in 0..n {
                    row.push(c.clone());
                }
                cell.clear();
            }
            "table-row" if table_depth == 1 => {
                while row.last().is_some_and(String::is_empty) {
                    row.pop();
                }
                if !row.is_empty() {
                    rows.push(std::mem::take(&mut row));
                }
            }
            "table" if in_page && !in_notes => {
                table_depth = table_depth.saturating_sub(1);
                if table_depth == 0 && !rows.is_empty() {
                    slide_tables.push(std::mem::take(&mut rows));
                }
            }
            "notes" if in_page => in_notes = false,
            "page" if in_page => {
                in_page = false;
                if !slide_paras.is_empty() {
                    doc.segments.push(Segment::text(
                        Role::Body,
                        Locator {
                            slide: Some(slide_no),
                            ..Locator::default()
                        },
                        slide_paras.join("\n"),
                    ));
                }
                for tbl in slide_tables.drain(..) {
                    doc.segments.push(Segment::text(
                        Role::Table,
                        Locator {
                            slide: Some(slide_no),
                            ..Locator::default()
                        },
                        markdown_table(&tbl),
                    ));
                }
                if !note_paras.is_empty() {
                    doc.segments.push(Segment::text(
                        Role::Notes,
                        Locator {
                            slide: Some(slide_no),
                            section: Some("notes".to_string()),
                            ..Locator::default()
                        },
                        note_paras.join("\n"),
                    ));
                }
            }
            _ => {}
        },
    });
    if let Err(e) = res {
        if doc.segments.is_empty() {
            return Err(crate::malformed("odp", e));
        }
        doc.warn(format!(
            "content.xml is damaged; kept {} segments: {e}",
            doc.segments.len()
        ));
    }
    info!(slides = slide_no, segments = doc.segments.len(), "odp read");
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markdown_tables() {
        let rows = vec![
            vec!["name".to_string(), "role".to_string()],
            vec!["Bob | Lee".to_string()],
        ];
        assert_eq!(
            markdown_table(&rows),
            "| name | role |\n| --- | --- |\n| Bob / Lee |  |"
        );
    }
}
