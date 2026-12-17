//! Merged table cells laid out on a grid. A cell that spans rows or columns (HTML
//! `rowspan`/`colspan`, DOCX `gridSpan`/`vMerge`, XLSX `mergeCells`, XLS `MERGEDCELLS`,
//! ODS and ODT `number-rows-spanned`/`number-columns-spanned`) repeats its value in
//! every cell it covers, so no value lands under another column's header. Each repeat
//! is recorded as a [`Fill`], so a reader can cite the merged range's first cell
//! instead of the copy.

use std::collections::BTreeMap;

use serde::Serialize;

/// Where a filled cell's value is written: the cell above it or the cell to its left.
/// That cell may be filled too; the chain ends at the merged range's top-left cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FillFrom {
    Above,
    Left,
}

/// A cell a merged range covers, holding the range's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Fill {
    /// 0-based line of the segment's text on which the cell's row starts.
    pub line: u32,
    /// 0-based column of the cell in its row.
    pub col: u32,
    pub from: FillFrom,
}

/// Most columns one cell spans and most rows (HTML's own limits), and the widest row
/// a span may build.
pub(crate) const MAX_COLSPAN: u32 = 1000;
pub(crate) const MAX_ROWSPAN: u32 = 65_534;
const MAX_ROW_WIDTH: usize = 4096;
/// Most cells the merged ranges of one sheet fill.
const MAX_SHEET_FILLS: usize = 1_000_000;

/// A span attribute (`rowspan="3"`): 1 when absent, zero or unreadable.
pub(crate) fn span(v: Option<&str>, max: u32) -> u32 {
    v.and_then(|s| s.trim().parse::<u32>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(1)
        .min(max)
}

/// The rows of one table whose cells span rows and columns, laid out one row at a time
/// in source order (HTML, ODT).
#[derive(Debug, Default)]
pub(crate) struct SpanGrid {
    /// Per column: how many more rows the cell above covers, and its value.
    below: Vec<Option<(u32, String)>>,
}

impl SpanGrid {
    /// Places one row of `(text, rowspan, colspan)` cells. Returns the row as wide as
    /// its cells and the spans from above cover, and the columns filled from a span
    /// (blank values are repeated but not marked).
    pub(crate) fn row(
        &mut self,
        cells: Vec<(String, u32, u32)>,
    ) -> (Vec<String>, Vec<(u32, FillFrom)>) {
        let mut out: Vec<String> = Vec::with_capacity(cells.len());
        let mut fills = Vec::new();
        let mut cells = cells.into_iter();
        while out.len() < MAX_ROW_WIDTH {
            let col = out.len();
            if let Some(slot) = self.below.get_mut(col).filter(|s| s.is_some()) {
                let (left, v) = slot.as_mut().unwrap();
                *left -= 1;
                let v = if *left == 0 {
                    slot.take().unwrap().1
                } else {
                    v.clone()
                };
                if !v.trim().is_empty() {
                    fills.push((col as u32, FillFrom::Above));
                }
                out.push(v);
                continue;
            }
            let Some((text, rs, cs)) = cells.next() else {
                // A span from above may still cover a column past this row's last cell.
                if self.below.iter().skip(col).any(Option::is_some) {
                    out.push(String::new());
                    continue;
                }
                break;
            };
            let (rs, cs) = (rs.clamp(1, MAX_ROWSPAN), cs.clamp(1, MAX_COLSPAN));
            let blank = text.trim().is_empty();
            for k in 0..cs as usize {
                let c = col + k;
                if c >= MAX_ROW_WIDTH {
                    break;
                }
                if k > 0 {
                    // A colspan running into a rowspan from above hides it in this row.
                    if let Some(Some((left, _))) = self.below.get_mut(c) {
                        *left -= 1;
                        if *left == 0 {
                            self.below[c] = None;
                        }
                    }
                    if !blank {
                        fills.push((c as u32, FillFrom::Left));
                    }
                }
                if rs > 1 {
                    if self.below.len() <= c {
                        self.below.resize(c + 1, None);
                    }
                    self.below[c] = Some((rs - 1, text.clone()));
                }
                out.push(text.clone());
            }
        }
        (out, fills)
    }
}

/// A sheet's cells, 1-based `row -> col -> value`.
pub(crate) type SheetRows = BTreeMap<u32, BTreeMap<u32, String>>;
/// Filled cells of a sheet by `(row, col)`.
pub(crate) type SheetFills = BTreeMap<(u32, u32), FillFrom>;

/// Copies each merged range's value (its top-left cell, 1-based inclusive
/// `(row1, col1, row2, col2)`) into the other cells it covers, within the rows and
/// columns the sheet uses, as the spreadsheet shows them. A range whose first cell is
/// blank fills nothing.
pub(crate) fn fill_sheet_merges(
    rows: &mut SheetRows,
    ranges: &[(u32, u32, u32, u32)],
) -> SheetFills {
    let mut fills = SheetFills::new();
    let Some(&max_row) = rows.keys().next_back() else {
        return fills;
    };
    let max_col = rows
        .values()
        .filter_map(|r| r.keys().next_back())
        .copied()
        .max()
        .unwrap_or(1);
    for &(r1, c1, r2, c2) in ranges {
        let (r2, c2) = (r2.min(max_row), c2.min(max_col));
        let Some(v) = rows
            .get(&r1)
            .and_then(|r| r.get(&c1))
            .filter(|v| !v.trim().is_empty())
            .cloned()
        else {
            continue;
        };
        for r in r1..=r2 {
            for c in c1..=c2 {
                if (r, c) == (r1, c1) {
                    continue;
                }
                if fills.len() >= MAX_SHEET_FILLS {
                    tracing::warn!(cells = fills.len(), "merged range fill capped");
                    return fills;
                }
                rows.entry(r).or_default().insert(c, v.clone());
                let from = if r > r1 {
                    FillFrom::Above
                } else {
                    FillFrom::Left
                };
                fills.insert((r, c), from);
            }
        }
    }
    fills
}

#[cfg(test)]
mod tests {
    use super::*;

    fn c(t: &str, rs: u32, cs: u32) -> (String, u32, u32) {
        (t.to_string(), rs, cs)
    }

    #[test]
    fn rowspan_and_colspan_fill_every_covered_cell() {
        let mut g = SpanGrid::default();
        let (r0, f0) = g.row(vec![c("지역", 2, 1), c("2023", 1, 2), c("2024", 1, 2)]);
        assert_eq!(r0, ["지역", "2023", "2023", "2024", "2024"]);
        assert_eq!(f0, [(2, FillFrom::Left), (4, FillFrom::Left)]);
        let (r1, f1) = g.row(vec![
            c("매출", 1, 1),
            c("이익", 1, 1),
            c("매출", 1, 1),
            c("이익", 1, 1),
        ]);
        assert_eq!(r1, ["지역", "매출", "이익", "매출", "이익"]);
        assert_eq!(f1, [(0, FillFrom::Above)]);
        let (r2, f2) = g.row(vec![c("서울", 1, 1), c("100", 1, 1)]);
        assert_eq!(r2, ["서울", "100"]);
        assert!(f2.is_empty());
    }

    #[test]
    fn a_span_from_above_past_the_last_cell_keeps_its_column() {
        let mut g = SpanGrid::default();
        g.row(vec![c("a", 1, 1), c("b", 1, 1), c("x", 3, 1)]);
        let (r, f) = g.row(vec![c("c", 1, 1)]);
        assert_eq!(r, ["c", "", "x"]);
        assert_eq!(f, [(2, FillFrom::Above)]);
        let (r, _) = g.row(vec![c("d", 1, 1), c("e", 1, 1)]);
        assert_eq!(r, ["d", "e", "x"]);
        let (r, f) = g.row(vec![c("f", 1, 1)]);
        assert_eq!(r, ["f"]);
        assert!(f.is_empty());
    }

    #[test]
    fn sheet_merges_fill_within_the_used_cells() {
        let mut rows = SheetRows::new();
        for (r, cells) in [
            (1, vec!["부서", "이름"]),
            (2, vec!["영업부", "김철수"]),
            (3, vec!["", "이영희"]),
        ] {
            for (i, v) in cells.into_iter().enumerate() {
                if !v.is_empty() {
                    rows.entry(r)
                        .or_default()
                        .insert(i as u32 + 1, v.to_string());
                }
            }
        }
        // A2:A9 runs past the last used row; B1:C1 past the last used column.
        let fills = fill_sheet_merges(&mut rows, &[(2, 1, 9, 1), (1, 2, 1, 3)]);
        assert_eq!(rows[&3][&1], "영업부");
        assert_eq!(fills.len(), 1);
        assert_eq!(fills[&(3, 1)], FillFrom::Above);
        assert!(!rows.contains_key(&4));
        assert_eq!(span(Some("0"), MAX_ROWSPAN), 1);
        assert_eq!(span(Some("5000"), MAX_COLSPAN), MAX_COLSPAN);
    }
}
