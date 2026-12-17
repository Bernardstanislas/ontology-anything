//! Excel 97-2003 workbooks (`.xls`, BIFF8) and Excel 5/95 workbooks (BIFF5), written
//! from the public [MS-XLS] record layout.
//!
//! The `Workbook` (or `Book`) stream is a list of records. The globals substream holds
//! the sheet list (BOUNDSHEET), the shared strings (SST, split over CONTINUE records),
//! the code page, the 1904 date flag, and the cell styles (XF) with their number
//! formats (FORMAT). Each worksheet substream holds its cells: LABELSST, LABEL, NUMBER,
//! RK, MULRK, BOOLERR, and FORMULA with its cached value (a STRING record for text).
//! Every sheet becomes CSV table segments located like XLSX sheets, and a date-styled
//! number turns into an ISO 8601 date.

use std::collections::{BTreeMap, HashMap};
use std::time::Instant;

use tracing::{debug, info};

use crate::cfb::Cfb;
use crate::grid;
use crate::ole::{self, latin1, utf16le, Reader, MAX_CELLS, MAX_RECORDS};
use crate::ooxml::{
    emit_sheet, excel_serial_to_iso, is_excel_date_fmt, zero_pad_width, zero_padded,
};
use crate::{Document, Error, Format};

const FMT: &str = "xls";

const BOF: u16 = 0x0809;
const EOF: u16 = 0x000A;
const FILEPASS: u16 = 0x002F;
const CODEPAGE: u16 = 0x0042;
const DATE1904: u16 = 0x0022;
const BOUNDSHEET: u16 = 0x0085;
const SST: u16 = 0x00FC;
const CONTINUE: u16 = 0x003C;
const XF: u16 = 0x00E0;
const FORMAT: u16 = 0x041E;
const LABELSST: u16 = 0x00FD;
const LABEL: u16 = 0x0204;
const RSTRING: u16 = 0x00D6;
const NUMBER: u16 = 0x0203;
const RK: u16 = 0x027E;
const MULRK: u16 = 0x00BD;
const BOOLERR: u16 = 0x0205;
const FORMULA: u16 = 0x0006;
const STRING: u16 = 0x0207;
/// Merged cell ranges of a sheet (BIFF8).
const MERGEDCELLS: u16 = 0x00E5;

/// Walks `type, length, data` records from `pos`, with a bound on how many.
struct Records<'a> {
    b: &'a [u8],
    pos: usize,
    seen: usize,
}

impl<'a> Records<'a> {
    fn at(b: &'a [u8], pos: usize) -> Self {
        Records { b, pos, seen: 0 }
    }

    fn next(&mut self) -> crate::Result<Option<(u16, &'a [u8])>> {
        if self.pos >= self.b.len() {
            return Ok(None);
        }
        self.seen += 1;
        if self.seen > MAX_RECORDS {
            return Err(crate::malformed(FMT, "too many records"));
        }
        let mut r = Reader::at(self.b, self.pos, FMT);
        let ty = r.u16()?;
        let len = r.u16()? as usize;
        let data = r.bytes(len)?;
        self.pos = r.pos;
        Ok(Some((ty, data)))
    }
}

struct Globals {
    biff8: bool,
    codepage: u16,
    date1904: bool,
    /// `(name, BOF offset, sheet type)`; type 0 is a worksheet.
    sheets: Vec<(String, usize, u8)>,
    sst: Vec<String>,
    xf_fmt: Vec<u16>,
    formats: HashMap<u16, String>,
}

/// Reads a string with a `cch_len`-byte character count: BIFF8 adds a flags byte whose
/// low bit says UTF-16 (else Latin-1); BIFF5 stores code page bytes.
fn xl_string(r: &mut Reader, g: &Globals, cch_len: usize) -> crate::Result<String> {
    let cch = if cch_len == 1 {
        r.u8()? as usize
    } else {
        r.u16()? as usize
    };
    if !g.biff8 {
        let n = cch.min(r.remaining());
        return Ok(ole::decode_codepage(r.bytes(n)?, g.codepage));
    }
    let high = r.u8()? & 1 != 0;
    let want = if high { cch * 2 } else { cch };
    // A string cut by the record end keeps what fits (Excel continues it elsewhere).
    let b = r.bytes(want.min(r.remaining()))?;
    Ok(if high { utf16le(b) } else { latin1(b) })
}

/// The SST record and its CONTINUE records, read as one stream in which a string's
/// characters restart after a boundary with a fresh flags byte.
struct Chunks<'a> {
    parts: Vec<&'a [u8]>,
    ci: usize,
    pos: usize,
}

impl Chunks<'_> {
    fn err() -> Error {
        crate::malformed(FMT, "shared string table (SST) is truncated")
    }

    fn left(&self) -> usize {
        self.parts
            .get(self.ci)
            .map_or(0, |p| p.len().saturating_sub(self.pos))
    }

    fn advance(&mut self) -> crate::Result<()> {
        if self.ci + 1 >= self.parts.len() {
            return Err(Self::err());
        }
        self.ci += 1;
        self.pos = 0;
        Ok(())
    }

    /// Copies `n` bytes, crossing boundaries without a flags byte.
    fn take(&mut self, mut n: usize, out: &mut Vec<u8>) -> crate::Result<()> {
        while n > 0 {
            if self.left() == 0 {
                self.advance()?;
                continue;
            }
            let k = self.left().min(n);
            out.extend_from_slice(&self.parts[self.ci][self.pos..self.pos + k]);
            self.pos += k;
            n -= k;
        }
        Ok(())
    }

    fn skip(&mut self, mut n: usize) -> crate::Result<()> {
        while n > 0 {
            if self.left() == 0 {
                self.advance()?;
                continue;
            }
            let k = self.left().min(n);
            self.pos += k;
            n -= k;
        }
        Ok(())
    }

    fn uint(&mut self, n: usize) -> crate::Result<u32> {
        let mut b = Vec::with_capacity(4);
        self.take(n, &mut b)?;
        Ok(b.iter().rev().fold(0u32, |acc, &x| (acc << 8) | x as u32))
    }

    fn chars(&mut self, mut cch: usize, mut high: bool) -> crate::Result<String> {
        let mut out = String::new();
        while cch > 0 {
            if self.left() == 0 {
                self.advance()?;
                high = self.uint(1)? & 1 != 0;
                continue;
            }
            let w = if high { 2 } else { 1 };
            let k = (self.left() / w).min(cch);
            if k == 0 {
                return Err(Self::err());
            }
            let b = &self.parts[self.ci][self.pos..self.pos + k * w];
            out.push_str(&if high { utf16le(b) } else { latin1(b) });
            self.pos += k * w;
            cch -= k;
        }
        Ok(out)
    }
}

fn read_sst(parts: Vec<&[u8]>, doc: &mut Document) -> Vec<String> {
    let mut c = Chunks {
        parts,
        ci: 0,
        pos: 0,
    };
    let mut out = Vec::new();
    let unique = match c.uint(4).and_then(|_| c.uint(4)) {
        Ok(n) => n as usize,
        Err(_) => return out,
    };
    for _ in 0..unique.min(MAX_CELLS) {
        let one = (|| -> crate::Result<String> {
            let cch = c.uint(2)? as usize;
            let flags = c.uint(1)?;
            let runs = if flags & 0x08 != 0 {
                c.uint(2)? as usize
            } else {
                0
            };
            let ext = if flags & 0x04 != 0 {
                c.uint(4)? as usize
            } else {
                0
            };
            let s = c.chars(cch, flags & 1 != 0)?;
            c.skip(runs * 4)?;
            c.skip(ext)?;
            Ok(s)
        })();
        match one {
            Ok(s) => out.push(s),
            Err(e) => {
                doc.warn(format!(
                    "shared strings stop after {} of {unique}: {e}",
                    out.len()
                ));
                break;
            }
        }
    }
    out
}

fn globals(wb: &[u8], doc: &mut Document) -> crate::Result<Globals> {
    let mut recs = Records::at(wb, 0);
    let (ty, bof) = recs
        .next()?
        .ok_or_else(|| crate::malformed(FMT, "empty workbook stream"))?;
    if ty != BOF {
        return Err(crate::malformed(
            FMT,
            format!("workbook does not open with a BIFF5/8 BOF (record {ty:#06x})"),
        ));
    }
    let vers = ole::u16_at(bof, 0).unwrap_or(0);
    let mut g = Globals {
        biff8: vers != 0x0500,
        codepage: 1252,
        date1904: false,
        sheets: Vec::new(),
        sst: Vec::new(),
        xf_fmt: Vec::new(),
        formats: HashMap::new(),
    };
    let mut sst: Option<Vec<&[u8]>> = None;
    let mut in_sst = false;
    while let Some((ty, d)) = recs.next()? {
        if ty == CONTINUE && in_sst {
            if let Some(parts) = sst.as_mut() {
                parts.push(d);
            }
            continue;
        }
        in_sst = false;
        let mut r = Reader::new(d, FMT);
        match ty {
            EOF => break,
            FILEPASS => {
                return Err(Error::Protected {
                    format: FMT,
                    reason: "the workbook is encrypted or password protected",
                })
            }
            CODEPAGE => g.codepage = r.u16()?,
            DATE1904 => g.date1904 = r.u16()? == 1,
            BOUNDSHEET => {
                let pos = r.u32()? as usize;
                let _visibility = r.u8()?;
                let dt = r.u8()?;
                let name = xl_string(&mut r, &g, 1)?;
                g.sheets.push((name, pos, dt));
            }
            SST if g.biff8 => {
                sst = Some(vec![d]);
                in_sst = true;
            }
            XF => g.xf_fmt.push(ole::u16_at(d, 2).unwrap_or(0)),
            FORMAT => {
                let id = r.u16()?;
                let code = xl_string(&mut r, &g, if g.biff8 { 2 } else { 1 })?;
                g.formats.insert(id, code);
            }
            _ => {}
        }
    }
    if let Some(parts) = sst {
        g.sst = read_sst(parts, doc);
    }
    Ok(g)
}

#[derive(Clone, Copy)]
enum Style {
    Date,
    Zeros(usize),
}

impl Globals {
    fn style(&self, ixfe: u16) -> Option<Style> {
        let id = *self.xf_fmt.get(ixfe as usize)?;
        if (14..=22).contains(&id) {
            return Some(Style::Date);
        }
        let code = self.formats.get(&id)?;
        if is_excel_date_fmt(code) {
            Some(Style::Date)
        } else {
            zero_pad_width(code).map(Style::Zeros)
        }
    }

    fn number(&self, v: f64, ixfe: u16) -> String {
        let plain = if v.fract() == 0.0 && v.abs() < 1e15 {
            format!("{}", v as i64)
        } else {
            format!("{v}")
        };
        match self.style(ixfe) {
            Some(Style::Date) => excel_serial_to_iso(v, self.date1904),
            Some(Style::Zeros(w)) => zero_padded(&plain, w),
            None => None,
        }
        .unwrap_or(plain)
    }
}

fn rk(v: u32) -> f64 {
    let n = if v & 2 != 0 {
        ((v as i32) >> 2) as f64
    } else {
        f64::from_bits(((v & 0xFFFF_FFFC) as u64) << 32)
    };
    if v & 1 != 0 {
        n / 100.0
    } else {
        n
    }
}

fn error_text(code: u8) -> &'static str {
    match code {
        0x00 => "#NULL!",
        0x07 => "#DIV/0!",
        0x0F => "#VALUE!",
        0x17 => "#REF!",
        0x1D => "#NAME?",
        0x24 => "#NUM!",
        0x2A => "#N/A",
        _ => "#ERROR!",
    }
}

type Rows = BTreeMap<u32, BTreeMap<u32, String>>;

/// Reads one worksheet substream from its BOF into `rows`, and its merged ranges (1-based
/// `(row1, col1, row2, col2)`) into `merges`. `cells` counts across the workbook. On a
/// damaged record the rows read so far stay in `rows`.
fn sheet(
    wb: &[u8],
    pos: usize,
    g: &Globals,
    cells: &mut usize,
    rows: &mut Rows,
    merges: &mut Vec<(u32, u32, u32, u32)>,
) -> crate::Result<()> {
    let mut recs = Records::at(wb, pos);
    match recs.next()? {
        Some((BOF, _)) => {}
        _ => return Err(crate::malformed(FMT, format!("no sheet BOF at byte {pos}"))),
    }
    let mut depth = 0usize;
    let mut pending: Option<(u16, u16)> = None;
    let mut put = |rows: &mut Rows, rw: u16, col: u16, v: String| -> crate::Result<()> {
        if v.trim().is_empty() {
            return Ok(());
        }
        *cells += 1;
        if *cells > MAX_CELLS {
            return Err(crate::malformed(
                FMT,
                format!("more than {MAX_CELLS} cells"),
            ));
        }
        rows.entry(rw as u32 + 1)
            .or_default()
            .insert(col as u32 + 1, v);
        Ok(())
    };
    while let Some((ty, d)) = recs.next()? {
        match ty {
            BOF => {
                depth += 1;
                continue;
            }
            EOF if depth == 0 => break,
            EOF => {
                depth -= 1;
                continue;
            }
            _ if depth > 0 => continue,
            _ => {}
        }
        let mut r = Reader::new(d, FMT);
        match ty {
            LABELSST => {
                let (rw, col, _xf) = (r.u16()?, r.u16()?, r.u16()?);
                let i = r.u32()? as usize;
                if let Some(s) = g.sst.get(i) {
                    put(rows, rw, col, s.clone())?;
                }
            }
            LABEL | RSTRING => {
                let (rw, col, _xf) = (r.u16()?, r.u16()?, r.u16()?);
                let s = xl_string(&mut r, g, 2)?;
                put(rows, rw, col, s)?;
            }
            NUMBER => {
                let (rw, col, xf) = (r.u16()?, r.u16()?, r.u16()?);
                let v = r.f64()?;
                put(rows, rw, col, g.number(v, xf))?;
            }
            RK => {
                let (rw, col, xf) = (r.u16()?, r.u16()?, r.u16()?);
                let v = rk(r.u32()?);
                put(rows, rw, col, g.number(v, xf))?;
            }
            MULRK => {
                let (rw, first) = (r.u16()?, r.u16()?);
                let n = d.len().saturating_sub(6) / 6;
                for i in 0..n {
                    let xf = r.u16()?;
                    let v = rk(r.u32()?);
                    let col = first.saturating_add(i as u16);
                    put(rows, rw, col, g.number(v, xf))?;
                }
            }
            BOOLERR => {
                let (rw, col, _xf) = (r.u16()?, r.u16()?, r.u16()?);
                let (v, is_err) = (r.u8()?, r.u8()?);
                let s = match (is_err, v) {
                    (0, 0) => "FALSE",
                    (0, _) => "TRUE",
                    _ => error_text(v),
                };
                put(rows, rw, col, s.to_string())?;
            }
            FORMULA => {
                let (rw, col, xf) = (r.u16()?, r.u16()?, r.u16()?);
                let val = r.bytes(8)?;
                if val[6] == 0xFF && val[7] == 0xFF {
                    match val[0] {
                        0 => pending = Some((rw, col)),
                        1 => put(
                            rows,
                            rw,
                            col,
                            if val[2] != 0 { "TRUE" } else { "FALSE" }.into(),
                        )?,
                        2 => put(rows, rw, col, error_text(val[2]).into())?,
                        _ => {}
                    }
                } else {
                    let mut a = [0u8; 8];
                    a.copy_from_slice(val);
                    put(rows, rw, col, g.number(f64::from_le_bytes(a), xf))?;
                }
            }
            MERGEDCELLS => {
                let n = r.u16()? as usize;
                for _ in 0..n.min(d.len().saturating_sub(2) / 8) {
                    let (r1, r2, c1, c2) = (r.u16()?, r.u16()?, r.u16()?, r.u16()?);
                    merges.push((
                        r1.min(r2) as u32 + 1,
                        c1.min(c2) as u32 + 1,
                        r1.max(r2) as u32 + 1,
                        c1.max(c2) as u32 + 1,
                    ));
                }
            }
            STRING => {
                if let Some((rw, col)) = pending.take() {
                    let s = xl_string(&mut r, g, 2)?;
                    put(rows, rw, col, s)?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let started = Instant::now();
    let cfb = Cfb::open_as(data, FMT)?;
    let stream = ["Workbook", "Book"]
        .into_iter()
        .find_map(|n| cfb.find(n).map(str::to_string))
        .ok_or_else(|| crate::malformed(FMT, "no Workbook stream"))?;
    let wb = cfb.read(&stream)?;
    let mut doc = Document::new(Format::Xls);
    doc.title = ole::summary_title(&cfb);
    let g = globals(&wb, &mut doc)?;
    let mut cells = 0usize;
    let mut first_err: Option<Error> = None;
    for (i, (name, pos, dt)) in g.sheets.iter().enumerate() {
        let name = if name.trim().is_empty() {
            format!("Sheet{}", i + 1)
        } else {
            name.clone()
        };
        if *dt != 0 {
            debug!(sheet = %name, kind = dt, "chart, macro or module sheet skipped");
            continue;
        }
        let mut rows = Rows::new();
        let mut merges = Vec::new();
        if let Err(e) = sheet(&wb, *pos, &g, &mut cells, &mut rows, &mut merges) {
            if rows.is_empty() {
                doc.warn(format!("sheet {name} skipped: {e}"));
                first_err.get_or_insert(e);
                continue;
            }
            doc.warn(format!(
                "sheet {name} is damaged; kept {} rows: {e}",
                rows.len()
            ));
        }
        if rows.is_empty() {
            debug!(sheet = %name, "empty sheet");
            continue;
        }
        let fills = grid::fill_sheet_merges(&mut rows, &merges);
        let cols = emit_sheet(&mut doc, &name, &rows, &fills);
        info!(sheet = %name, rows = rows.len(), cols, merged_ranges = merges.len(), merged_cells = fills.len(), "xls sheet read");
    }
    if doc.segments.is_empty() {
        if let Some(e) = first_err {
            return Err(e);
        }
    }
    info!(
        format = FMT,
        bytes = data.len(),
        biff = if g.biff8 { 8 } else { 5 },
        codepage = g.codepage,
        sheets = g.sheets.len(),
        shared_strings = g.sst.len(),
        cells,
        segments = doc.segments.len(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "xls read"
    );
    Ok(doc)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merged_cells_fill_the_range_and_mark_the_copies() {
        use crate::test_fixtures as fx;
        let mut book = fx::XlsBook {
            codepage: Some(1200),
            xf_fmts: vec![0],
            sst_limit: 8224,
            ..fx::XlsBook::default()
        };
        let mut cells = Vec::new();
        for (r, row) in [
            ["부서", "이름"],
            ["영업부", "김철수"],
            ["", "이영희"],
            ["", "박민수"],
        ]
        .iter()
        .enumerate()
        {
            for (c, v) in row.iter().enumerate() {
                if !v.is_empty() {
                    cells.extend(fx::xls_label(r as u16, c as u16, v, None));
                }
            }
        }
        // A2:A4 (0-based rows 1..=3, column 0).
        let mut d = 1u16.to_le_bytes().to_vec();
        for v in [1u16, 3, 0, 0] {
            d.extend_from_slice(&v.to_le_bytes());
        }
        cells.extend(fx::biff(MERGEDCELLS, &d));
        book.sheets.push(("Org".to_string(), None, cells));
        let doc = convert(&fx::xls_book(&book)).unwrap();
        let seg = &doc.segments[0];
        assert_eq!(
            seg.as_text().unwrap(),
            "부서,이름\n영업부,김철수\n영업부,이영희\n영업부,박민수"
        );
        let at: Vec<(u32, u32)> = seg.fills.iter().map(|f| (f.line, f.col)).collect();
        assert_eq!(at, [(2, 0), (3, 0)]);
    }

    #[test]
    fn rk_numbers_decode() {
        assert_eq!(rk((42 << 2) | 2), 42.0);
        assert_eq!(rk((1234 << 2) | 3), 12.34);
        let bits = (1.5f64.to_bits() >> 32) as u32;
        assert_eq!(rk(bits), 1.5);
        assert_eq!(rk(((-7i32 << 2) as u32) | 2), -7.0);
    }
}
