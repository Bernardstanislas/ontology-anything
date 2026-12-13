//! Reading-order layout for one PDF page.
//!
//! `pdf-extract` writes text in content-stream order and decides spaces from its own width
//! guess, which breaks on pages whose producer paints lines across columns, on fonts
//! whose space glyph decodes to a control character (Chrome's Type3 fonts) or whose
//! widths it misreads, and on tables, whose cells come out as one run of words. Here we keep its glyph decoding but take each
//! glyph's position, then rebuild the page:
//!
//! 1. glyphs → words, splitting on space glyphs and on gaps wider than a fraction of the
//!    font size;
//! 2. words → fragments: runs of words on one baseline closer than about one em;
//! 3. columns first: margin line numbers (review copies) are dropped, and gutters that
//!    long prose lines never cross split the page into bands, so a table inside one
//!    column of a two-column paper never takes in the other column's lines;
//! 4. inside each band, rows of short fragments that line up → a table, rendered
//!    `cell | cell | cell`, unless a figure caption follows them (labels of a diagram);
//! 5. everything else is cut recursively (XY-cut): a vertical gutter that runs the full
//!    height of a region splits it into columns read left to right, otherwise the widest
//!    horizontal gap splits it top to bottom.

use pdf_extract::{MediaBox, OutputDev, OutputError, Transform};
use tracing::{debug, trace};
use unicode_normalization::UnicodeNormalization;

/// A gap wider than this many font sizes between two glyphs starts a new word.
const WORD_GAP: f64 = 0.16;
/// A gap wider than this many font sizes between two words starts a new fragment.
const FRAGMENT_GAP: f64 = 1.0;
/// A vertical gutter must be at least this many median font sizes wide.
const GUTTER: f64 = 0.9;
/// Tables have short cells: at most this many words per cell on average.
const TABLE_WORDS_PER_CELL: f64 = 3.0;
/// Inside a table, a gap wider than this many font sizes separates two cells.
const TABLE_CELL_GAP: f64 = 0.5;
/// A table has a header and at least two body rows.
const MIN_TABLE_ROWS: usize = 3;
/// A line of running text is at least this many font sizes wide.
const PROSE_WIDTH: f64 = 8.0;
/// A column runs on while its lines are no more than this many font sizes apart.
const COLUMN_BREAK: f64 = 4.0;
/// A stack of margin numbers needs this many lines to count as line numbering.
const MIN_LINE_NUMBERS: usize = 5;
/// Upright CJK glyphs stacked at one x make a vertical column from this many glyphs on.
const MIN_STACK: usize = 3;
/// In a stacked column the usual step down is at most this many font sizes (a table of
/// one-character cells has taller rows).
const STACK_STEP: f64 = 1.35;
/// Ruby (furigana) is set at most this fraction of the size of the text it reads.
const RUBY_SIZE: f64 = 0.6;
/// Ruby over horizontal text stands on a baseline this many body font sizes above the
/// body's (the body glyphs' ascent, give or take the font). A line of small print set
/// above body text with ordinary leading sits further up, a superscript lower.
const RUBY_RISE: std::ops::RangeInclusive<f64> = 0.6..=1.1;
/// Ruby under horizontal text (`ruby-position: under`) hangs on a baseline this many body
/// font sizes below the body's: the body's descent plus the ruby's own ascent. A note set
/// under a line with ordinary leading hangs lower, a subscript higher.
const RUBY_DROP: std::ops::RangeInclusive<f64> = 0.35..=0.9;
/// Chrome centres ruby on its base: under the line, a run whose middle is further than
/// this many body sizes from the middle of the glyphs it covers is not ruby.
const RUBY_CENTRED: f64 = 0.2;
/// A CJK glyph wider than this many font sizes has a misread width.
const CJK_MAX_WIDTH: f64 = 1.5;
/// Ruby longer than its base overhangs a column's first or last glyph by up to this many
/// of the column's font sizes.
const EDGE: f64 = 2.0;
/// Fewer vertical glyphs than this on a horizontal page are a stamp, read as rotated text.
const MIN_VERTICAL_GLYPHS: usize = 4;

#[derive(Debug, Clone)]
struct Glyph {
    x: f64,
    y: f64,
    w: f64,
    size: f64,
    text: String,
}

/// Collects positioned glyphs for one page through `pdf-extract`'s output device.
#[derive(Default)]
pub(crate) struct Collector {
    flip_y: f64,
    glyphs: Vec<Glyph>,
    right: f64,
    /// Vertical writing (`pdf_vertical` turns each glyph a quarter clockwise), on the
    /// page turned back: x runs down a column, y runs from the rightmost column leftwards.
    vertical: Vec<Glyph>,
    /// Text not running left to right (margin stamps, rotated labels), in stream order.
    rotated: String,
    /// Columns of the last table on the previous page.
    pub(crate) carry: Option<TableSlots>,
}

impl OutputDev for Collector {
    fn begin_page(
        &mut self,
        _n: u32,
        media_box: &MediaBox,
        _art: Option<(f64, f64, f64, f64)>,
    ) -> Result<(), OutputError> {
        self.flip_y = media_box.ury;
        self.right = media_box.urx;
        Ok(())
    }
    fn end_page(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn output_character(
        &mut self,
        trm: &Transform,
        width: f64,
        _spacing: f64,
        font_size: f64,
        ch: &str,
    ) -> Result<(), OutputError> {
        let scale = (trm.m11 * trm.m22 - trm.m12 * trm.m21).abs().sqrt();
        let size = (font_size * scale).abs();
        if !size.is_finite() || size <= 0.0 || ch.is_empty() {
            return Ok(());
        }
        // Some producers leave widths out of the font (Chrome subsets, Quartz `W` ranges
        // that `pdf-extract` skips); half an em is closer than zero for those glyphs.
        // Chrome's synthetic-bold and ruby subsets of 2048-unit fonts come out about two
        // ems wide; one CJK character never is, so it gets its one em back.
        let w = if width > CJK_MAX_WIDTH && is_cjk(ch) {
            size
        } else if width > 0.0 {
            width * size
        } else {
            0.5 * size
        };
        let turned = trm.m11.abs() < 0.1 * scale
            && trm.m22.abs() < 0.1 * scale
            && trm.m12 < 0.0
            && trm.m21 > 0.0;
        if turned {
            // The origin is the top centre of the glyph; a column advances one em down.
            self.vertical.push(Glyph {
                x: self.flip_y - trm.m32,
                y: self.right - trm.m31 + 0.5 * size,
                w: size,
                size,
                text: normalize(ch),
            });
            return Ok(());
        }
        let upright = trm.m11 > 0.0
            && trm.m22 > 0.0
            && trm.m12.abs() < 0.1 * trm.m11
            && trm.m21.abs() < 0.1 * trm.m22;
        if !upright {
            let t = normalize(ch);
            if t.trim().is_empty() {
                if !self.rotated.ends_with(' ') {
                    self.rotated.push(' ');
                }
            } else {
                self.rotated.push_str(&t);
            }
            return Ok(());
        }
        self.glyphs.push(Glyph {
            x: trm.m31,
            y: self.flip_y - trm.m32,
            w,
            size,
            text: normalize(ch),
        });
        Ok(())
    }
    fn begin_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_word(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
    fn end_line(&mut self) -> Result<(), OutputError> {
        Ok(())
    }
}

/// Unfolds typographic ligatures (ﬁ → fi) so words match what a reader typed.
fn normalize(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{FB00}' => out.push_str("ff"),
            '\u{FB01}' => out.push_str("fi"),
            '\u{FB02}' => out.push_str("fl"),
            '\u{FB03}' => out.push_str("ffi"),
            '\u{FB04}' => out.push_str("ffl"),
            '\u{FB05}' | '\u{FB06}' => out.push_str("st"),
            // Chrome maps the space glyph of CID fonts to U+0001 in its ToUnicode.
            c if c == '\u{00A0}' || c.is_control() => out.push(' '),
            // Vertical presentation forms (︒ ︑ ︵, from fonts' `vert` glyphs) read as
            // the punctuation they stand for.
            c if matches!(c, '\u{FE10}'..='\u{FE19}' | '\u{FE30}'..='\u{FE48}') => {
                out.extend(std::iter::once(c).nfkc())
            }
            c => out.push(c),
        }
    }
    out
}

#[derive(Debug, Clone)]
struct Word {
    x0: f64,
    x1: f64,
    y: f64,
    size: f64,
    text: String,
}

#[derive(Debug, Clone)]
struct Frag {
    x0: f64,
    x1: f64,
    /// Top and bottom of the text box (y grows downwards).
    top: f64,
    bottom: f64,
    y: f64,
    size: f64,
    words: usize,
    text: String,
    /// Word boxes (x0, x1, text), kept so table cells can be split on narrower gaps.
    spans: Vec<(f64, f64, String)>,
}

/// A block placed on the page: plain text lines or a table, with its bounding box.
#[derive(Debug, Clone)]
struct Block {
    x0: f64,
    x1: f64,
    top: f64,
    bottom: f64,
    size: f64,
    lines: Vec<(f64, String)>,
    table: bool,
    /// Column x-ranges of a table (empty for text), carried to the next page so a table
    /// that continues there without its header row is still read as rows.
    slots: Vec<(f64, f64)>,
}

/// Column x-ranges of the last table on a page.
pub(crate) type TableSlots = Vec<(f64, f64)>;

impl Collector {
    pub(crate) fn has_text(&self) -> bool {
        self.glyphs
            .iter()
            .chain(&self.vertical)
            .any(|g| !g.text.trim().is_empty())
            || !self.rotated.trim().is_empty()
    }

    /// Lays the page out in reading order. Paragraphs are separated by a blank line and
    /// table rows are written as `cell | cell`.
    ///
    /// Vertical writing is read column by column from the right, even when the page holds
    /// more horizontal text; horizontal text goes before it when it stands above the
    /// columns (a title), after it otherwise. A few vertical glyphs (a stamp) join the
    /// rotated text.
    #[cfg(test)]
    pub(crate) fn text(self) -> String {
        self.text_and_table().0
    }

    /// [`Self::text`] and the columns of the page's last table, for the next page.
    pub(crate) fn text_and_table(self) -> (String, Option<TableSlots>) {
        if tracing::enabled!(tracing::Level::TRACE) {
            for g in self.glyphs.iter().chain(&self.vertical) {
                trace!(x = g.x, y = g.y, w = g.w, size = g.size, text = %g.text, "glyph");
            }
        }
        let mut rotated = self.rotated;
        let carry = self.carry;
        let mut last_table = None;
        let (mut glyphs, mut vertical) = (self.glyphs, self.vertical);
        let stacked = stacked_columns(&mut glyphs, &vertical, self.right);
        if !stacked.is_empty() {
            join_columns(&mut vertical, stacked);
        }
        drop_horizontal_ruby(&mut glyphs);
        let inked = vertical
            .iter()
            .filter(|g| !g.text.trim().is_empty())
            .count();
        let parts = if inked >= MIN_VERTICAL_GLYPHS || vertical.len() > glyphs.len() {
            widen_to_pitch(&mut vertical);
            let top = vertical.iter().map(|g| g.x).fold(f64::INFINITY, f64::min);
            let (above, below): (Vec<Glyph>, Vec<Glyph>) =
                glyphs.into_iter().partition(|g| g.y < top);
            debug!(
                vertical = vertical.len(),
                above = above.len(),
                below = below.len(),
                "pdf page in vertical writing"
            );
            vec![
                lay_out(above, None).0,
                lay_out(vertical, None).0,
                lay_out(below, None).0,
            ]
        } else {
            for g in &vertical {
                rotated.push_str(if g.text.trim().is_empty() {
                    " "
                } else {
                    &g.text
                });
            }
            let (text, table) = lay_out(glyphs, carry.as_deref());
            last_table = table;
            vec![text]
        };
        let rotated = rotated.split_whitespace().collect::<Vec<_>>().join(" ");
        let text = parts
            .into_iter()
            .chain([rotated])
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("\n\n");
        (text, last_table)
    }
}

/// Whether a glyph is one CJK character drawn upright in vertical writing.
fn is_cjk(text: &str) -> bool {
    let mut cs = text.chars();
    matches!((cs.next(), cs.next()), (Some(c), None) if matches!(c,
        '\u{1100}'..='\u{11FF}'
        // Radicals: some ToUnicode maps send ideographs there (folded later).
        | '\u{2E80}'..='\u{2FDF}'
        | '\u{3000}'..='\u{30FF}'
        | '\u{3130}'..='\u{318F}'
        | '\u{3400}'..='\u{4DBF}'
        | '\u{4E00}'..='\u{9FFF}'
        | '\u{AC00}'..='\u{D7AF}'
        | '\u{F900}'..='\u{FAFF}'
        | '\u{FF00}'..='\u{FFEF}'
        | '\u{20000}'..='\u{3FFFF}'))
}

/// Punctuation that stands in a column as a glyph of its own: vertical presentation forms
/// (︵ ︶ ︒) come out folded to `(` `)` `。`, so they are no longer CJK by their code.
fn is_column_mark(text: &str) -> bool {
    let mut cs = text.chars();
    matches!((cs.next(), cs.next()), (Some(c), None)
        if c.is_ascii_punctuation() || matches!(c, '\u{2010}'..='\u{2027}'))
}

/// Finds vertical writing drawn without a vertical font: Chrome (`writing-mode:
/// vertical-rl`) shows each CJK glyph upright on its own, one under the other, on an
/// Identity-H font. A run of at least [`MIN_STACK`] such glyphs at one centre x, about one
/// em apart, none touching a glyph beside it on its baseline (which horizontal text on a
/// character grid always does), is a column, unless most of its glyphs share a baseline
/// with a horizontal word (a table's column of one-character cells). Digits and Latin
/// turned sideways in the column (`vertical`) bridge the gaps they fill. Once a page has
/// columns, shorter runs of two beside them (a two-character heading) are columns too.
/// The glyphs leave `glyphs` and come back in the coordinates of the turned page (see
/// [`Collector`]): `x` down the column, `y` from the right edge to the column's left edge.
fn stacked_columns(glyphs: &mut Vec<Glyph>, vertical: &[Glyph], right: f64) -> Vec<Glyph> {
    if !glyphs.iter().any(|g| is_cjk(&g.text)) {
        return Vec::new();
    }
    // Baselines: glyphs within a third of an em of the first one, sorted by x.
    let mut order: Vec<usize> = (0..glyphs.len()).collect();
    order.sort_by(|&a, &b| glyphs[a].y.total_cmp(&glyphs[b].y));
    let mut touching = vec![false; glyphs.len()];
    let mut beside_word = vec![false; glyphs.len()];
    let mut start = 0;
    while start < order.len() {
        let first = &glyphs[order[start]];
        let end = start
            + order[start..]
                .iter()
                .take_while(|&&i| (glyphs[i].y - first.y).abs() < 0.35 * first.size)
                .count();
        let mut line = order[start..end].to_vec();
        line.sort_by(|&a, &b| glyphs[a].x.total_cmp(&glyphs[b].x));
        for pair in line.windows(2) {
            let (l, r) = (&glyphs[pair[0]], &glyphs[pair[1]]);
            // Ruby (furigana) beside a column can sit on a body glyph's baseline; a
            // glyph of another size is no grid neighbour.
            if l.size.min(r.size) < RUBY_SIZE * l.size.max(r.size) {
                continue;
            }
            if r.x - (l.x + l.w.min(l.size)) < 0.25 * l.size.max(r.size) {
                touching[pair[0]] = true;
                touching[pair[1]] = true;
            }
        }
        if line.iter().any(|&i| touching[i]) {
            for &i in &line {
                beside_word[i] = true;
            }
        }
        start = end;
    }
    // Widths are clamped to an em: `pdf-extract` misreads some (Chrome's synthetic bold).
    let centre = |g: &Glyph| g.x + 0.5 * g.w.min(g.size);
    let mut cand: Vec<usize> = (0..glyphs.len())
        .filter(|&i| !touching[i] && (is_cjk(&glyphs[i].text) || is_column_mark(&glyphs[i].text)))
        .collect();
    cand.sort_by(|&a, &b| {
        centre(&glyphs[a])
            .total_cmp(&centre(&glyphs[b]))
            .then(glyphs[a].y.total_cmp(&glyphs[b].y))
    });
    // Digits and Latin that may be combined upright (tate-chu-yoko) inside a column.
    let short: Vec<usize> = (0..glyphs.len())
        .filter(|&k| !is_cjk(&glyphs[k].text) && !glyphs[k].text.trim().is_empty())
        .collect();
    let em = median(cand.iter().map(|&i| glyphs[i].size).collect());
    // Sideways glyphs as (centre x on the page, top), y growing downwards.
    let sideways: Vec<(f64, f64)> = vertical
        .iter()
        .filter(|g| !g.text.trim().is_empty())
        .map(|g| (right - g.y + 0.5 * g.size, g.x))
        .collect();
    // Whether sideways glyphs of the column at `c` fill the gap between baselines a and b.
    let bridged = |c: f64, a: &Glyph, b: &Glyph| {
        let (top, bottom) = (a.y - 0.2 * a.size, b.y - 0.7 * b.size);
        sideways
            .iter()
            .any(|&(x, t)| (x - c).abs() < 0.6 * a.size && t >= top && t <= bottom)
    };
    // Columns: candidates sharing a centre x, then runs about one em apart down them.
    let mut cols: Vec<Col> = Vec::new();
    let mut used = vec![false; glyphs.len()];
    for min_stack in [MIN_STACK, 2] {
        // The first pass looks everywhere; short columns only next to the long ones.
        let area = if min_stack == MIN_STACK {
            (
                f64::NEG_INFINITY,
                f64::INFINITY,
                f64::NEG_INFINITY,
                f64::INFINITY,
            )
        } else if cols.is_empty() {
            break;
        } else {
            cols.iter().fold(
                (
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                    f64::INFINITY,
                    f64::NEG_INFINITY,
                ),
                |(l, r, t, b), c| {
                    (
                        l.min(c.centre - 4.5 * em),
                        r.max(c.centre + 4.5 * em),
                        t.min(c.top - 2.0 * em),
                        b.max(c.bottom),
                    )
                },
            )
        };
        let cand: Vec<usize> = cand.iter().copied().filter(|&i| !used[i]).collect();
        let mut start = 0;
        while start < cand.len() {
            let c0 = centre(&glyphs[cand[start]]);
            let end = start
                + cand[start..]
                    .iter()
                    .take_while(|&&i| centre(&glyphs[i]) - c0 < 0.2 * glyphs[i].size)
                    .count();
            let mut col = cand[start..end].to_vec();
            col.sort_by(|&a, &b| glyphs[a].y.total_cmp(&glyphs[b].y));
            start = end;
            if !(area.0..=area.1).contains(&c0) {
                continue;
            }
            // Steps between neighbours in font sizes: `Some(None)` when sideways glyphs
            // fill the gap, `None` when the gap breaks the run.
            let gap = |k: usize| {
                let (l, g) = (&glyphs[col[k - 1]], &glyphs[col[k]]);
                let size = l.size.max(g.size);
                // Em cells of combined digits between them lengthen the step.
                let d = g.y
                    - l.y
                    - g.size * tcy_cells(glyphs, &short, centre(g), l.y, g.y, g.size) as f64;
                let filled = bridged(c0, l, g);
                if (0.8 * size..=2.2 * size).contains(&d) && !filled {
                    Some(Some(d / g.size))
                } else if d > 0.8 * size && d <= 12.0 * size && filled {
                    Some(None)
                } else {
                    None
                }
            };
            // Runs of glyphs about one em apart; the column is real once one run is long
            // and tight enough, and not a table column beside horizontal words.
            let mut accepted = vec![false; col.len()];
            let mut steps_seen: Vec<f64> = Vec::new();
            let mut any = false;
            let mut run_start = 0;
            for k in 1..=col.len() {
                if k < col.len() && gap(k).is_some() {
                    continue;
                }
                let run = &col[run_start..k];
                let cjk = run.iter().filter(|&&i| is_cjk(&glyphs[i].text)).count();
                let worded = run.iter().filter(|&&i| beside_word[i]).count();
                let (top, bottom) = (glyphs[run[0]].y, glyphs[run[run.len() - 1]].y);
                if cjk >= min_stack && 2 * worded <= run.len() && bottom >= area.2 && top <= area.3
                {
                    let steps: Vec<Option<f64>> =
                        (run_start + 1..k).map(|j| gap(j).flatten()).collect();
                    // A gap the sideways glyphs fill counts as a usual step.
                    if median(steps.iter().map(|s| s.unwrap_or(1.0)).collect()) <= STACK_STEP {
                        accepted[run_start..k].fill(true);
                        steps_seen.extend(steps.into_iter().flatten());
                        any = true;
                    }
                }
                run_start = k;
            }
            if !any {
                continue;
            }
            // Short pieces of the same column (cut by digits or Latin drawn sideways) join it.
            loop {
                let mut grew = false;
                for k in 0..col.len() {
                    if accepted[k] {
                        continue;
                    }
                    let g = &glyphs[col[k]];
                    let near = [k.checked_sub(1), Some(k + 1)]
                        .into_iter()
                        .flatten()
                        .filter(|&j| j < col.len() && accepted[j])
                        .any(|j| (glyphs[col[j]].y - g.y).abs() <= 8.0 * g.size);
                    if near {
                        accepted[k] = true;
                        grew = true;
                    }
                }
                if !grew {
                    break;
                }
            }
            // The usual advance down the column, so neighbours join into words.
            let step = steps_seen.iter().copied().fold(f64::INFINITY, f64::min);
            let step = if step.is_finite() { step } else { 1.0 };
            let members: Vec<usize> = col
                .iter()
                .zip(&accepted)
                .filter(|(_, &a)| a)
                .map(|(&i, _)| i)
                .collect();
            for &k in &members {
                used[k] = true;
            }
            let n = members.len() as f64;
            let ys = members.iter().map(|&k| glyphs[k].y);
            cols.push(Col {
                centre: members.iter().map(|&k| centre(&glyphs[k])).sum::<f64>() / n,
                size: median(members.iter().map(|&k| glyphs[k].size).collect()),
                top: ys.clone().fold(f64::INFINITY, f64::min),
                bottom: ys.fold(f64::NEG_INFINITY, f64::max),
                step,
                members,
            });
        }
    }
    // Ruby: glyphs at most `RUBY_SIZE` of a column's size right beside it, along its
    // length. A run of them may have stacked into a column of its own.
    let beside = |c: &Col, mid: f64, size: f64, y: f64| {
        let d = (mid - c.centre).abs();
        size <= RUBY_SIZE * c.size
            && d >= 0.5 * c.size
            && d <= 0.5 * (c.size + size) + 0.35 * c.size
            && (c.top - EDGE * c.size..=c.bottom + EDGE * c.size).contains(&y)
    };
    let is_ruby: Vec<bool> = cols
        .iter()
        .map(|r| {
            cols.iter().any(|c| {
                beside(c, r.centre, r.size, r.top) && beside(c, r.centre, r.size, r.bottom)
            })
        })
        .collect();
    let mut drop = vec![false; glyphs.len()];
    for (c, _) in cols.iter().zip(&is_ruby).filter(|(_, &r)| r) {
        for &k in &c.members {
            drop[k] = true;
        }
    }
    let body: Vec<&Col> = cols
        .iter()
        .zip(&is_ruby)
        .filter(|(_, &r)| !r)
        .map(|(c, _)| c)
        .collect();
    let mut taken = vec![false; glyphs.len()];
    for c in &body {
        for &k in &c.members {
            taken[k] = true;
        }
    }
    for (k, g) in glyphs.iter().enumerate() {
        if !taken[k] && is_cjk(&g.text) && body.iter().any(|c| beside(c, centre(g), g.size, g.y)) {
            drop[k] = true;
        }
    }
    let mut out = Vec::new();
    let mut tcy = 0;
    for c in &body {
        let left = c.centre - 0.5 * c.size;
        // Ruby longer than its base spreads the base glyphs apart: no word gap there.
        let ruby: Vec<(f64, f64)> = (0..glyphs.len())
            .filter(|&k| drop[k] && beside(c, centre(&glyphs[k]), glyphs[k].size, glyphs[k].y))
            .map(|k| (glyphs[k].y - glyphs[k].size, glyphs[k].y))
            .collect();
        let top = |g: &Glyph| g.y - 0.88 * g.size;
        for (m, &k) in c.members.iter().enumerate() {
            let g = &glyphs[k];
            let mut w = c.step * g.size;
            if let Some(&next) = c.members.get(m + 1) {
                let (a, b) = (top(g), top(&glyphs[next]));
                if ruby.iter().any(|&(r0, r1)| r0 < b && r1 > a) {
                    w = w.max(b - a);
                }
            }
            out.push(Glyph {
                // The top of the glyph's em box: its baseline less the ascent.
                x: top(g),
                y: right - left,
                w,
                size: g.size,
                text: g.text.clone(),
            });
        }
        // Tate-chu-yoko (`text-combine-upright`): two to four digits or letters set side
        // by side, upright, in one em cell of the column. They read as one character.
        let mut cell: Vec<usize> = (0..glyphs.len())
            .filter(|&k| {
                let g = &glyphs[k];
                !taken[k]
                    && !drop[k]
                    && !is_cjk(&g.text)
                    && !g.text.trim().is_empty()
                    && g.x >= c.centre - 0.75 * c.size
                    && g.x + g.w.min(g.size) <= c.centre + 0.75 * c.size
                    && (c.top - 1.5 * c.size..=c.bottom + 1.5 * c.size).contains(&g.y)
            })
            .collect();
        cell.sort_by(|&a, &b| glyphs[a].y.total_cmp(&glyphs[b].y));
        for run in cell.chunk_by(|&a, &b| (glyphs[b].y - glyphs[a].y).abs() < 0.35 * c.size) {
            if run.len() > 4 {
                continue;
            }
            let mut run = run.to_vec();
            run.sort_by(|&a, &b| glyphs[a].x.total_cmp(&glyphs[b].x));
            let y = run.iter().map(|&k| glyphs[k].y).sum::<f64>() / run.len() as f64;
            out.push(Glyph {
                // Digits stand on the baseline, about three quarters of an em high.
                x: y - 0.75 * c.size,
                y: right - left,
                w: c.step * c.size,
                size: c.size,
                text: run.iter().map(|&k| glyphs[k].text.as_str()).collect(),
            });
            for k in run {
                taken[k] = true;
            }
            tcy += 1;
        }
    }
    let ruby = drop.iter().filter(|&&d| d).count();
    if !out.is_empty() || ruby > 0 {
        let mut k = 0;
        glyphs.retain(|_| {
            k += 1;
            !taken[k - 1] && !drop[k - 1]
        });
        debug!(
            stacked = out.len(),
            tcy,
            ruby,
            left = glyphs.len(),
            "pdf upright CJK glyphs stacked in vertical columns"
        );
    }
    out
}

/// Baselines of horizontal text: glyph indices sorted by x, with their baseline and the
/// median font size. Blank glyphs are left out.
struct Baseline {
    y: f64,
    size: f64,
    members: Vec<usize>,
}

fn baselines(glyphs: &[Glyph]) -> Vec<Baseline> {
    let mut order: Vec<usize> = (0..glyphs.len())
        .filter(|&k| !glyphs[k].text.trim().is_empty())
        .collect();
    order.sort_by(|&a, &b| glyphs[a].y.total_cmp(&glyphs[b].y));
    let mut out: Vec<Baseline> = Vec::new();
    for k in order {
        let g = &glyphs[k];
        match out.last_mut() {
            Some(b) if (g.y - b.y).abs() < 0.2 * g.size => b.members.push(k),
            _ => out.push(Baseline {
                y: g.y,
                size: 0.0,
                members: vec![k],
            }),
        }
    }
    for b in &mut out {
        b.members
            .sort_by(|&p, &q| glyphs[p].x.total_cmp(&glyphs[q].x));
        b.size = median(b.members.iter().map(|&k| glyphs[k].size).collect());
    }
    out
}

/// What a run of small glyphs could be read as, by its characters.
#[derive(Clone, Copy, PartialEq)]
enum RubyScript {
    /// Kana, hangul or bopomofo only: a reading, the way ruby is spelled.
    Reading,
    /// CJK with ideographs among them (ruby that spells a reading in kanji, or small print).
    Cjk,
    /// Pinyin: Latin letters on a baseline that carries tone marks (`None`), or, on a
    /// baseline with none, letters that split into this many pinyin syllables, all neutral
    /// tone (`de`, `men`, `le`), which must stand over as many ideographs.
    Pinyin(Option<usize>),
}

/// The script of a run of glyphs if ruby can be spelled that way: CJK punctuation never
/// stands in ruby, but notes and captions are full of it.
fn ruby_script(glyphs: &[Glyph], run: &[usize], pinyin_line: bool) -> Option<RubyScript> {
    let chars = || run.iter().flat_map(|&k| glyphs[k].text.chars());
    if run
        .iter()
        .all(|&k| is_cjk(&glyphs[k].text) || is_bopomofo(&glyphs[k].text))
    {
        if chars().any(is_cjk_punctuation) {
            return None;
        }
        let reading = chars().all(|c| {
            matches!(c, '\u{3041}'..='\u{30FF}' | '\u{1100}'..='\u{11FF}' | '\u{3130}'..='\u{318F}'
                | '\u{AC00}'..='\u{D7AF}' | '\u{3100}'..='\u{312F}' | '\u{31A0}'..='\u{31BF}'
                | '\u{02C7}' | '\u{02CA}' | '\u{02CB}' | '\u{02D9}')
        });
        return Some(if reading {
            RubyScript::Reading
        } else {
            RubyScript::Cjk
        });
    }
    // Pinyin capitalises proper nouns and a sentence's first word (`Běijīng`, `Àomén`),
    // one capital a word; two capitals in a row spell an acronym, not a reading.
    let letters = chars().all(|c| c.is_alphabetic() || c == '\'');
    let acronym = chars()
        .zip(chars().skip(1))
        .any(|(a, b)| a.is_uppercase() && b.is_uppercase());
    if !letters || acronym {
        return None;
    }
    if pinyin_line {
        return Some(RubyScript::Pinyin(None));
    }
    let word: String = chars().flat_map(char::to_lowercase).collect();
    pinyin_syllables(&word).map(|n| RubyScript::Pinyin(Some(n)))
}

/// How many pinyin syllables a toneless word splits into (`pengyou` is 2), or `None`
/// when it is not pinyin. Loose on which initials go with which finals: it only has to
/// tell pinyin from English words set small near Chinese.
fn pinyin_syllables(word: &str) -> Option<usize> {
    const INITIALS: [&str; 24] = [
        "zh", "ch", "sh", "b", "p", "m", "f", "d", "t", "n", "l", "g", "k", "h", "j", "q", "x",
        "r", "z", "c", "s", "y", "w", "",
    ];
    const FINALS: [&str; 36] = [
        "iang", "iong", "uang", "ueng", "ang", "eng", "ing", "ong", "iao", "ian", "uai", "uan",
        "van", "ai", "ei", "ao", "ou", "an", "en", "er", "ia", "ie", "iu", "in", "ua", "uo", "ui",
        "un", "ue", "ve", "vn", "a", "o", "e", "i", "u",
    ];
    let w: Vec<u8> = word
        .chars()
        .map(|c| match c {
            'ü' => 'v',
            c => c,
        })
        .map(|c| c as u32)
        .map(|c| u8::try_from(c).unwrap_or(0))
        .collect();
    if w.is_empty() || w.contains(&0) {
        return None;
    }
    // Fewest syllables that spell the word, split at apostrophes as written.
    let mut best: Vec<Option<usize>> = vec![None; w.len() + 1];
    best[0] = Some(0);
    for at in 0..w.len() {
        let Some(n) = best[at] else { continue };
        if w[at] == b'\'' {
            best[at + 1] = Some(best[at + 1].map_or(n, |m| m.min(n)));
            continue;
        }
        for i in INITIALS {
            if !w[at..].starts_with(i.as_bytes()) {
                continue;
            }
            for f in FINALS {
                // A syllable with no initial starts with a, o or e.
                if i.is_empty() && !matches!(f.as_bytes()[0], b'a' | b'o' | b'e') {
                    continue;
                }
                let end = at + i.len() + f.len();
                if w[at + i.len()..].starts_with(f.as_bytes()) {
                    best[end] = Some(best[end].map_or(n + 1, |m| m.min(n + 1)));
                }
            }
        }
    }
    best[w.len()].filter(|&n| n > 0)
}

/// Bopomofo (zhuyin) and its tone marks, set as ruby over Chinese in Taiwan.
fn is_bopomofo(text: &str) -> bool {
    let mut cs = text.chars();
    matches!((cs.next(), cs.next()), (Some(c), None) if matches!(c,
        '\u{3100}'..='\u{312F}' | '\u{31A0}'..='\u{31BF}'
        | '\u{02C7}' | '\u{02CA}' | '\u{02CB}' | '\u{02D9}'))
}

/// CJK and fullwidth punctuation: `。` `、` `：` `（` `「` and the like.
fn is_cjk_punctuation(c: char) -> bool {
    matches!(c, '\u{3000}'..='\u{3004}' | '\u{3008}'..='\u{3020}' | '\u{3030}' | '\u{303D}'
        | '\u{FF01}'..='\u{FF0F}' | '\u{FF1A}'..='\u{FF20}' | '\u{FF3B}'..='\u{FF40}'
        | '\u{FF5B}'..='\u{FF65}')
}

/// A vowel with a pinyin tone mark.
fn is_pinyin_tone(c: char) -> bool {
    "āáǎàēéěèīíǐìōóǒòūúǔùǖǘǚǜńňǹḿĀÁǍÀĒÉĚÈĪÍǏÌŌÓǑÒŪÚǓÙǕǗǙǛŃŇǸḾ".contains(c)
}

/// How far a run's middle sits from the middle of the body glyphs it covers, in body
/// sizes, how many ideographs are among them and how many glyphs. `None` when it covers
/// none.
///
/// Ruby at least as long as its base covers the base glyphs' middles. Ruby shorter than
/// its base, such as two-syllable pinyin or two hangul under two 18 pt ideographs of a
/// heading, or short pinyin such as `āyí` over two ideographs, lies inside the base and
/// may cover no middle at all: then the base is every glyph it lies over by a quarter or
/// more. The better centred of the two is the base.
fn ruby_fit(
    glyphs: &[Glyph],
    body: &Baseline,
    (x0, x1): (f64, f64),
) -> Option<(f64, usize, usize)> {
    let fit = |inside: &dyn Fn(&Glyph) -> bool| -> Option<(f64, usize, usize)> {
        let base: Vec<&Glyph> = body
            .members
            .iter()
            .map(|&k| &glyphs[k])
            .filter(|g| inside(g))
            .collect();
        let (first, last) = (base.first()?, base.last()?);
        let off = ((x0 + x1) - (first.x + last.x + last.w)).abs() / 2.0 / body.size;
        let han = base
            .iter()
            .filter(|g| {
                g.text.chars().any(|c| matches!(c, '\u{3400}'..='\u{4DBF}' | '\u{4E00}'..='\u{9FFF}' | '\u{F900}'..='\u{FAFF}' | '\u{20000}'..='\u{3FFFF}'))
            })
            .count();
        Some((off, han, base.len()))
    };
    let middles = fit(&|g| (x0..=x1).contains(&(g.x + 0.5 * g.w)));
    let overlaps = fit(&|g| x1.min(g.x + g.w) - x0.max(g.x) >= 0.25 * g.w.max(f64::EPSILON));
    match (middles, overlaps) {
        (Some(a), Some(b)) if b.0 < a.0 => Some(b),
        (None, b) => b,
        (a, _) => a,
    }
}

/// Leaves out ruby set over or under horizontal text: runs at most [`RUBY_SIZE`] of the
/// size of a body line, lying along it.
///
/// Over the line (the default), ruby stands on a baseline [`RUBY_RISE`] body sizes above
/// the body's: Chrome puts it just above the body's ascent, so without this it reads as a
/// line before the body. It may be kana, hangul, bopomofo or pinyin (Latin letters on a
/// baseline with tone marks, over ideographs); small ideographs alone are a label.
///
/// Under the line (`ruby-position: under`), it hangs [`RUBY_DROP`] body sizes below,
/// where a note set close under the text could also stand. So ruby there must read like
/// ruby: kana, hangul, bopomofo or pinyin with no punctuation, centred over body glyphs
/// with an ideograph among them.
///
/// Ruby longer than its base spreads the base glyphs apart; their gap closes so the base
/// stays one word.
fn drop_horizontal_ruby(glyphs: &mut Vec<Glyph>) {
    if glyphs.len() < 2 || !glyphs.iter().any(|g| is_cjk(&g.text)) {
        return;
    }
    let lines = baselines(glyphs);
    let largest = lines.iter().map(|l| l.size).fold(0.0, f64::max);
    let mut drop = vec![false; glyphs.len()];
    // Ruby runs (x0, x1) along each body line, by line index.
    let mut along: Vec<Vec<(f64, f64)>> = vec![Vec::new(); lines.len()];
    for line in &lines {
        let pinyin_line = line
            .members
            .iter()
            .any(|&k| glyphs[k].text.chars().any(is_pinyin_tone));
        // Runs: neighbours of one size, under one of their ems apart.
        let runs = line.members.chunk_by(|&a, &b| {
            let (a, b) = (&glyphs[a], &glyphs[b]);
            (a.size - b.size).abs() < 0.2 * a.size && b.x - (a.x + a.w) < a.size
        });
        for run in runs {
            let Some(script) = ruby_script(glyphs, run, pinyin_line) else {
                continue;
            };
            let first = &glyphs[run[0]];
            let last = &glyphs[run[run.len() - 1]];
            let (x0, x1, size) = (first.x, last.x + last.w, first.size);
            if size > RUBY_SIZE * largest {
                continue;
            }
            // Baselines are sorted by y (down the page): bodies below hold ruby over
            // them, bodies above ruby under them. Look only a little either way.
            let at = lines.partition_point(|l| l.y <= line.y);
            let reach = RUBY_RISE.end().max(*RUBY_DROP.end()) * largest;
            let mut best: Option<(usize, f64)> = None;
            let near = (0..lines.len()).filter(|&i| (lines[i].y - line.y).abs() <= reach);
            for i in near {
                let l = &lines[i];
                if size > RUBY_SIZE * l.size || l.members.iter().any(|m| run.contains(m)) {
                    continue;
                }
                // Ruby much longer than its base, such as five kana over one ideograph at
                // a line's start or end, overhangs the line by more than half an em; it is
                // still centred over its base.
                let fit = ruby_fit(glyphs, l, (x0, x1));
                let (b0, b1) = line_extent(glyphs, l);
                if (x0 < b0 - 0.5 * l.size || x1 > b1 + 0.5 * l.size)
                    && fit.is_none_or(|(off, ..)| off > RUBY_CENTRED)
                {
                    continue;
                }
                let off = if i >= at {
                    if !RUBY_RISE.contains(&((l.y - line.y) / l.size)) {
                        continue;
                    }
                    match (script, fit) {
                        // Small ideographs over a line are a label, such as a chapter
                        // number set solid over a heading; ruby spells a reading.
                        (RubyScript::Cjk, _) => continue,
                        (RubyScript::Pinyin(None), Some((off, han, _))) if han > 0 => off,
                        (RubyScript::Pinyin(Some(n)), Some((off, han, all)))
                            if han == n && all == n && off <= RUBY_CENTRED =>
                        {
                            off
                        }
                        (RubyScript::Pinyin(_), _) => continue,
                        (_, fit) => fit.map_or(f64::MAX, |f| f.0),
                    }
                } else {
                    if !RUBY_DROP.contains(&((line.y - l.y) / l.size)) {
                        continue;
                    }
                    match (script, fit) {
                        (RubyScript::Cjk, _) => continue,
                        (RubyScript::Pinyin(Some(n)), Some((_, han, all)))
                            if han != n || all != n =>
                        {
                            continue
                        }
                        (_, Some((off, han, _))) if han > 0 && off <= RUBY_CENTRED => off,
                        _ => continue,
                    }
                };
                if best.is_none_or(|(_, o)| off < o) {
                    best = Some((i, off));
                }
            }
            if let Some((i, _)) = best {
                for &k in run {
                    drop[k] = true;
                }
                along[i].push((x0, x1));
            }
        }
    }
    let ruby = drop.iter().filter(|&&d| d).count();
    if ruby == 0 {
        return;
    }
    for (line, runs) in lines.iter().zip(&along) {
        for pair in line.members.windows(2) {
            let (a, b) = (&glyphs[pair[0]], &glyphs[pair[1]]);
            let (end, next) = (a.x + a.w, b.x);
            if end < next
                && next - end < a.size
                && runs.iter().any(|&(r0, r1)| r0 <= end && next <= r1)
            {
                glyphs[pair[0]].w = next - glyphs[pair[0]].x;
            }
        }
    }
    let mut k = 0;
    glyphs.retain(|_| {
        k += 1;
        !drop[k - 1]
    });
    debug!(ruby, left = glyphs.len(), "pdf horizontal ruby left out");
}

/// The left and right edge of a baseline's glyphs.
fn line_extent(glyphs: &[Glyph], line: &Baseline) -> (f64, f64) {
    let first = &glyphs[line.members[0]];
    let last = &glyphs[line.members[line.members.len() - 1]];
    (first.x, last.x + last.w)
}

/// Em cells of combined digits (tate-chu-yoko) between baselines `y0` and `y1` of a
/// column centred on `mid`: each such cell lengthens the step between its neighbours.
fn tcy_cells(glyphs: &[Glyph], short: &[usize], mid: f64, y0: f64, y1: f64, size: f64) -> usize {
    let mut ys: Vec<f64> = short
        .iter()
        .map(|&k| &glyphs[k])
        .filter(|g| {
            g.x >= mid - 0.75 * size
                && g.x + g.w.min(g.size) <= mid + 0.75 * size
                && g.y > y0 + 0.35 * size
                && g.y < y1 + 0.35 * size
        })
        .map(|g| g.y)
        .collect();
    ys.sort_by(|a, b| a.total_cmp(b));
    ys.chunk_by(|a, b| b - a < 0.35 * size).count()
}

/// A column of upright glyphs found by [`stacked_columns`], in page coordinates.
struct Col {
    members: Vec<usize>,
    /// The usual advance down the column, in font sizes.
    step: f64,
    centre: f64,
    size: f64,
    /// Baselines of the first and last glyph.
    top: f64,
    bottom: f64,
}

/// Adds stacked columns to the turned glyphs. Glyphs the producer turned (Latin letters,
/// digits and spaces drawn sideways in a column) snap onto the column they sit in, and
/// everything is put in column order, rightmost first, top to bottom.
fn join_columns(vertical: &mut Vec<Glyph>, stacked: Vec<Glyph>) {
    let mut columns: Vec<(f64, f64)> = stacked.iter().map(|g| (g.y, g.size)).collect();
    columns.sort_by(|a, b| a.0.total_cmp(&b.0));
    columns.dedup_by(|a, b| a.0 == b.0);
    for g in vertical.iter_mut() {
        if let Some(&(y, _)) = columns
            .iter()
            .filter(|(y, size)| (g.y - y).abs() < 0.6 * size)
            .min_by(|a, b| (g.y - a.0).abs().total_cmp(&(g.y - b.0).abs()))
        {
            g.y = y;
        }
    }
    vertical.extend(stacked);
    vertical.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
}

/// Vertical glyphs are one em tall, but a font's `DW2` may advance them further (1.25 em
/// is common); without the extra room every glyph would stand apart as its own word.
/// The usual pitch between neighbours in a column becomes each glyph's box.
fn widen_to_pitch(glyphs: &mut [Glyph]) {
    let pitches: Vec<f64> = glyphs
        .windows(2)
        .filter_map(|p| {
            let (a, b) = (&p[0], &p[1]);
            let d = (b.x - a.x) / a.size;
            ((a.y - b.y).abs() < 0.35 * a.size && (0.5..3.0).contains(&d)).then_some(d)
        })
        .collect();
    let pitch = median(pitches);
    if pitch > 1.0 {
        debug!(pitch, "vertical glyphs advance more than an em");
        for g in glyphs {
            g.w = g.w.max(g.size * pitch);
        }
    }
}

/// Lays glyphs out in reading order: columns, tables, then XY-cut.
fn lay_out(glyphs: Vec<Glyph>, carry: Option<&[(f64, f64)]>) -> (String, Option<TableSlots>) {
    let n = glyphs.len();
    let words = words(glyphs);
    if words.is_empty() {
        return (String::new(), None);
    }
    let frags = drop_line_numbers(fragments(words));
    let (frags, cont) = match carry {
        Some(slots) => continuation(frags, slots),
        None => (frags, None),
    };
    let mut blocks = column_blocks(frags);
    blocks.extend(cont);
    debug!(
        glyphs = n,
        blocks = blocks.len(),
        tables = blocks.iter().filter(|b| b.table).count(),
        "pdf page laid out"
    );
    let mut out = String::new();
    let mut order = Vec::new();
    cut(blocks, &mut order);
    let mut prev: Option<&Block> = None;
    for b in &order {
        if let Some(p) = prev {
            // A block that starts higher than the last one began a new column.
            let para =
                p.table || b.table || b.top < p.top || b.top - p.bottom > 0.6 * p.size.max(b.size);
            out.push_str(if para { "\n\n" } else { "\n" });
        }
        let mut last_y: Option<f64> = None;
        let mut last_size = b.size;
        for (i, (y, line)) in b.lines.iter().enumerate() {
            if i > 0 {
                // A taller gap than the usual leading inside a block marks a paragraph.
                let gap = last_y.map(|ly| y - ly).unwrap_or(0.0);
                out.push_str(if !b.table && gap > 1.75 * last_size {
                    "\n\n"
                } else {
                    "\n"
                });
            }
            out.push_str(line);
            last_y = Some(*y);
            last_size = b.size;
        }
        prev = Some(b);
    }
    let last_table = order
        .iter()
        .rev()
        .find(|b| b.table && !b.slots.is_empty())
        .map(|b| b.slots.clone());
    (out, last_table)
}

/// Rows at the top of a page that continue the previous page's table (with or without
/// repeating its header): table-like rows whose every cell overlaps or aligns with one of
/// that table's columns and that fill all of them but at most one. They are read as rows
/// of that table (`C-3003 | Delta Polymers | 92,500 | 2024-09-01`), not as loose columns
/// of words. Only rows before any other table-like row count (skipping a 2-cell running
/// page header at row 0 when the table has more columns).
fn continuation(frags: Vec<Frag>, slots: &[(f64, f64)]) -> (Vec<Frag>, Option<Block>) {
    let rows = rows(frags);
    let fits = |r: &[Frag]| -> bool {
        if !is_table_row(r) {
            return false;
        }
        let mut hit = vec![false; slots.len()];
        for c in r.iter().flat_map(split_cell) {
            let tol = 1.2 * c.size;
            let k = slots
                .iter()
                .position(|s| c.x0 >= s.0 - 0.5 * c.size && c.x0 <= s.1)
                .or_else(|| {
                    let best = nearest_slot(slots, c.x0, c.x1);
                    let s = slots[best];
                    let overlaps = c.x1 >= s.0 - tol && c.x0 <= s.1 + tol;
                    overlaps.then_some(best)
                });
            match k {
                Some(k) => hit[k] = true,
                None => return false,
            }
        }
        let n = hit.iter().filter(|h| **h).count();
        n >= 2 && n + 1 >= slots.len()
    };
    let Some(mut i) = rows.iter().position(|r| is_table_row(r)) else {
        return (rows.into_iter().flatten().collect(), None);
    };
    // Skip a two-cell running header at the top of the page (e.g. "Report Title | Page 2")
    // when the continued table has more columns and starts right below it.
    if i == 0 && !fits(&rows[0]) && rows[0].len() == 2 && slots.len() >= 3 {
        if let Some(next) = rows.iter().skip(1).position(|r| is_table_row(r)) {
            i = next + 1;
        }
    }
    let mut j = i;
    while j < rows.len() && fits(&rows[j]) {
        if j > i {
            let (a, b) = (&rows[j - 1][0], &rows[j][0]);
            if b.y - a.y > 3.2 * a.size.max(b.size) {
                break;
            }
        }
        j += 1;
    }
    if j == i {
        return (rows.into_iter().flatten().collect(), None);
    }
    let run: Vec<Vec<Frag>> = rows[i..j].to_vec();
    let lines: Vec<(f64, String)> = run
        .iter()
        .map(|r| {
            let mut cells = vec![String::new(); slots.len()];
            for c in r.iter().flat_map(split_cell) {
                let k = nearest_slot(slots, c.x0, c.x1);
                if !cells[k].is_empty() {
                    cells[k].push(' ');
                }
                cells[k].push_str(&c.text);
            }
            (r[0].y, cells.join(" | ").trim().to_string())
        })
        .collect();
    let all = || run.iter().flatten();
    debug!(
        rows = run.len(),
        columns = slots.len(),
        "pdf table continued from the previous page without a header"
    );
    let block = Block {
        x0: all().map(|f| f.x0).fold(f64::INFINITY, f64::min),
        x1: all().map(|f| f.x1).fold(f64::NEG_INFINITY, f64::max),
        top: all().map(|f| f.top).fold(f64::INFINITY, f64::min),
        bottom: all().map(|f| f.bottom).fold(f64::NEG_INFINITY, f64::max),
        size: median(all().map(|f| f.size).collect()),
        lines,
        table: true,
        slots: slots.to_vec(),
    };
    let rest = rows
        .into_iter()
        .enumerate()
        .filter(|(k, _)| *k < i || *k >= j)
        .flat_map(|(_, r)| r)
        .collect();
    (rest, Some(block))
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return 0.0;
    }
    v.sort_by(|a, b| a.total_cmp(b));
    v[v.len() / 2]
}

/// Glyphs to words, in stream order. Overprinted duplicates (fake bold) are dropped.
fn words(glyphs: Vec<Glyph>) -> Vec<Word> {
    let mut out: Vec<Word> = Vec::new();
    let mut cur: Option<Word> = None;
    let mut last: Option<Glyph> = None;
    for g in glyphs {
        let blank = g.text.trim().is_empty();
        if let Some(l) = &last {
            if !blank
                && l.text == g.text
                && (l.x - g.x).abs() < 0.05 * g.size
                && (l.y - g.y).abs() < 0.05 * g.size
            {
                continue;
            }
        }
        let joins = match (&cur, &last) {
            (Some(w), Some(l)) if !blank => {
                let same_line = (g.y - w.y).abs() < 0.35 * g.size.max(w.size);
                let gap = g.x - (l.x + l.w);
                same_line && gap < WORD_GAP * g.size.max(l.size) && gap > -g.size
            }
            _ => false,
        };
        if blank {
            if let Some(w) = cur.take() {
                out.push(w);
            }
        } else if joins {
            let w = cur.as_mut().expect("joins implies a word");
            w.text.push_str(&g.text);
            w.x1 = w.x1.max(g.x + g.w);
            w.size = w.size.max(g.size);
        } else {
            if let Some(w) = cur.take() {
                out.push(w);
            }
            cur = Some(Word {
                x0: g.x,
                x1: g.x + g.w,
                y: g.y,
                size: g.size,
                text: g.text.clone(),
            });
        }
        last = Some(g);
    }
    if let Some(w) = cur {
        out.push(w);
    }
    out
}

/// Words to fragments: same baseline, sorted by x, gaps under about one em.
fn fragments(mut words: Vec<Word>) -> Vec<Frag> {
    words.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x0.total_cmp(&b.x0)));
    // Group words into baselines first.
    let mut lines: Vec<Vec<Word>> = Vec::new();
    for w in words {
        match lines.last_mut() {
            Some(line) if (w.y - line[0].y).abs() < 0.35 * w.size.max(line[0].size) => line.push(w),
            _ => lines.push(vec![w]),
        }
    }
    let mut out = Vec::new();
    for mut line in lines {
        line.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let mut frag: Option<Frag> = None;
        for w in line {
            if let Some(f) = frag.as_mut() {
                if w.x0 - f.x1 < FRAGMENT_GAP * w.size.max(f.size) {
                    f.text.push(' ');
                    f.text.push_str(&w.text);
                    f.x1 = f.x1.max(w.x1);
                    f.size = f.size.max(w.size);
                    f.top = f.top.min(w.y - w.size * 0.8);
                    f.bottom = f.bottom.max(w.y + w.size * 0.2);
                    f.words += 1;
                    f.spans.push((w.x0, w.x1, w.text.clone()));
                    continue;
                }
                out.push(frag.take().expect("checked above"));
            }
            frag = Some(Frag {
                x0: w.x0,
                x1: w.x1,
                top: w.y - w.size * 0.8,
                bottom: w.y + w.size * 0.2,
                y: w.y,
                size: w.size,
                words: 1,
                spans: vec![(w.x0, w.x1, w.text.clone())],
                text: w.text,
            });
        }
        out.extend(frag);
    }
    out
}

/// Fragments grouped by baseline, top to bottom, each row sorted left to right.
fn rows(frags: Vec<Frag>) -> Vec<Vec<Frag>> {
    let mut rows: Vec<Vec<Frag>> = Vec::new();
    for f in frags {
        match rows.last_mut() {
            Some(r) if (f.y - r[0].y).abs() < 0.35 * f.size.max(r[0].size) => r.push(f),
            _ => rows.push(vec![f]),
        }
    }
    for r in &mut rows {
        r.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    }
    rows
}

/// A line of running text: wide, with enough characters (CJK lines have few spaces).
fn is_prose_line(f: &Frag) -> bool {
    f.x1 - f.x0 >= PROSE_WIDTH * f.size
        && f.text.chars().filter(|c| !c.is_whitespace()).count() >= 12
}

/// Removes the line numbering of review copies (ACL, NeurIPS): stacks of bare numbers in
/// the margins, outside every line of running text, counting up the page.
fn drop_line_numbers(frags: Vec<Frag>) -> Vec<Frag> {
    let prose: Vec<&Frag> = frags.iter().filter(|f| is_prose_line(f)).collect();
    if prose.is_empty() {
        return frags;
    }
    let lo = prose.iter().map(|f| f.x0).fold(f64::INFINITY, f64::min);
    let hi = prose.iter().map(|f| f.x1).fold(f64::NEG_INFINITY, f64::max);
    let number =
        |f: &Frag| (1..=4).contains(&f.text.len()) && f.text.bytes().all(|b| b.is_ascii_digit());
    let margin = |f: &Frag| number(f) && (f.x1 <= lo || f.x0 >= hi);
    // Stacks: margin numbers sharing a left or a right edge.
    let mut stacks: Vec<Vec<usize>> = Vec::new();
    for (i, f) in frags.iter().enumerate().filter(|(_, f)| margin(f)) {
        let near = |j: &usize| {
            let g = &frags[*j];
            (g.x0 - f.x0).abs() < 0.5 * f.size || (g.x1 - f.x1).abs() < 0.5 * f.size
        };
        match stacks.iter_mut().find(|s| near(&s[0])) {
            Some(s) => s.push(i),
            None => stacks.push(vec![i]),
        }
    }
    let mut drop = vec![false; frags.len()];
    for mut s in stacks {
        if s.len() < MIN_LINE_NUMBERS {
            continue;
        }
        s.sort_by(|a, b| frags[*a].y.total_cmp(&frags[*b].y));
        let value = |i: usize| frags[i].text.parse::<u32>().unwrap_or(0);
        let up = s.windows(2).filter(|w| value(w[1]) > value(w[0])).count();
        if up * 5 >= (s.len() - 1) * 4 {
            for i in s {
                drop[i] = true;
            }
        }
    }
    let dropped = drop.iter().filter(|d| **d).count();
    if dropped > 0 {
        debug!(dropped, "dropped margin line numbers");
    }
    frags
        .into_iter()
        .zip(drop)
        .filter(|(_, d)| !d)
        .map(|(f, _)| f)
        .collect()
}

/// A column gutter: an x that running text does not cross, and the stretches of the page
/// (top, bottom) where text runs on both sides of it.
#[derive(Debug)]
struct Gutter {
    x: f64,
    spans: Vec<(f64, f64)>,
}

impl Gutter {
    fn active(&self, f: &Frag) -> bool {
        let y = (f.top + f.bottom) / 2.0;
        (f.x1 <= self.x || f.x0 >= self.x) && self.spans.iter().any(|(a, b)| *a <= y && y <= *b)
    }
}

/// Finds column gutters from where lines of running text start and end: an interval
/// inside the text area that only a few lines (title, authors, a wide footnote) cross,
/// with running text on both sides.
fn gutters(frags: &[Frag]) -> Vec<Gutter> {
    let prose: Vec<&Frag> = frags.iter().filter(|f| is_prose_line(f)).collect();
    if prose.len() < 4 {
        return Vec::new();
    }
    let size = median(prose.iter().map(|f| f.size).collect());
    let lo = prose.iter().map(|f| f.x0).fold(f64::INFINITY, f64::min);
    let hi = prose.iter().map(|f| f.x1).fold(f64::NEG_INFINITY, f64::max);
    let mut edges: Vec<(f64, i32)> = prose.iter().flat_map(|f| [(f.x0, 1), (f.x1, -1)]).collect();
    edges.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    let crossing = (prose.len() / 8).max(3) as i32;
    let mut out = Vec::new();
    let (mut depth, mut open): (i32, Option<f64>) = (0, None);
    for (x, d) in edges {
        depth += d;
        if depth <= crossing && open.is_none() && x > lo && x < hi {
            open = Some(x);
        } else if depth > crossing {
            if let Some(a) = open.take() {
                let g = (a + x) / 2.0;
                let left = prose.iter().filter(|f| f.x1 <= g).count();
                let right = prose.iter().filter(|f| f.x0 >= g).count();
                if x - a >= GUTTER * size && left >= 3 && right >= 3 {
                    out.push(Gutter {
                        x: g,
                        spans: Vec::new(),
                    });
                }
            }
        }
    }
    // A gutter splits only the stretches where running text sits beside it: a table or
    // figure across the full width above or below the columns stays whole.
    for g in &mut out {
        let mut ys: Vec<(f64, f64)> = prose
            .iter()
            .filter(|f| f.x1 <= g.x || f.x0 >= g.x)
            .map(|f| (f.top, f.bottom))
            .collect();
        ys.sort_by(|a, b| a.0.total_cmp(&b.0));
        for (top, bottom) in ys {
            match g.spans.last_mut() {
                Some(s) if top - s.1 <= COLUMN_BREAK * size => s.1 = s.1.max(bottom),
                _ => g.spans.push((top, bottom)),
            }
        }
    }
    out
}

/// Splits the page into column bands at its gutters, then finds rows and tables inside
/// each band on its own.
fn column_blocks(frags: Vec<Frag>) -> Vec<Block> {
    let gutters = gutters(&frags);
    if gutters.is_empty() {
        return blocks(rows(frags));
    }
    debug!(gutters = ?gutters.iter().map(|g| g.x).collect::<Vec<_>>(), "pdf page has columns");
    // A band is the side of every gutter that is active where the fragment sits.
    let mut bands: Vec<(Vec<u8>, Vec<Frag>)> = Vec::new();
    for f in frags {
        let key: Vec<u8> = gutters
            .iter()
            .map(|g| {
                if !g.active(&f) {
                    2
                } else {
                    u8::from(f.x0 >= g.x)
                }
            })
            .collect();
        match bands.iter_mut().find(|(k, _)| *k == key) {
            Some((_, b)) => b.push(f),
            None => bands.push((key, vec![f])),
        }
    }
    bands
        .into_iter()
        .flat_map(|(_, b)| blocks(rows(b)))
        .collect()
}

/// A figure caption ("Figure 2:", "Fig. 3", "그림 1", "図 1", "图 1").
fn is_figure_caption(r: &[Frag]) -> bool {
    let t = r[0].text.trim_start().to_lowercase();
    ["figure", "fig.", "fig", "그림", "図", "图"]
        .iter()
        .filter_map(|p| t.strip_prefix(p))
        .any(|rest| rest.trim_start().starts_with(|c: char| c.is_ascii_digit()))
}

/// Rows after a run of aligned short rows: if the first caption or line of running text
/// below is a figure caption, the run is the labels of that figure, not a table.
fn labels_a_figure(rows: &[Vec<Frag>]) -> bool {
    for r in rows {
        if is_figure_caption(r) {
            return true;
        }
        if r.iter().any(is_prose_line) {
            return false;
        }
    }
    false
}

fn is_table_row(r: &[Frag]) -> bool {
    // Cells hold words, not stray punctuation left between superscripts.
    // A label and its value ("Due | Seven days after the brief") also count, unless the
    // label is a bare number (line numbers in a review copy).
    let short = (r.iter().map(|f| f.words).sum::<usize>() as f64) / (r.len() as f64)
        <= TABLE_WORDS_PER_CELL;
    let labelled =
        r.len() == 2 && r[0].words <= 2 && !r[0].text.chars().all(|c| c.is_ascii_digit());
    // A lone dash is an empty-cell placeholder, not stray punctuation.
    let cell = |f: &Frag| f.text.chars().any(char::is_alphanumeric) || is_placeholder(&f.text);
    r.len() >= 2
        && (short || labelled)
        && r.iter().all(cell)
        && r.iter().any(|f| f.text.chars().any(char::is_alphanumeric))
}

fn is_placeholder(t: &str) -> bool {
    let t = t.trim();
    !t.is_empty()
        && t.chars().count() <= 2
        && t.chars()
            .all(|c| matches!(c, '-' | '\u{2010}'..='\u{2015}' | '\u{2212}'))
}

/// Rows of short fragments that are really narrow columns of running prose: most body
/// cells are several words that continue a sentence (start in lower case).
fn is_prose(rows: &[Vec<Frag>]) -> bool {
    let body: Vec<&Frag> = rows.iter().skip(1).flatten().collect();
    let continues = body
        .iter()
        .filter(|f| f.words >= 2 && f.text.chars().next().is_some_and(char::is_lowercase))
        .count();
    !body.is_empty() && 2 * continues >= body.len()
}

fn row_size(r: &[Frag]) -> f64 {
    r.iter().map(|f| f.size).fold(0.0, f64::max)
}

/// Turns runs of table rows into table blocks; every other fragment becomes its own block.
fn blocks(rows: Vec<Vec<Frag>>) -> Vec<Block> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < rows.len() {
        let mut j = i;
        while j < rows.len() && is_table_row(&rows[j]) {
            // Rows of one table sit close together: no more than about two lines apart.
            // Rows of one table share a type size (superscript lines do not) and sit no
            // more than about three lines apart.
            if j > i {
                let (a, b) = (&rows[j - 1][0], &rows[j][0]);
                let (sa, sb) = (row_size(&rows[i]), row_size(&rows[j]));
                if b.y - a.y > 3.2 * a.size.max(b.size) || (sa - sb).abs() > 0.2 * sa.max(sb) {
                    break;
                }
            }
            j += 1;
        }
        if j - i >= MIN_TABLE_ROWS && is_prose(&rows[i..j]) {
            debug!(
                rows = j - i,
                "aligned rows read as prose columns, not a table"
            );
        } else if j - i >= MIN_TABLE_ROWS && labels_a_figure(&rows[j..]) {
            debug!(
                rows = j - i,
                "aligned rows above a figure caption read as figure labels"
            );
        } else if j - i >= MIN_TABLE_ROWS {
            if let Some(t) = table(&rows[i..j]) {
                out.push(t);
                i = j;
                continue;
            }
        }
        for f in rows[i].iter().cloned() {
            out.push(Block {
                x0: f.x0,
                x1: f.x1,
                top: f.top,
                bottom: f.bottom,
                size: f.size,
                lines: vec![(f.y, f.text)],
                table: false,
                slots: Vec::new(),
            });
        }
        i += 1;
    }
    out
}

/// Assigns the cells of a run of rows to column slots made from their overlapping x-ranges.
fn table(rows: &[Vec<Frag>]) -> Option<Block> {
    // Inside a table, numeric columns often sit closer than the fragment gap: split cells
    // again on any gap wider than half an em.
    let rows: Vec<Vec<Frag>> = rows
        .iter()
        .map(|r| r.iter().flat_map(split_cell).collect())
        .collect();
    let rows = &rows[..];
    // Column edges come from the rows split into the most cells, so a wide header cell
    // ("Skin Cancer Avg. Score") cannot merge the columns under it.
    let most = rows.iter().map(Vec::len).max().unwrap_or(0);
    let mut spans: Vec<(f64, f64)> = rows
        .iter()
        .filter(|r| r.len() == most)
        .flatten()
        .map(|f| (f.x0, f.x1))
        .collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut slots: Vec<(f64, f64)> = Vec::new();
    for (a, b) in spans {
        match slots.last_mut() {
            Some(s) if a <= s.1 => s.1 = s.1.max(b),
            _ => slots.push((a, b)),
        }
    }
    if slots.len() < 2 {
        return None;
    }
    let all = || rows.iter().flatten();
    let mut lines = Vec::new();
    for r in rows {
        let mut cells = vec![String::new(); slots.len()];
        let mut put = |x0: f64, x1: f64, t: &str| {
            let k = nearest_slot(&slots, x0, x1);
            if !cells[k].is_empty() {
                cells[k].push(' ');
            }
            cells[k].push_str(t);
        };
        for f in r {
            let covered = slots.iter().filter(|s| s.0 < f.x1 && f.x0 < s.1).count();
            if covered > 1 {
                // A cell spanning several columns: place each word under its own column.
                for (x0, x1, t) in &f.spans {
                    put(*x0, *x1, t);
                }
            } else {
                put(f.x0, f.x1, &f.text);
            }
        }
        lines.push((r[0].y, cells.join(" | ").trim().to_string()));
    }
    Some(Block {
        x0: all().map(|f| f.x0).fold(f64::INFINITY, f64::min),
        x1: all().map(|f| f.x1).fold(f64::NEG_INFINITY, f64::max),
        top: all().map(|f| f.top).fold(f64::INFINITY, f64::min),
        bottom: all().map(|f| f.bottom).fold(f64::NEG_INFINITY, f64::max),
        size: median(all().map(|f| f.size).collect()),
        lines,
        table: true,
        slots,
    })
}

/// The slot with the largest overlap with `[x0, x1]`, else the one nearest its centre.
fn nearest_slot(slots: &[(f64, f64)], x0: f64, x1: f64) -> usize {
    let c = (x0 + x1) / 2.0;
    let key = |s: &(f64, f64)| {
        let overlap = (x1.min(s.1) - x0.max(s.0)).max(0.0);
        let dist = if c < s.0 {
            s.0 - c
        } else if c > s.1 {
            c - s.1
        } else {
            0.0
        };
        (overlap, -dist)
    };
    (0..slots.len())
        .max_by(|&a, &b| {
            let (ka, kb) = (key(&slots[a]), key(&slots[b]));
            ka.0.total_cmp(&kb.0).then(ka.1.total_cmp(&kb.1))
        })
        .unwrap_or(0)
}

fn split_cell(f: &Frag) -> Vec<Frag> {
    let mut out: Vec<Frag> = Vec::new();
    for (i, (x0, x1, t)) in f.spans.iter().enumerate() {
        let gap = if i == 0 {
            f64::INFINITY
        } else {
            x0 - f.spans[i - 1].1
        };
        match out.last_mut() {
            Some(c) if gap <= TABLE_CELL_GAP * f.size => {
                c.text.push(' ');
                c.text.push_str(t);
                c.x1 = *x1;
                c.words += 1;
                c.spans.push((*x0, *x1, t.clone()));
            }
            _ => out.push(Frag {
                x0: *x0,
                x1: *x1,
                words: 1,
                text: t.clone(),
                spans: vec![(*x0, *x1, t.clone())],
                ..f.clone()
            }),
        }
    }
    out
}

/// The widest x interval no block covers, at least `GUTTER` font sizes wide. Sorts by x0.
fn gutter(blocks: &mut [Block], size: f64) -> Option<(f64, f64)> {
    blocks.sort_by(|a, b| a.x0.total_cmp(&b.x0));
    let mut best: Option<(f64, f64)> = None;
    let mut reach = blocks.first()?.x1;
    for b in &blocks[1..] {
        if b.x0 > reach
            && b.x0 - reach >= GUTTER * size
            && best.is_none_or(|(lo, hi)| b.x0 - reach > hi - lo)
        {
            best = Some((reach, b.x0));
        }
        reach = reach.max(b.x1);
    }
    best
}

/// The first horizontal band of blocks sorted by top: those overlapping in y.
fn band_after(blocks: &[Block]) -> Vec<Block> {
    let mut reach = f64::NEG_INFINITY;
    blocks
        .iter()
        .take_while(|b| {
            let keep = reach == f64::NEG_INFINITY || b.top <= reach;
            reach = reach.max(b.bottom);
            keep
        })
        .cloned()
        .collect()
}

/// Recursive XY-cut: full-height vertical gutters first (columns), else the widest
/// horizontal gap. A region with neither is read top to bottom, left to right.
fn cut(mut blocks: Vec<Block>, out: &mut Vec<Block>) {
    if blocks.len() <= 1 {
        out.extend(blocks);
        return;
    }
    let size = median(blocks.iter().map(|b| b.size).collect());
    // One line of text split by a wide gap (a section number and its heading, a label and
    // its value) stays one line.
    let y0 = blocks[0].lines[0].0;
    if blocks
        .iter()
        .all(|b| !b.table && b.lines.len() == 1 && (b.lines[0].0 - y0).abs() < 0.35 * size)
    {
        blocks.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let mut merged = blocks[0].clone();
        for b in &blocks[1..] {
            merged.lines[0].1.push(' ');
            merged.lines[0].1.push_str(&b.lines[0].1);
            merged.x1 = merged.x1.max(b.x1);
            merged.top = merged.top.min(b.top);
            merged.bottom = merged.bottom.max(b.bottom);
        }
        out.push(merged);
        return;
    }
    if let Some((lo, hi)) = gutter(&mut blocks, size) {
        let x = (lo + hi) / 2.0;
        let (left, right): (Vec<Block>, Vec<Block>) = blocks.into_iter().partition(|b| b.x1 <= x);
        cut(left, out);
        cut(right, out);
        return;
    }
    // Horizontal: widest uncovered y interval. Under a full-width title the gutter does
    // not run the full height, and a paragraph break aligned across the columns may be
    // the widest gap; never cut where the lines just above and below share a gutter, so
    // the title is cut off first and the columns are read whole.
    blocks.sort_by(|a, b| a.top.total_cmp(&b.top));
    let mut best: Option<(f64, f64)> = None;
    let mut fallback: Option<(f64, f64)> = None;
    let mut band: Vec<Block> = vec![blocks[0].clone()];
    let mut reach = blocks[0].bottom;
    for (k, b) in blocks.iter().enumerate().skip(1) {
        if b.top > reach {
            let h = b.top - reach;
            let y = (reach + b.top) / 2.0;
            let up = gutter(&mut band, size);
            let down = gutter(&mut band_after(&blocks[k..]), size);
            let splits_columns = matches!((up, down), (Some(u), Some(d)) if u.1.min(d.1) - u.0.max(d.0) >= GUTTER * size);
            if fallback.is_none_or(|(fh, _)| h > fh) {
                fallback = Some((h, y));
            }
            if !splits_columns && best.is_none_or(|(bh, _)| h > bh) {
                best = Some((h, y));
            }
            band.clear();
        }
        band.push(b.clone());
        reach = reach.max(b.bottom);
    }
    if best.is_none() {
        best = fallback;
    } else if best != fallback {
        debug!("horizontal cut moved off a gap between column lines");
    }
    if let Some((_, y)) = best {
        let (upper, lower): (Vec<Block>, Vec<Block>) =
            blocks.into_iter().partition(|b| b.bottom <= y);
        cut(upper, out);
        cut(lower, out);
        return;
    }
    // Overlapping blocks with no clean cut: merge them line by line in reading order.
    blocks.sort_by(|a, b| {
        a.lines[0]
            .0
            .total_cmp(&b.lines[0].0)
            .then(a.x0.total_cmp(&b.x0))
    });
    let mut merged = blocks[0].clone();
    for b in &blocks[1..] {
        match merged.lines.last_mut() {
            Some((y, line))
                if (b.lines[0].0 - *y).abs() < 0.35 * size && !b.table && !merged.table =>
            {
                line.push(' ');
                line.push_str(&b.lines[0].1);
                merged.lines.extend(b.lines[1..].iter().cloned());
            }
            _ => merged.lines.extend(b.lines.iter().cloned()),
        }
        merged.x0 = merged.x0.min(b.x0);
        merged.x1 = merged.x1.max(b.x1);
        merged.bottom = merged.bottom.max(b.bottom);
        merged.table |= b.table;
    }
    out.push(merged);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn glyph(x: f64, y: f64, text: &str) -> Glyph {
        Glyph {
            x,
            y,
            w: 14.0,
            size: 14.0,
            text: text.into(),
        }
    }

    fn page(glyphs: Vec<Glyph>) -> Collector {
        Collector {
            flip_y: 600.0,
            right: 400.0,
            glyphs,
            ..Default::default()
        }
    }

    #[test]
    fn vertical_presentation_forms_fold() {
        assert_eq!(normalize("終わり︒次︑︵注︶"), "終わり。次、(注)");
        assert_eq!(normalize("。、"), "。、");
    }

    #[test]
    fn upright_stacks_read_as_columns_from_the_right() {
        let mut glyphs = Vec::new();
        for (col, line) in ["一二三四", "五六七八"].iter().enumerate() {
            for (i, c) in line.chars().enumerate() {
                glyphs.push(glyph(
                    300.0 - 21.0 * col as f64,
                    100.0 + 14.0 * i as f64,
                    &c.to_string(),
                ));
            }
        }
        assert_eq!(page(glyphs).text(), "一二三四\n五六七八");
    }

    #[test]
    fn combined_digits_stay_in_the_column_and_ruby_is_left_out() {
        let mut glyphs = Vec::new();
        // 水温は[12]月に, with ruby みず beside 水 on its baseline.
        for (i, c) in ["水", "温", "は", "", "月", "に"].iter().enumerate() {
            if !c.is_empty() {
                glyphs.push(glyph(300.0, 100.0 + 18.0 * i as f64, c));
            }
        }
        for (i, d) in ["1", "2"].iter().enumerate() {
            let mut g = glyph(301.0 + 6.0 * i as f64, 153.0, d);
            g.w = 6.0;
            glyphs.push(g);
        }
        for (i, c) in ["み", "ず"].iter().enumerate() {
            let mut g = glyph(314.5, 93.0 + 7.0 * i as f64, c);
            g.w = 7.0;
            g.size = 7.0;
            glyphs.push(g);
        }
        assert_eq!(page(glyphs).text(), "水温は12月に");
    }

    /// A line of glyphs of one size from `x`, each `pitch` apart.
    fn line(x: f64, y: f64, size: f64, pitch: f64, text: &str) -> Vec<Glyph> {
        text.chars()
            .enumerate()
            .map(|(i, c)| Glyph {
                x: x + pitch * i as f64,
                y,
                w: size,
                size,
                text: c.to_string(),
            })
            .collect()
    }

    #[test]
    fn horizontal_ruby_over_body_is_left_out() {
        // Chrome: 調査団は[帳面]に, ruby ちょうめん at half size 0.94 em above the
        // baseline, longer than its base, which is spread 3 pt apart.
        let mut glyphs = line(100.0, 143.25, 12.0, 12.0, "調査団は");
        glyphs.extend(line(148.0, 143.25, 12.0, 15.0, "帳面"));
        glyphs.extend(line(175.0, 143.25, 12.0, 12.0, "に"));
        glyphs.extend(line(146.5, 132.0, 6.0, 6.0, "ちょうめん"));
        // The next line has ruby too, over its first glyph.
        glyphs.extend(line(100.0, 170.0, 12.0, 12.0, "柳の木"));
        glyphs.extend(line(97.0, 158.75, 6.0, 6.0, "やなぎ"));
        let text = page(glyphs).text();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["調査団は帳面に", "柳の木"], "{text}");
    }

    #[test]
    fn horizontal_ruby_under_body_is_left_out() {
        // Chrome, ruby-position: under: 職員は[台帳]に, ruby だいちょう hung 0.69 em below
        // the baseline and longer than its base, which is spread 3 pt apart.
        let mut glyphs = line(42.75, 144.75, 12.0, 12.0, "職員は");
        glyphs.extend(line(78.75, 144.75, 12.0, 15.0, "台帳"));
        glyphs.extend(line(105.75, 144.75, 12.0, 12.0, "に残す"));
        glyphs.extend(line(77.25, 153.0, 6.0, 6.0, "だいちょう"));
        // The next line has ruby under its first glyph.
        glyphs.extend(line(42.75, 182.25, 12.0, 12.0, "葦の茂る"));
        glyphs.extend(line(42.75, 190.5, 6.0, 6.0, "あし"));
        let text = page(glyphs).text();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["職員は台帳に残す", "葦の茂る"], "{text}");
    }

    #[test]
    fn pinyin_ruby_over_body_is_left_out() {
        // Chrome: 岸边有[柳树]。, pinyin liǔshù 0.94 em above the baseline, centred.
        let mut glyphs = line(42.75, 107.25, 12.0, 12.0, "岸边有柳树。");
        glyphs.extend(line(81.0, 96.0, 6.0, 3.3, "liǔshù"));
        let text = page(glyphs).text();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["岸边有柳树。"], "{text}");
    }

    #[test]
    fn ruby_shorter_than_its_heading_base_is_left_out() {
        // Chrome, ruby-position: under: an 18 pt heading 湖泊水质记录 with húpō, and 湖沼
        // 水質 기록 with 호소 and 수질, hung 0.54 em below; each reading is narrower than
        // its two ideographs and covers neither one's middle.
        let mut glyphs = line(42.75, 67.5, 18.0, 18.0, "湖泊水质记录");
        glyphs.extend(line(54.1, 77.25, 6.0, 3.36, "húpō"));
        let text = page(glyphs).text();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["湖泊水质记录"], "{text}");
        let mut glyphs = line(42.75, 67.5, 18.0, 18.0, "湖沼");
        glyphs.extend(line(83.75, 67.5, 18.0, 18.0, "水質"));
        glyphs.extend(line(124.75, 67.5, 18.0, 18.0, "기록"));
        glyphs.extend(line(54.75, 77.25, 6.0, 6.0, "호소"));
        glyphs.extend(line(95.75, 77.25, 6.0, 6.0, "수질"));
        let text = page(glyphs).text();
        assert!(!text.contains("호소") && !text.contains("수질"), "{text}");
    }

    #[test]
    fn neutral_tone_pinyin_is_left_out() {
        // A line whose pinyin is all neutral tone carries no tone mark: 他[们]说[了]好
        // with men and le under it, and 我[的]朋友 with de over it.
        let mut glyphs = line(42.75, 107.25, 12.0, 12.0, "他们说了好");
        glyphs.extend(line(54.75 + 1.5, 115.5, 6.0, 3.0, "men"));
        glyphs.extend(line(78.75 + 3.0, 115.5, 6.0, 3.0, "le"));
        glyphs.extend(line(42.75, 152.25, 12.0, 12.0, "我的朋友"));
        glyphs.extend(line(54.75 + 3.0, 141.0, 6.0, 3.0, "de"));
        let text = page(glyphs).text();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["他们说了好", "我的朋友"], "{text}");
    }

    #[test]
    fn small_latin_words_near_chinese_are_not_neutral_pinyin() {
        let kept = |small: Vec<Glyph>, want: &str| {
            let mut glyphs = line(100.0, 200.0, 12.0, 12.0, "调查小组记录");
            glyphs.extend(small);
            let text = page(glyphs).text();
            assert!(
                text.contains(want),
                "{want:?} left out:
{text}"
            );
        };
        // Not pinyin at all, under and over.
        kept(line(112.0, 208.0, 6.0, 3.0, "field"), "field");
        kept(line(112.0, 189.0, 6.0, 3.0, "notes"), "notes");
        // Pinyin-shaped, but not centred over as many ideographs as it has syllables.
        kept(line(115.0, 208.0, 6.0, 3.0, "pengyou"), "pengyou");
    }

    #[test]
    fn pinyin_syllables_count_and_reject() {
        assert_eq!(pinyin_syllables("de"), Some(1));
        assert_eq!(pinyin_syllables("men"), Some(1));
        assert_eq!(pinyin_syllables("pengyou"), Some(2));
        assert_eq!(pinyin_syllables("xi'an"), Some(2));
        assert_eq!(pinyin_syllables("zhuang"), Some(1));
        assert_eq!(pinyin_syllables("lüe"), Some(1));
        for w in ["field", "notes", "group", "in", "", "'"] {
            assert_eq!(pinyin_syllables(w), None, "{w}");
        }
    }

    #[test]
    fn notes_under_body_are_not_ruby() {
        let body = |text: &str| line(100.0, 200.0, 12.0, 12.0, text);
        let kept = |mut glyphs: Vec<Glyph>, small: Vec<Glyph>, want: &str| {
            glyphs.extend(small);
            let text = page(glyphs).text();
            assert!(text.contains(want), "{want:?} left out:\n{text}");
        };
        // A note set close under a line, at the height of ruby: punctuation.
        kept(
            body("本文の行です"),
            line(100.0, 208.0, 6.0, 6.0, "注：県の記録"),
            "注：県の記録",
        );
        // Ideographs in it: small print, not a reading.
        kept(
            body("本文の行です"),
            line(100.0, 208.0, 6.0, 6.0, "県史より"),
            "県史より",
        );
        // A reading under kana with no ideograph to read.
        kept(
            body("ひらがなです"),
            line(112.0, 208.0, 6.0, 6.0, "かなのみ"),
            "かなのみ",
        );
        // Kana off to one side of what it lies under.
        kept(
            body("本文の行です"),
            line(100.0, 208.0, 6.0, 6.0, "あ"),
            "あ",
        );
        // A subscript, and a note with ordinary leading below the line.
        kept(
            body("本文の行です"),
            line(172.0, 203.0, 6.0, 6.0, "ちゅう"),
            "ちゅう",
        );
        kept(
            body("本文の行です"),
            line(100.0, 215.0, 6.0, 6.0, "ちゅうき"),
            "ちゅうき",
        );
        // Small Latin under a line, and Latin with no tone marks over one.
        kept(
            body("本文の行です"),
            line(110.0, 208.0, 6.0, 3.0, "note"),
            "note",
        );
        kept(
            body("本文の行です"),
            line(110.0, 189.0, 6.0, 3.0, "liushu"),
            "liushu",
        );
    }

    #[test]
    fn small_text_near_body_is_not_horizontal_ruby() {
        let body =
            |glyphs: &mut Vec<Glyph>| glyphs.extend(line(100.0, 200.0, 12.0, 12.0, "本文の行です"));
        // Small print set right above with ordinary leading (1.25 em up).
        let mut glyphs = line(100.0, 185.0, 7.0, 7.0, "出典の注記");
        body(&mut glyphs);
        assert!(page(glyphs).text().contains("出典の注記"));
        // A superscript, raised a third of an em.
        let mut glyphs = Vec::new();
        body(&mut glyphs);
        glyphs.extend(line(172.0, 196.0, 6.0, 6.0, "注"));
        assert!(page(glyphs).text().contains('注'));
        // A note below the line.
        let mut glyphs = Vec::new();
        body(&mut glyphs);
        glyphs.extend(line(100.0, 211.0, 6.0, 6.0, "小さな注"));
        assert!(page(glyphs).text().contains("小さな注"));
        // Small Latin at the height of ruby: not furigana.
        let mut glyphs = Vec::new();
        body(&mut glyphs);
        glyphs.extend(line(110.0, 189.0, 6.0, 4.0, "ab"));
        assert!(page(glyphs).text().contains("ab"));
        // Small CJK running far past the body line is a line of its own.
        let mut glyphs = line(
            100.0,
            189.0,
            6.0,
            6.0,
            "とても長い小さな文字の行がここに続きます",
        );
        body(&mut glyphs);
        assert!(page(glyphs).text().contains("とても長い小さな文字の行"));
    }

    #[test]
    fn horizontal_ruby_overhanging_a_line_edge_is_left_out() {
        // Chrome: [志]を持って進む。 with こころざし centred over 志, which is moved in
        // from the line's start; then これは[志] with the ruby past the line's end.
        let mut glyphs = line(51.75, 111.0, 12.0, 18.0, "志を");
        glyphs.extend(line(81.75, 111.0, 12.0, 12.0, "持って進む。"));
        glyphs.extend(line(42.75, 99.75, 6.0, 6.0, "こころざし"));
        glyphs.extend(line(42.75, 183.0, 12.0, 12.0, "これは"));
        glyphs.extend(line(84.75, 183.0, 12.0, 12.0, "志"));
        glyphs.extend(line(75.75, 171.75, 6.0, 6.0, "こころざし"));
        let text = page(glyphs).text();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["志を持って進む。", "これは志"], "{text}");
    }

    #[test]
    fn capitalised_pinyin_is_ruby_but_an_acronym_is_not() {
        // Běijīng over 北京, then a small acronym over 大 on the same pinyin baseline.
        let mut glyphs = line(42.75, 111.0, 12.0, 12.0, "北京很大。");
        glyphs.extend(line(45.75, 99.75, 6.0, 3.0, "Běijīng"));
        glyphs.extend(line(80.25, 99.75, 6.0, 3.0, "USA"));
        let text = page(glyphs).text();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["USA", "北京很大。"], "{text}");
    }

    #[test]
    fn small_kanji_label_over_a_heading_is_not_horizontal_ruby() {
        // A 10 pt chapter label set solid right above a 24 pt heading: ruby spells a
        // reading in kana, not ideographs.
        let mut glyphs = line(42.75, 52.5, 10.0, 10.0, "第三章");
        glyphs.extend(line(42.75, 78.0, 24.0, 24.0, "河川の調査報告書"));
        let text = page(glyphs).text();
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(lines, ["第三章", "河川の調査報告書"], "{text}");
    }

    #[test]
    fn a_date_column_with_combined_digits_between_its_glyphs_stays_whole() {
        // 令和[8]年[12]月[3]日 as Chrome sets it: 1.34 em a glyph, so each combined
        // cell between two ideographs makes a step of 2.34 em.
        let mut glyphs = Vec::new();
        for (c, y) in [
            ("令", 57.75),
            ("和", 76.5),
            ("年", 109.25),
            ("月", 142.0),
            ("日", 174.76),
        ] {
            glyphs.push(glyph(292.8, y, c));
        }
        for (d, x, y) in [
            ("8", 295.9, 92.9),
            ("1", 293.6, 125.9),
            ("2", 301.3, 125.9),
            ("3", 295.9, 158.1),
        ] {
            let mut g = glyph(x, y, d);
            g.w = 7.8;
            glyphs.push(g);
        }
        assert_eq!(page(glyphs).text(), "令和8年12月3日");
    }

    #[test]
    fn horizontal_cjk_grid_stays_horizontal() {
        // Japanese set solid on a character grid: every column of the grid lines up.
        let lines = ["川の水温は少し", "上がりました。", "夏には岸の柳を"];
        let mut grid = Vec::new();
        for (row, line) in lines.iter().enumerate() {
            for (i, c) in line.chars().enumerate() {
                grid.push(glyph(
                    50.0 + 14.0 * i as f64,
                    100.0 + 14.0 * row as f64,
                    &c.to_string(),
                ));
            }
        }
        assert!(stacked_columns(&mut grid.clone(), &[], 400.0).is_empty());
        assert_eq!(page(grid).text(), lines.join("\n"));
        // A table of one-character cells: rows are taller than a column's step.
        let mut table = Vec::new();
        for (row, cells) in ["甲乙", "丙丁", "戊己", "庚辛"].iter().enumerate() {
            for (i, c) in cells.chars().enumerate() {
                table.push(glyph(
                    50.0 + 100.0 * i as f64,
                    100.0 + 24.0 * row as f64,
                    &c.to_string(),
                ));
            }
        }
        assert!(stacked_columns(&mut table.clone(), &[], 400.0).is_empty());
        let text = page(table).text();
        for cells in ["甲 | 乙", "丙 | 丁", "戊 | 己", "庚 | 辛"] {
            assert!(
                text.lines().any(|l| l == cells),
                "{cells:?} not a row:\n{text}"
            );
        }
    }
}
