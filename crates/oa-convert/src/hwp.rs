//! HWP 5.0 (binary, in a compound file) and HWPX (OWPML, a ZIP of XML parts), the
//! word-processor formats of Hancom Office. Both readers follow Hancom's public format
//! documents and share one block builder, so a paragraph, an outline heading and a
//! table row come out with the same locators in either format.

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use tracing::{debug, info};

use crate::cfb::Cfb;
use crate::xml::{walk, Ev};
use crate::zipx::{Archive, MAX_ENTRY_BYTES};
use crate::{Document, Error, Format, Locator, Role, Segment};

/// Paragraphs, headings and table rows in reading order, numbered like DOCX blocks.
#[derive(Default)]
struct Blocks {
    index: u32,
    section: Option<String>,
    segments: Vec<Segment>,
}

impl Blocks {
    fn para(&mut self, text: &str, level: Option<u8>) {
        let text = text.trim();
        if text.is_empty() {
            return;
        }
        self.index += 1;
        let mut seg = Segment::text(
            if level.is_some() {
                Role::Heading
            } else {
                Role::Body
            },
            Locator {
                paragraph: Some(self.index),
                section: self.section.clone(),
                ..Locator::default()
            },
            text,
        );
        if let Some(l) = level {
            seg.level = Some(l);
            seg.locator.section = None;
            self.section = Some(text.to_string());
        }
        self.segments.push(seg);
    }

    /// One `Table` segment per row, cells joined with ` | ` as for DOCX.
    fn table(&mut self, rows: BTreeMap<u32, BTreeMap<u32, String>>) {
        for (_, cells) in rows {
            if cells.values().all(|c| c.is_empty()) {
                continue;
            }
            self.index += 1;
            let text = cells.into_values().collect::<Vec<_>>().join(" | ");
            self.segments.push(Segment::text(
                Role::Table,
                Locator {
                    paragraph: Some(self.index),
                    section: self.section.clone(),
                    ..Locator::default()
                },
                text,
            ));
        }
    }
}

/// Heading level of a paragraph style: Hancom's built-in `개요 N` / `Outline N` styles.
fn style_level(name: &str, eng: &str) -> Option<u8> {
    let n = eng
        .trim()
        .strip_prefix("Outline")
        .or_else(|| name.trim().strip_prefix("개요"))?;
    n.trim().parse::<u8>().ok().filter(|l| (1..=10).contains(l))
}

fn push_cell_text(cell: &mut String, text: &str) {
    let t = text.trim();
    if !t.is_empty() {
        if !cell.is_empty() {
            cell.push(' ');
        }
        cell.push_str(t);
    }
}

// ---------------------------------------------------------------- HWP 5.0 (binary)

const SIGNATURE: &[u8] = b"HWP Document File";
const TAG_BEGIN: u16 = 0x10;
const TAG_PARA_SHAPE: u16 = TAG_BEGIN + 9;
const TAG_STYLE: u16 = TAG_BEGIN + 10;
const TAG_PARA_HEADER: u16 = TAG_BEGIN + 50;
const TAG_PARA_TEXT: u16 = TAG_BEGIN + 51;
const TAG_CTRL_HEADER: u16 = TAG_BEGIN + 55;
const TAG_LIST_HEADER: u16 = TAG_BEGIN + 56;

const fn ctrl_id(s: &[u8; 4]) -> u32 {
    ((s[0] as u32) << 24) | ((s[1] as u32) << 16) | ((s[2] as u32) << 8) | s[3] as u32
}
const CTRL_TABLE: u32 = ctrl_id(b"tbl ");
const CTRL_HEADER: u32 = ctrl_id(b"head");
const CTRL_FOOTER: u32 = ctrl_id(b"foot");

/// True when the compound file holds an HWP 5.0 `FileHeader` stream.
pub(crate) fn is_hwp5(data: &[u8]) -> bool {
    Cfb::open(data)
        .ok()
        .and_then(|c| c.read("FileHeader").ok())
        .is_some_and(|h| h.starts_with(SIGNATURE))
}

struct Record<'a> {
    tag: u16,
    level: u16,
    body: &'a [u8],
}

/// Splits a record stream: a 32-bit header (tag 10 bits, level 10 bits, size 12 bits),
/// with an extra 32-bit size when the size field is 0xFFF.
fn records(data: &[u8]) -> (Vec<Record<'_>>, bool) {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 4 <= data.len() {
        let h = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], data[i + 3]]);
        i += 4;
        let mut size = (h >> 20) as usize;
        if size == 0xFFF {
            let Some(s) = data.get(i..i + 4) else {
                return (out, false);
            };
            size = u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize;
            i += 4;
        }
        let Some(body) = data.get(i..i.saturating_add(size)) else {
            return (out, false);
        };
        out.push(Record {
            tag: (h & 0x3FF) as u16,
            level: ((h >> 10) & 0x3FF) as u16,
            body,
        });
        i += size;
    }
    (out, i == data.len())
}

/// Raw DEFLATE, as HWP stores compressed streams.
fn inflate(data: &[u8], name: &str) -> crate::Result<Vec<u8>> {
    let mut out = Vec::new();
    flate2::read::DeflateDecoder::new(data)
        .take(MAX_ENTRY_BYTES + 1)
        .read_to_end(&mut out)
        .map_err(|e| crate::malformed("hwp", format!("cannot inflate {name}: {e}")))?;
    if out.len() as u64 > MAX_ENTRY_BYTES {
        return Err(crate::malformed(
            "hwp",
            format!("{name} inflates past {MAX_ENTRY_BYTES} bytes"),
        ));
    }
    Ok(out)
}

/// Decodes `PARA_TEXT`: UTF-16LE where codes below 32 are controls. Codes 0, 10, 13
/// and 24-31 take one unit; the others are inline or extended controls of 8 units.
fn para_text(body: &[u8]) -> String {
    let units: Vec<u16> = body
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    let mut text: Vec<u16> = Vec::with_capacity(units.len());
    let mut i = 0;
    while i < units.len() {
        let u = units[i];
        i += 1;
        match u {
            32.. => text.push(u),
            10 => text.push(b'\n' as u16),
            24 => text.push(b'-' as u16),
            30 | 31 => text.push(b' ' as u16),
            0 | 13 | 25..=29 => {}
            9 => {
                text.push(b'\t' as u16);
                i += 7;
            }
            _ => i += 7,
        }
    }
    char::decode_utf16(text)
        .map(|c| c.unwrap_or('\u{fffd}'))
        .collect()
}

/// `PID_TITLE` from the `\u{5}HwpSummaryInformation` property set, when set.
fn summary_title(cfb: &Cfb) -> Option<String> {
    let b = cfb.read("\u{5}HwpSummaryInformation").ok()?;
    let rd = |o: usize| {
        b.get(o..o + 4)
            .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
    };
    let sec = rd(44)?;
    let count = rd(sec + 4)?.min(256);
    for p in 0..count {
        if rd(sec + 8 + p * 8)? != 2 {
            continue;
        }
        let at = sec + rd(sec + 12 + p * 8)?;
        if rd(at)? != 0x1F {
            return None; // not VT_LPWSTR
        }
        let n = rd(at + 4)?.min(4096);
        let units: Vec<u16> = b
            .get(at + 8..at + 8 + n * 2)?
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .take_while(|&u| u != 0)
            .collect();
        let t = String::from_utf16_lossy(&units).trim().to_string();
        return (!t.is_empty()).then_some(t);
    }
    None
}

/// Heading levels by style id and by paragraph shape id, from `DocInfo`.
fn doc_info_levels(records: &[Record]) -> (Vec<Option<u8>>, Vec<Option<u8>>) {
    let mut styles = Vec::new();
    let mut shapes = Vec::new();
    for r in records {
        match r.tag {
            TAG_STYLE => {
                let read = |o: usize| -> Option<(String, usize)> {
                    let n = u16::from_le_bytes(r.body.get(o..o + 2)?.try_into().ok()?) as usize;
                    let units: Vec<u16> = r
                        .body
                        .get(o + 2..o + 2 + n * 2)?
                        .as_chunks::<2>()
                        .0
                        .iter()
                        .map(|c| u16::from_le_bytes(*c))
                        .collect();
                    Some((String::from_utf16_lossy(&units), o + 2 + n * 2))
                };
                let level = read(0).and_then(|(name, next)| {
                    let eng = read(next).map(|(e, _)| e).unwrap_or_default();
                    style_level(&name, &eng)
                });
                styles.push(level);
            }
            TAG_PARA_SHAPE => {
                // Property bits 23-24: heading kind (1 = outline); bits 25-27: level (0-based).
                let p = r
                    .body
                    .get(..4)
                    .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
                    .unwrap_or(0);
                shapes.push((((p >> 23) & 3) == 1).then(|| ((p >> 25) & 7) as u8 + 1));
            }
            _ => {}
        }
    }
    (styles, shapes)
}

struct Table {
    level: u16,
    rows: BTreeMap<u32, BTreeMap<u32, String>>,
    cell: Option<(u32, u32)>,
    next_row: u32,
}

pub(crate) fn hwp5(data: &[u8]) -> crate::Result<Document> {
    let cfb = Cfb::open(data)?;
    let header = cfb.read("FileHeader")?;
    if !header.starts_with(SIGNATURE) || header.len() < 40 {
        return Err(crate::malformed("hwp", "no HWP 5.0 FileHeader"));
    }
    let version = u32::from_le_bytes([header[32], header[33], header[34], header[35]]);
    let flags = u32::from_le_bytes([header[36], header[37], header[38], header[39]]);
    let compressed = flags & 1 != 0;
    debug!(
        version = format!(
            "{}.{}.{}.{}",
            version >> 24,
            (version >> 16) & 0xFF,
            (version >> 8) & 0xFF,
            version & 0xFF
        ),
        compressed, flags, "hwp header"
    );
    if flags & 2 != 0 {
        return Err(Error::Protected {
            format: "hwp",
            reason: "password-protected; save a copy without the password",
        });
    }
    if flags & 4 != 0 || !cfb.has("BodyText/Section0") {
        return Err(Error::Protected {
            format: "hwp",
            reason: "distribution (copy-protected) document; save it as a normal document",
        });
    }
    let stream = |name: &str| -> crate::Result<Vec<u8>> {
        let raw = cfb.read(name)?;
        if compressed {
            inflate(&raw, name)
        } else {
            Ok(raw)
        }
    };

    let mut doc = Document::new(Format::Hwp);
    doc.title = summary_title(&cfb);
    let (styles, shapes) = match stream("DocInfo") {
        Ok(b) => doc_info_levels(&records(&b).0),
        Err(e) => {
            doc.warn(format!(
                "cannot read DocInfo, so no paragraph is marked as a heading: {e}"
            ));
            (Vec::new(), Vec::new())
        }
    };

    let mut blocks = Blocks::default();
    let mut n = 0;
    while cfb.has(&format!("BodyText/Section{n}")) {
        let name = format!("BodyText/Section{n}");
        n += 1;
        let body = match stream(&name) {
            Ok(b) => b,
            Err(e) => {
                doc.warn(format!("{name} skipped: {e}"));
                continue;
            }
        };
        let (recs, complete) = records(&body);
        if !complete {
            doc.warn(format!(
                "{name} is truncated; kept the records read before the damage"
            ));
        }
        let mut level: Option<u8> = None;
        let mut table: Option<Table> = None;
        let mut skip: Option<u16> = None;
        for r in &recs {
            if skip.is_some_and(|l| r.level <= l) {
                skip = None;
            }
            if table.as_ref().is_some_and(|t| r.level <= t.level) {
                blocks.table(table.take().map(|t| t.rows).unwrap_or_default());
            }
            match r.tag {
                TAG_PARA_HEADER => {
                    let style = r.body.get(10).map(|&s| s as usize);
                    let shape = r
                        .body
                        .get(8..10)
                        .map(|s| u16::from_le_bytes([s[0], s[1]]) as usize);
                    level = style
                        .and_then(|s| styles.get(s).copied().flatten())
                        .or_else(|| shape.and_then(|s| shapes.get(s).copied().flatten()));
                }
                TAG_PARA_TEXT if skip.is_none() => {
                    let text = para_text(r.body);
                    match table.as_mut() {
                        Some(t) => {
                            if let Some((row, col)) = t.cell {
                                push_cell_text(
                                    t.rows.entry(row).or_default().entry(col).or_default(),
                                    &text,
                                );
                            }
                        }
                        None if r.level == 1 => blocks.para(&text, level),
                        // Text boxes, footnotes and the like read as body text.
                        None => blocks.para(&text, None),
                    }
                }
                TAG_CTRL_HEADER if skip.is_none() => {
                    let id = r
                        .body
                        .get(..4)
                        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
                        .unwrap_or(0);
                    match id {
                        CTRL_HEADER | CTRL_FOOTER => skip = Some(r.level),
                        CTRL_TABLE if table.is_none() => {
                            table = Some(Table {
                                level: r.level,
                                rows: BTreeMap::new(),
                                cell: None,
                                next_row: 0,
                            })
                        }
                        _ => {}
                    }
                }
                TAG_LIST_HEADER => {
                    if let Some(t) = table.as_mut().filter(|t| r.level == t.level + 1) {
                        // Cell properties follow the 8-byte list header: column, then row.
                        let rd = |o: usize| {
                            r.body
                                .get(o..o + 2)
                                .map(|s| u16::from_le_bytes([s[0], s[1]]) as u32)
                        };
                        let (col, row) = match (rd(8), rd(10)) {
                            (Some(c), Some(rw)) => (c, rw),
                            _ => (0, t.next_row),
                        };
                        t.next_row = row + 1;
                        t.rows.entry(row).or_default().entry(col).or_default();
                        t.cell = Some((row, col));
                    }
                }
                _ => {}
            }
        }
        if let Some(t) = table.take() {
            blocks.table(t.rows);
        }
    }
    info!(
        sections = n,
        blocks = blocks.segments.len(),
        headings = blocks
            .segments
            .iter()
            .filter(|s| s.role == Role::Heading)
            .count(),
        compressed,
        "hwp read"
    );
    doc.segments = blocks.segments;
    Ok(doc)
}

// ---------------------------------------------------------------- HWPX (OWPML)

pub(crate) const HWPX_MIMETYPE: &str = "application/hwp+zip";

/// Heading levels by style id and by `paraPr` id, from `Contents/header.xml`.
fn hwpx_levels(xml: &str) -> (HashMap<String, u8>, HashMap<String, u8>) {
    let mut styles = HashMap::new();
    let mut shapes = HashMap::new();
    let mut para_pr: Option<String> = None;
    let _ = walk(xml, |ev| match ev {
        Ev::Start { ref name, .. } if name == "style" => {
            if let (Some(id), Some(l)) = (
                ev.attr("id"),
                style_level(
                    ev.attr("name").unwrap_or(""),
                    ev.attr("engName").unwrap_or(""),
                ),
            ) {
                styles.insert(id.to_string(), l);
            }
        }
        Ev::Start { ref name, .. } if name == "paraPr" => {
            para_pr = ev.attr("id").map(str::to_string)
        }
        Ev::Start { ref name, .. } if name == "heading" && ev.attr("type") == Some("OUTLINE") => {
            if let (Some(id), Some(l)) = (
                para_pr.clone(),
                ev.attr("level")
                    .and_then(|l| l.parse::<u8>().ok())
                    .filter(|l| *l < 10),
            ) {
                shapes.insert(id, l + 1);
            }
        }
        Ev::End { ref name } if name == "paraPr" => para_pr = None,
        _ => {}
    });
    (styles, shapes)
}

/// Section parts in reading order: the `content.hpf` spine, else `Contents/sectionN.xml`.
fn hwpx_sections(zip: &mut Archive, doc: &mut Document) -> Vec<String> {
    let mut sections = Vec::new();
    if let Ok(opf) = zip.text("Contents/content.hpf") {
        let mut manifest: HashMap<String, String> = HashMap::new();
        let mut spine = Vec::new();
        let mut in_title = false;
        let mut title = String::new();
        let _ = walk(&opf, |ev| match ev {
            Ev::Start { ref name, .. } => match name.as_str() {
                "item" => {
                    if let (Some(id), Some(href)) = (ev.attr("id"), ev.attr("href")) {
                        manifest.insert(id.to_string(), href.to_string());
                    }
                }
                "itemref" => spine.extend(ev.attr("idref").map(str::to_string)),
                "title" => in_title = true,
                _ => {}
            },
            Ev::End { ref name } if name == "title" => in_title = false,
            Ev::Text(t) if in_title => title.push_str(&t),
            _ => {}
        });
        let t = title.trim();
        if !t.is_empty() {
            doc.title = Some(t.to_string());
        }
        sections = spine
            .iter()
            .filter_map(|id| manifest.get(id))
            .map(|h| crate::zipx::resolve("", h.trim_start_matches('/')))
            .filter(|h| {
                h.rsplit('/')
                    .next()
                    .is_some_and(|f| f.starts_with("section"))
                    && zip.has(h)
            })
            .collect();
    }
    if sections.is_empty() {
        let mut found: Vec<(u32, String)> = zip
            .names()
            .into_iter()
            .filter_map(|n| {
                n.strip_prefix("Contents/section")
                    .and_then(|r| r.strip_suffix(".xml"))
                    .and_then(|d| d.parse().ok())
                    .map(|i| (i, n.clone()))
            })
            .collect();
        found.sort();
        sections = found.into_iter().map(|(_, n)| n).collect();
    }
    sections
}

pub(crate) fn hwpx(data: &[u8]) -> crate::Result<Document> {
    let mut zip = Archive::open(data, "hwpx")?;
    let mut doc = Document::new(Format::Hwpx);
    doc.damage = zip.damage();
    let sections = hwpx_sections(&mut zip, &mut doc);
    if sections.is_empty() {
        return Err(crate::malformed("hwpx", "no Contents/section*.xml part"));
    }
    if zip.has("META-INF/manifest.xml")
        && zip
            .text("META-INF/manifest.xml")
            .is_ok_and(|m| m.contains("encryption-data"))
    {
        return Err(Error::Protected {
            format: "hwpx",
            reason: "password-protected; save a copy without the password",
        });
    }
    let (styles, shapes) = zip
        .text("Contents/header.xml")
        .map(|h| hwpx_levels(&h))
        .unwrap_or_default();

    let mut blocks = Blocks::default();
    for name in &sections {
        let xml = zip.text(name)?;
        // One text buffer and heading level per open paragraph (paragraphs nest in cells
        // and text boxes).
        let mut paras: Vec<(String, Option<u8>)> = Vec::new();
        let mut in_t = 0usize;
        let mut skip = 0usize;
        let mut tbl = 0usize;
        let mut rows: BTreeMap<u32, BTreeMap<u32, String>> = BTreeMap::new();
        let (mut row, mut col) = (0u32, 0u32);
        let mut cell = String::new();
        let before = blocks.segments.len();
        let res = walk(&xml, |ev| match ev {
            Ev::Start { ref name, .. } => match name.as_str() {
                "p" => {
                    let level = ev
                        .attr("styleIDRef")
                        .and_then(|s| styles.get(s))
                        .or_else(|| ev.attr("paraPrIDRef").and_then(|s| shapes.get(s)))
                        .copied();
                    paras.push((String::new(), level));
                }
                "t" => in_t += 1,
                "tab" if in_t > 0 => paras.last_mut().into_iter().for_each(|p| p.0.push('\t')),
                "lineBreak" if in_t > 0 => {
                    paras.last_mut().into_iter().for_each(|p| p.0.push('\n'))
                }
                "nbSpace" | "fwSpace" if in_t > 0 => {
                    paras.last_mut().into_iter().for_each(|p| p.0.push(' '))
                }
                "hyphen" if in_t > 0 => paras.last_mut().into_iter().for_each(|p| p.0.push('-')),
                "header" | "footer" => skip += 1,
                "tbl" => {
                    tbl += 1;
                    if tbl == 1 {
                        rows.clear();
                        row = 0;
                    }
                }
                "tc" if tbl == 1 => {
                    cell.clear();
                    col = rows.get(&row).map_or(0, |r| r.len() as u32);
                }
                "cellAddr" if tbl == 1 => {
                    // Merged cells keep their real address; the tr/tc order is the fallback.
                    if let (Some(c), Some(r)) = (
                        ev.attr("colAddr").and_then(|v| v.parse().ok()),
                        ev.attr("rowAddr").and_then(|v| v.parse().ok()),
                    ) {
                        (col, row) = (c, r);
                    }
                }
                _ => {}
            },
            Ev::Text(t) if in_t > 0 => paras.last_mut().into_iter().for_each(|p| p.0.push_str(&t)),
            Ev::Text(_) => {}
            Ev::End { ref name } => match name.as_str() {
                "t" => in_t = in_t.saturating_sub(1),
                "header" | "footer" => skip = skip.saturating_sub(1),
                "p" => {
                    let Some((text, level)) = paras.pop() else {
                        return;
                    };
                    if skip > 0 {
                    } else if tbl > 0 {
                        push_cell_text(&mut cell, &text);
                    } else if paras.is_empty() {
                        blocks.para(&text, level);
                    } else {
                        blocks.para(&text, None);
                    }
                }
                "tc" if tbl == 1 => {
                    rows.entry(row)
                        .or_default()
                        .insert(col, std::mem::take(&mut cell));
                }
                "tr" if tbl == 1 => row = rows.keys().next_back().map_or(0, |r| r + 1),
                "tbl" => {
                    tbl = tbl.saturating_sub(1);
                    if tbl == 0 {
                        blocks.table(std::mem::take(&mut rows));
                    }
                }
                _ => {}
            },
        });
        if let Err(e) = res {
            if blocks.segments.len() == before {
                doc.warn(format!("{name} skipped: {e}"));
            } else {
                doc.warn(format!(
                    "{name} is damaged; kept the {} blocks read before the error: {e}",
                    blocks.segments.len() - before
                ));
            }
        }
    }
    info!(
        sections = sections.len(),
        blocks = blocks.segments.len(),
        headings = blocks
            .segments
            .iter()
            .filter(|s| s.role == Role::Heading)
            .count(),
        "hwpx read"
    );
    doc.segments = blocks.segments;
    Ok(doc)
}
