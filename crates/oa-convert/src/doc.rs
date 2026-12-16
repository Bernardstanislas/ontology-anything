//! Word 97-2003 binary documents (`.doc`), written from the public [MS-DOC] layout.
//!
//! The `WordDocument` stream opens with the FIB, which says whether the file is
//! encrypted, which table stream (`0Table` or `1Table`) holds the piece table (CLX),
//! and how many characters the main story has. Each piece maps a run of character
//! positions to bytes in `WordDocument`: one Windows-1252 byte per character when
//! "compressed", UTF-16LE otherwise. Paragraphs end in `\r`, table cells in `\x07`;
//! the paragraph properties (PAPX) say which `\x07` closes a whole row, so each row
//! comes out as `cell | cell` for the table parser. Field codes keep only their
//! result text. Word 6/95 files, which have no piece table, are read from their
//! single text run.

use std::time::Instant;

use tracing::{debug, info};

use crate::cfb::Cfb;
use crate::ole::{self, clean_line, u16_at, u32_at, Reader, MAX_RECORDS, MAX_TEXT_CHARS};
use crate::{Document, Error, Format, Locator, Role, Segment};

const FMT: &str = "doc";
const W_IDENT_97: u16 = 0xA5EC;
const W_IDENT_95: u16 = 0xA5DC;
const F_ENCRYPTED: u16 = 0x0100;
const F_WHICH_TBL_STM: u16 = 0x0200;
/// Index of the `fcClx` / `lcbClx` pair in `FibRgFcLcb97`.
const IDX_CLX: usize = 33;
/// Index of the `fcPlcfBtePapx` / `lcbPlcfBtePapx` pair.
const IDX_BTE_PAPX: usize = 13;

struct Fib {
    n_fib: u16,
    flags: u16,
    ccp_text: u32,
    clx: (u32, u32),
    bte_papx: (u32, u32),
}

fn fib(wd: &[u8]) -> crate::Result<Fib> {
    let mut r = Reader::new(wd, FMT);
    let ident = r.u16()?;
    if ident != W_IDENT_97 && ident != W_IDENT_95 {
        return Err(crate::malformed(
            FMT,
            format!("WordDocument does not open with a FIB (wIdent {ident:#06x})"),
        ));
    }
    let n_fib = r.u16()?;
    let flags = u16_at(wd, 0x0A).ok_or_else(|| crate::malformed(FMT, "FIB is truncated"))?;
    let mut f = Fib {
        n_fib,
        flags,
        ccp_text: 0,
        clx: (0, 0),
        bte_papx: (0, 0),
    };
    if flags & F_ENCRYPTED != 0 || n_fib < 0xC0 {
        // Encrypted files are refused by the caller; Word 6/95 keep a different FIB.
        return Ok(f);
    }
    let mut r = Reader::at(wd, 32, FMT);
    let csw = r.u16()? as usize;
    r.skip(csw * 2)?;
    let cslw = r.u16()? as usize;
    let rglw = r.bytes(cslw * 4)?;
    f.ccp_text = u32_at(rglw, 12).unwrap_or(0);
    let cb = r.u16()? as usize;
    let rg = r.bytes((cb * 8).min(r.remaining()))?;
    let pair = |i: usize| -> (u32, u32) {
        (
            u32_at(rg, i * 8).unwrap_or(0),
            u32_at(rg, i * 8 + 4).unwrap_or(0),
        )
    };
    f.clx = pair(IDX_CLX);
    f.bte_papx = pair(IDX_BTE_PAPX);
    Ok(f)
}

/// One piece: character positions `[cp, cp_end)` stored at byte `fc` of WordDocument.
struct Piece {
    cp: u32,
    cp_end: u32,
    fc: usize,
    compressed: bool,
}

fn pieces(table: &[u8], (fc, lcb): (u32, u32)) -> crate::Result<Vec<Piece>> {
    let (fc, lcb) = (fc as usize, lcb as usize);
    let clx = fc
        .checked_add(lcb)
        .and_then(|end| table.get(fc..end))
        .filter(|c| !c.is_empty())
        .ok_or_else(|| crate::malformed(FMT, "piece table (CLX) is outside the table stream"))?;
    let mut r = Reader::new(clx, FMT);
    let plc = loop {
        match r.u8()? {
            // Prc: property modifiers for pieces, skipped.
            0x01 => {
                let cb = r.u16()? as usize;
                r.skip(cb)?;
            }
            // Pcdt: the piece table itself.
            0x02 => {
                let lcb = r.u32()? as usize;
                break r.bytes(lcb)?;
            }
            t => return Err(crate::malformed(FMT, format!("unknown CLX entry {t:#04x}"))),
        }
    };
    if plc.len() < 4 {
        return Err(crate::malformed(FMT, "empty piece table"));
    }
    let n = (plc.len() - 4) / 12;
    if n > MAX_RECORDS {
        return Err(crate::malformed(FMT, format!("{n} pieces is too many")));
    }
    let pcd_at = 4 * (n + 1);
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let bad = || crate::malformed(FMT, "piece table is truncated");
        let cp = u32_at(plc, i * 4).ok_or_else(bad)?;
        let cp_end = u32_at(plc, (i + 1) * 4).ok_or_else(bad)?;
        let raw = u32_at(plc, pcd_at + i * 8 + 2).ok_or_else(bad)?;
        let compressed = raw & 0x4000_0000 != 0;
        let fc = (raw & 0x3FFF_FFFF) as usize;
        if cp_end < cp {
            return Err(crate::malformed(FMT, "piece table positions go backwards"));
        }
        out.push(Piece {
            cp,
            cp_end,
            fc: if compressed { fc / 2 } else { fc },
            compressed,
        });
    }
    Ok(out)
}

/// Table flags of the paragraph whose mark is at a byte offset of WordDocument.
#[derive(Clone, Copy, Default)]
struct ParaFlags {
    in_table: bool,
    /// The paragraph mark closes a table row (`fTtp`).
    row_end: bool,
}

/// Paragraph property runs `(fc_start, fc_end, flags)` read from the PAPX FKPs, sorted.
struct Papx(Vec<(u32, u32, ParaFlags)>);

impl Papx {
    fn read(wd: &[u8], table: &[u8], (fc, lcb): (u32, u32)) -> Option<Papx> {
        let plc = table.get(fc as usize..(fc as usize).checked_add(lcb as usize)?)?;
        if plc.len() < 12 {
            return None;
        }
        let n = (plc.len() - 4) / 8;
        let mut runs = Vec::new();
        for i in 0..n.min(MAX_RECORDS) {
            let pn = (u32_at(plc, 4 * (n + 1) + 4 * i)? & 0x003F_FFFF) as usize;
            let page = wd.get(pn.checked_mul(512)?..pn.checked_mul(512)? + 512)?;
            let crun = page[511] as usize;
            if 4 * (crun + 1) + 13 * crun > 511 {
                return None;
            }
            for j in 0..crun {
                let fc0 = u32_at(page, 4 * j)?;
                let fc1 = u32_at(page, 4 * (j + 1))?;
                let b_off = page[4 * (crun + 1) + 13 * j] as usize * 2;
                let flags = if b_off == 0 {
                    ParaFlags::default()
                } else {
                    let cb = *page.get(b_off)? as usize;
                    let (start, len) = if cb == 0 {
                        (b_off + 2, 2 * *page.get(b_off + 1)? as usize)
                    } else {
                        (b_off + 1, 2 * cb - 1)
                    };
                    let grp = page.get(start..start + len)?;
                    sprm_flags(grp.get(2..).unwrap_or_default())
                };
                runs.push((fc0, fc1, flags));
            }
        }
        runs.sort_by_key(|r| r.0);
        (!runs.is_empty()).then_some(Papx(runs))
    }

    fn at(&self, fc: u32) -> ParaFlags {
        let i = self.0.partition_point(|r| r.0 <= fc);
        match i.checked_sub(1).map(|i| self.0[i]) {
            Some((_, end, f)) if fc < end => f,
            _ => ParaFlags::default(),
        }
    }
}

/// Reads the table flags out of a paragraph's property modifiers (sprms).
fn sprm_flags(grpprl: &[u8]) -> ParaFlags {
    let mut f = ParaFlags::default();
    let mut i = 0usize;
    while let Some(op) = u16_at(grpprl, i) {
        i += 2;
        let size = match op >> 13 {
            0 | 1 => 1,
            2 | 4 | 5 => 2,
            3 => 4,
            7 => 3,
            // Variable length: sprmTDefTable has a 2-byte count, the others one byte.
            _ if op == 0xD608 => match u16_at(grpprl, i) {
                Some(cb) => 1 + cb as usize,
                None => break,
            },
            _ => match grpprl.get(i) {
                Some(&255) if op == 0xC615 => break,
                Some(&cb) => 1 + cb as usize,
                None => break,
            },
        };
        let Some(operand) = grpprl.get(i..i + size) else {
            break;
        };
        match op {
            0x2416 => f.in_table |= operand[0] != 0,
            0x2417 | 0x244C => f.row_end |= operand[0] != 0,
            0x6649 => f.in_table |= u32_at(operand, 0).unwrap_or(0) != 0,
            _ => {}
        }
        i += size;
    }
    f
}

/// Turns the character stream into paragraph and table-row segments.
struct Builder<'p> {
    papx: Option<&'p Papx>,
    para: String,
    cells: Vec<String>,
    /// Open fields: `false` while in the field code, `true` once in its result.
    fields: Vec<bool>,
    last_mark_cell: bool,
    index: u32,
    chars: usize,
    segments: Vec<Segment>,
}

impl Builder<'_> {
    fn push(&mut self, c: char, fc: u32) {
        match c {
            '\x13' => {
                if self.fields.len() < 64 {
                    self.fields.push(false);
                }
                return;
            }
            '\x14' => {
                if let Some(f) = self.fields.last_mut() {
                    *f = true;
                }
                return;
            }
            '\x15' => {
                self.fields.pop();
                return;
            }
            _ => {}
        }
        if self.fields.iter().any(|in_result| !in_result) {
            if c != '\r' {
                return;
            }
            // A field code never spans paragraphs: an unclosed field ends here.
            self.fields.clear();
        }
        self.chars += 1;
        match c {
            '\r' | '\x0c' | '\x0e' => self.mark(fc, false),
            '\x07' => self.mark(fc, true),
            '\x0b' => self.para.push('\n'),
            '\x1e' => self.para.push('-'),
            '\t' => self.para.push('\t'),
            '\u{a0}' => self.para.push(' '),
            c if (c as u32) < 0x20 => {}
            c => self.para.push(c),
        }
    }

    fn mark(&mut self, fc: u32, cell_mark: bool) {
        let flags = self.papx.map(|p| p.at(fc));
        match flags {
            Some(f) => {
                if cell_mark && f.row_end {
                    let t = clean_line(&std::mem::take(&mut self.para));
                    if !t.is_empty() {
                        self.cells.push(t);
                    }
                    self.row();
                } else if cell_mark {
                    let t = clean_line(&std::mem::take(&mut self.para));
                    self.cells.push(t);
                } else if f.in_table {
                    self.para.push(' ');
                } else {
                    self.row();
                    self.paragraph();
                }
            }
            // Without paragraph properties: a cell mark right after another one with
            // nothing between them closes the row.
            None => {
                if cell_mark {
                    let t = clean_line(&std::mem::take(&mut self.para));
                    if t.is_empty() && self.last_mark_cell && !self.cells.is_empty() {
                        self.row();
                        self.last_mark_cell = false;
                        return;
                    }
                    self.cells.push(t);
                } else if !self.cells.is_empty() {
                    self.para.push(' ');
                } else {
                    self.paragraph();
                }
            }
        }
        self.last_mark_cell = cell_mark;
    }

    fn paragraph(&mut self) {
        let t = clean_line(&std::mem::take(&mut self.para).replace('\n', " "));
        if t.is_empty() {
            return;
        }
        self.index += 1;
        self.segments.push(Segment::text(
            Role::Body,
            Locator {
                paragraph: Some(self.index),
                ..Locator::default()
            },
            t,
        ));
    }

    fn row(&mut self) {
        let cells = std::mem::take(&mut self.cells);
        if cells.iter().all(|c| c.is_empty()) {
            return;
        }
        self.index += 1;
        let cells: Vec<String> = cells
            .into_iter()
            .map(|c| c.replace(['\n', '|'], " "))
            .collect();
        self.segments.push(Segment::text(
            Role::Table,
            Locator {
                paragraph: Some(self.index),
                ..Locator::default()
            },
            cells.join(" | "),
        ));
    }

    fn finish(mut self) -> Vec<Segment> {
        if !self.para.trim().is_empty() && !self.cells.is_empty() {
            let t = clean_line(&std::mem::take(&mut self.para));
            self.cells.push(t);
        }
        self.row();
        self.paragraph();
        self.segments
    }
}

fn cp1252_table() -> [char; 256] {
    let mut t = ['\u{fffd}'; 256];
    for (b, slot) in t.iter_mut().enumerate() {
        *slot = ole::decode_codepage(&[b as u8], 1252)
            .chars()
            .next()
            .unwrap_or('\u{fffd}');
    }
    t
}

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let started = Instant::now();
    let cfb = Cfb::open_as(data, FMT)?;
    let wd = cfb.read("WordDocument")?;
    let fib = fib(&wd)?;
    if fib.flags & F_ENCRYPTED != 0 {
        return Err(Error::Protected {
            format: FMT,
            reason: "the document is encrypted or password protected",
        });
    }
    let mut doc = Document::new(Format::Doc);
    doc.title = ole::summary_title(&cfb);
    let cp1252 = cp1252_table();

    let segments = if fib.n_fib < 0xC0 {
        // Word 6/95: one Windows-1252 text run between fcMin and fcMac.
        let lo = u32_at(&wd, 0x18).unwrap_or(0) as usize;
        let hi = u32_at(&wd, 0x1C).unwrap_or(0) as usize;
        let text = wd
            .get(lo..hi)
            .filter(|t| !t.is_empty())
            .ok_or_else(|| crate::malformed(FMT, "Word 6/95 text run is out of range"))?;
        let mut b = builder(None);
        for (i, &byte) in text.iter().take(MAX_TEXT_CHARS).enumerate() {
            b.push(cp1252[byte as usize], (lo + i) as u32);
        }
        debug!(n_fib = fib.n_fib, "doc read as Word 6/95");
        b.finish()
    } else {
        let table_name = if fib.flags & F_WHICH_TBL_STM != 0 {
            "1Table"
        } else {
            "0Table"
        };
        let table = cfb.read(table_name)?;
        let pieces = pieces(&table, fib.clx)?;
        let papx = Papx::read(&wd, &table, fib.bte_papx);
        if papx.is_none() {
            debug!("doc has no readable paragraph properties; table rows guessed from cell marks");
        }
        let total = pieces.iter().map(|p| p.cp_end).max().unwrap_or(0);
        let main_end = if fib.ccp_text == 0 || fib.ccp_text > total {
            total
        } else {
            fib.ccp_text
        };
        let mut b = builder(papx.as_ref());
        for p in &pieces {
            if p.cp >= main_end {
                continue;
            }
            let n = (p.cp_end.min(main_end) - p.cp) as usize;
            if b.chars.saturating_add(n) > MAX_TEXT_CHARS {
                doc.warn(format!("text after {MAX_TEXT_CHARS} characters skipped"));
                break;
            }
            let width = if p.compressed { 1 } else { 2 };
            let bytes = n
                .checked_mul(width)
                .and_then(|len| p.fc.checked_add(len))
                .and_then(|end| wd.get(p.fc..end))
                .ok_or_else(|| {
                    crate::malformed(
                        FMT,
                        format!("text piece at byte {} runs past WordDocument", p.fc),
                    )
                })?;
            if p.compressed {
                for (i, &byte) in bytes.iter().enumerate() {
                    b.push(cp1252[byte as usize], (p.fc + i) as u32);
                }
            } else {
                let units = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c));
                let mut unit = 0usize;
                for c in char::decode_utf16(units) {
                    let c = c.unwrap_or('\u{fffd}');
                    b.push(c, (p.fc + unit * 2) as u32);
                    unit += c.len_utf16();
                }
            }
        }
        b.finish()
    };
    doc.segments = segments;
    info!(
        format = FMT,
        bytes = data.len(),
        blocks = doc.segments.len(),
        table_rows = doc
            .segments
            .iter()
            .filter(|s| s.role == Role::Table)
            .count(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "doc read"
    );
    Ok(doc)
}

fn builder(papx: Option<&Papx>) -> Builder<'_> {
    Builder {
        papx,
        para: String::new(),
        cells: Vec::new(),
        fields: Vec::new(),
        last_mark_cell: false,
        index: 0,
        chars: 0,
        segments: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sprms_mark_table_rows() {
        // sprmPFInTable(1), sprmPFTtp(1), then a sprmTDefTable with a 2-byte count.
        let grp = [0x16, 0x24, 1, 0x17, 0x24, 1, 0x08, 0xD6, 3, 0, 9, 9];
        let f = sprm_flags(&grp);
        assert!(f.in_table && f.row_end);
        assert!(!sprm_flags(&[0x16, 0x24, 0]).in_table);
        // A truncated modifier stops reading instead of panicking.
        assert!(!sprm_flags(&[0x16]).in_table);
    }
}
