//! A forgiving HTML/XHTML to text reader. It does not build a DOM: it scans tags,
//! drops `script`/`style`/`head`, breaks lines at block elements and keeps headings.

use crate::grid::{self, Fill, SpanGrid};

/// One block of visible text. `heading` is 1..=6 for `<h1>`..`<h6>` and 3 for `<caption>`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Block {
    pub heading: Option<u8>,
    pub text: String,
    /// A table row; its cells are joined with ` | `. Cells spanning rows or columns
    /// are repeated in every column they cover, and a `|` inside a cell becomes `/`.
    pub row: bool,
    /// The row's cells that repeat a `rowspan` or `colspan` cell (`line` is 0).
    pub fills: Vec<Fill>,
    /// The first row of a `<table>`: a row block right above it is another table's.
    pub table_start: bool,
}

/// The cells of the table row being read, and the table's spans.
#[derive(Default)]
struct RowState {
    /// `(raw text, rowspan, colspan)` of each closed cell.
    cells: Vec<(String, u32, u32)>,
    /// Byte offset in the text buffer where the open cell's text starts, and its spans.
    open: Option<(usize, u32, u32)>,
    grid: SpanGrid,
    /// No row of the current table was written yet.
    table_start: bool,
}

impl RowState {
    /// Ends the open cell: its text leaves the buffer and joins the row's cells.
    fn close_cell(&mut self, cur: &mut String) {
        if let Some((start, rs, cs)) = self.open.take() {
            let raw = cur.get(start..).map(str::to_string).unwrap_or_default();
            cur.truncate(start.min(cur.len()));
            self.cells.push((raw, rs, cs));
        }
    }
}

/// `name="value"` of a tag's attribute text, without case on the name.
fn tag_attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0usize;
    while let Some(i) = lower[from..].find(name).map(|i| from + i) {
        from = i + name.len();
        let before = lower[..i].chars().next_back();
        if !before.is_some_and(char::is_whitespace) {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else {
            continue;
        };
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
            _ => rest
                .split(|c: char| c.is_whitespace() || c == '>' || c == '/')
                .next()
                .unwrap_or(""),
        };
        return Some(value);
    }
    None
}

const BLOCK_TAGS: &[&str] = &[
    "p",
    "div",
    "br",
    "li",
    "tr",
    "table",
    "section",
    "article",
    "header",
    "footer",
    "blockquote",
    "pre",
    "ul",
    "ol",
    "dt",
    "dd",
    "hr",
    "figure",
    "figcaption",
    "aside",
    "nav",
    "main",
    "body",
    "title",
];
const SKIP_TAGS: &[&str] = &["script", "style", "head", "noscript", "template", "svg"];
/// Elements whose body is raw text: a `<` inside them never opens a tag.
const RAW_TEXT_TAGS: &[&str] = &["script", "style", "noscript"];

/// Splits HTML into text blocks with heading levels. Whitespace is collapsed.
pub fn html_to_blocks(html: &str) -> Vec<Block> {
    let mut blocks: Vec<Block> = Vec::new();
    let mut cur = String::new();
    let mut cur_heading: Option<u8> = None;
    let mut skip_depth = 0usize;
    // Open `<td>`/`<th>` cells: block tags inside a cell only separate words, so a
    // `<td><p>Alice</p></td>` row stays one row.
    let mut cell_depth = 0usize;
    let mut table = RowState::default();
    let bytes = html.as_bytes();
    let mut i = 0usize;

    let flush = |cur: &mut String,
                 heading: Option<u8>,
                 table: &mut RowState,
                 blocks: &mut Vec<Block>| {
        // A cell left open (no `</td>`) ends with its row.
        table.close_cell(cur);
        if !table.cells.is_empty() {
            // Text between cells outside any cell is not part of the row.
            let cells: Vec<(String, u32, u32)> = std::mem::take(&mut table.cells)
                .into_iter()
                .map(|(raw, rs, cs)| (collapse(&decode_entities(&raw)).replace('|', "/"), rs, cs))
                .collect();
            let (mut out, fills) = table.grid.row(cells);
            while out.last().is_some_and(|c| c.is_empty()) {
                out.pop();
            }
            let text = collapse(&out.join(" | "));
            if out.iter().any(|c| !c.is_empty()) {
                let fills = fills
                    .into_iter()
                    .filter(|(c, _)| (*c as usize) < out.len())
                    .map(|(col, from)| Fill { line: 0, col, from })
                    .collect();
                blocks.push(Block {
                    heading,
                    text,
                    row: true,
                    fills,
                    table_start: std::mem::take(&mut table.table_start),
                });
            }
            cur.clear();
            return;
        }
        let text = collapse(&decode_entities(cur));
        if !text.is_empty() {
            blocks.push(Block {
                heading,
                text,
                row: false,
                ..Block::default()
            });
        }
        cur.clear();
    };

    while i < bytes.len() {
        if bytes[i] == b'<' {
            // Comments and doctype.
            if html[i..].starts_with("<!--") {
                i = html[i..]
                    .find("-->")
                    .map(|e| i + e + 3)
                    .unwrap_or(bytes.len());
                continue;
            }
            // A `<` not followed by a tag name, `/`, `!` or `?` is plain text (`a < b`).
            if !matches!(bytes.get(i + 1), Some(c) if c.is_ascii_alphabetic() || matches!(c, b'/' | b'!' | b'?'))
            {
                if skip_depth == 0 {
                    cur.push('<');
                }
                i += 1;
                continue;
            }
            // A tag ends at the first `>` before any other `<`, and its name is followed by
            // whitespace, `/` or `>`. Anything else (`a<b.`, `x<y and y>z` with a `<` in
            // between) is text, so an unspaced `<` cannot swallow the rest of the page.
            let Some(end) = tag_end(&html[i..]).map(|e| i + e) else {
                if skip_depth == 0 {
                    cur.push('<');
                }
                i += 1;
                continue;
            };
            let tag = &html[i + 1..end];
            i = end + 1;
            let closing = tag.starts_with('/');
            let name: String = tag
                .trim_start_matches('/')
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == ':')
                .collect::<String>()
                .to_ascii_lowercase();
            let name = name.rsplit(':').next().unwrap_or("").to_string();
            if name.is_empty() {
                continue;
            }
            let self_closing = tag.ends_with('/');
            if SKIP_TAGS.contains(&name.as_str()) {
                if closing {
                    skip_depth = skip_depth.saturating_sub(1);
                } else if !self_closing {
                    if RAW_TEXT_TAGS.contains(&name.as_str()) {
                        // Jump to the matching close tag; the body is not markup.
                        let close = format!("</{name}");
                        match find_ascii_ci(&html[i..], &close) {
                            Some(e) => {
                                i = html[i + e..]
                                    .find('>')
                                    .map(|g| i + e + g + 1)
                                    .unwrap_or(bytes.len())
                            }
                            None => i = bytes.len(),
                        }
                        continue;
                    }
                    skip_depth += 1;
                }
                continue;
            }
            if skip_depth > 0 {
                continue;
            }
            let heading = match name.as_bytes() {
                [b'h', d @ b'1'..=b'6'] => Some(d - b'0'),
                // A table's caption is its title, read like a heading rather than prose.
                b"caption" => Some(3),
                _ => None,
            };
            if heading.is_some() && cell_depth > 0 {
                // A heading inside a table cell only separates words; the row stays one row.
                cur.push(' ');
            } else if let Some(level) = heading {
                flush(&mut cur, cur_heading, &mut table, &mut blocks);
                cur_heading = if closing { None } else { Some(level) };
            } else if matches!(name.as_str(), "tr" | "table") {
                cell_depth = 0;
                flush(&mut cur, cur_heading, &mut table, &mut blocks);
                if name == "table" {
                    // Spans never reach from one table into the next.
                    table.grid = SpanGrid::default();
                    table.table_start = !closing;
                }
            } else if BLOCK_TAGS.contains(&name.as_str()) {
                if cell_depth > 0 {
                    cur.push(' ');
                } else {
                    flush(&mut cur, cur_heading, &mut table, &mut blocks);
                }
            } else if matches!(name.as_str(), "td" | "th") {
                if closing {
                    cell_depth = cell_depth.saturating_sub(1);
                    if cell_depth == 0 {
                        table.close_cell(&mut cur);
                    }
                } else {
                    // A `<td>` opened before the last one closed ends it.
                    table.close_cell(&mut cur);
                    cell_depth = 1;
                    table.open = Some((
                        cur.len(),
                        grid::span(tag_attr(tag, "rowspan"), grid::MAX_ROWSPAN),
                        grid::span(tag_attr(tag, "colspan"), grid::MAX_COLSPAN),
                    ));
                }
            } else {
                // Inline elements do not add text, but keep words apart across tags.
                if matches!(name.as_str(), "img" | "input") {
                    cur.push(' ');
                }
            }
            continue;
        }
        let next = html[i..].find('<').map(|e| i + e).unwrap_or(bytes.len());
        if skip_depth == 0 {
            cur.push_str(&html[i..next]);
        }
        i = next;
    }
    flush(&mut cur, cur_heading, &mut table, &mut blocks);
    for b in &mut blocks {
        let t = b.text.trim_end_matches(" |").trim().to_string();
        b.text = t;
    }
    blocks.retain(|b| !b.text.is_empty());
    blocks
}

/// Renders HTML as Markdown: `#` headings, paragraphs split by blank lines, and each
/// run of table rows as a pipe table whose first row is the header. Downstream table
/// parsing then reads HTML tables the same way it reads Markdown ones.
pub fn html_to_markdown(html: &str) -> String {
    html_to_markdown_located(html).text
}

/// Markdown of an HTML page, with the table cells that repeat a merged cell.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LocatedMarkdown {
    pub text: String,
    /// Cells repeating a `rowspan`/`colspan` cell; `line` is the 0-based line of `text`.
    pub fills: Vec<Fill>,
}

/// [`html_to_markdown`] that also says which table cells repeat a merged cell. Each
/// `<table>` becomes a pipe table of its own, even right after another one.
pub fn html_to_markdown_located(html: &str) -> LocatedMarkdown {
    let blocks = html_to_blocks(html);
    let mut out = String::with_capacity(html.len() / 2);
    let mut fills = Vec::new();
    let mut line = 0u32;
    let mut prev_row = false;
    let push = |out: &mut String, line: &mut u32, s: &str| {
        *line += s.matches('\n').count() as u32;
        out.push_str(s);
    };
    for b in &blocks {
        if b.row {
            let new_table = !prev_row || b.table_start;
            if !new_table {
                push(&mut out, &mut line, "\n");
            } else if !out.is_empty() {
                push(&mut out, &mut line, "\n\n");
            }
            fills.extend(b.fills.iter().map(|f| Fill { line, ..*f }));
            push(&mut out, &mut line, "| ");
            push(&mut out, &mut line, &b.text);
            push(&mut out, &mut line, " |");
            if new_table {
                let cols = b.text.matches(" | ").count() + 1;
                push(&mut out, &mut line, "\n|");
                push(&mut out, &mut line, &"---|".repeat(cols));
            }
        } else {
            if !out.is_empty() {
                push(&mut out, &mut line, "\n\n");
            }
            if let Some(l) = b.heading {
                push(&mut out, &mut line, &"#".repeat(l as usize));
                push(&mut out, &mut line, " ");
            }
            push(&mut out, &mut line, &b.text);
        }
        prev_row = b.row;
    }
    if !fills.is_empty() {
        tracing::debug!(cells = fills.len(), "html merged cells expanded");
    }
    LocatedMarkdown { text: out, fills }
}

/// Offset of the `>` closing the tag that starts at `s[0] == '<'`, or `None` when it
/// is not a tag: a `<` outside quotes comes before the `>`, or the name runs into
/// other characters.
fn tag_end(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if s.starts_with("<!") || s.starts_with("<?") {
        return s.find('>');
    }
    let mut j = 1 + usize::from(b.get(1) == Some(&b'/'));
    let start = j;
    while j < b.len() && (b[j].is_ascii_alphanumeric() || matches!(b[j], b':' | b'-' | b'_')) {
        j += 1;
    }
    if j == start
        || !matches!(b.get(j), Some(c) if c.is_ascii_whitespace() || matches!(c, b'/' | b'>'))
    {
        return None;
    }
    let name = s[start..j].to_ascii_lowercase();
    if !name.contains([':', '-']) && !KNOWN_TAGS.contains(&name.as_str()) {
        return None;
    }
    // Attributes: a `>` or `<` inside a quoted value (`title="a>b"`) is part of the value.
    let mut quote = None;
    for (k, &c) in b.iter().enumerate().skip(j) {
        match (quote, c) {
            (Some(q), _) if c == q => quote = None,
            (Some(_), _) => {}
            (None, b'"' | b'\'') => quote = Some(c),
            (None, b'>') => return Some(k),
            (None, b'<') => return None,
            _ => {}
        }
    }
    None
}

/// HTML element names. A bare name outside this list (`x<y and y>z`) is text; custom
/// elements need a `-` and namespaced XML a `:`, so neither is affected.
const KNOWN_TAGS: &[&str] = &[
    "a",
    "abbr",
    "address",
    "area",
    "article",
    "aside",
    "audio",
    "b",
    "base",
    "bdi",
    "bdo",
    "big",
    "blockquote",
    "body",
    "br",
    "button",
    "canvas",
    "caption",
    "center",
    "cite",
    "code",
    "col",
    "colgroup",
    "data",
    "datalist",
    "dd",
    "del",
    "details",
    "dfn",
    "dialog",
    "dir",
    "div",
    "dl",
    "dt",
    "em",
    "embed",
    "fieldset",
    "figcaption",
    "figure",
    "font",
    "footer",
    "form",
    "frame",
    "frameset",
    "h1",
    "h2",
    "h3",
    "h4",
    "h5",
    "h6",
    "head",
    "header",
    "hgroup",
    "hr",
    "html",
    "i",
    "iframe",
    "img",
    "input",
    "ins",
    "kbd",
    "label",
    "legend",
    "li",
    "link",
    "main",
    "map",
    "mark",
    "math",
    "menu",
    "meta",
    "meter",
    "nav",
    "nobr",
    "noscript",
    "object",
    "ol",
    "optgroup",
    "option",
    "output",
    "p",
    "param",
    "picture",
    "pre",
    "progress",
    "q",
    "rp",
    "rt",
    "ruby",
    "s",
    "samp",
    "script",
    "search",
    "section",
    "select",
    "slot",
    "small",
    "source",
    "span",
    "strike",
    "strong",
    "style",
    "sub",
    "summary",
    "sup",
    "svg",
    "table",
    "tbody",
    "td",
    "template",
    "textarea",
    "tfoot",
    "th",
    "thead",
    "time",
    "title",
    "tr",
    "track",
    "tt",
    "u",
    "ul",
    "var",
    "video",
    "wbr",
];

/// Byte offset of `needle` (ASCII) in `hay`, ignoring ASCII case.
fn find_ascii_ci(hay: &str, needle: &str) -> Option<usize> {
    let (h, n) = (hay.as_bytes(), needle.as_bytes());
    (0..=h.len().checked_sub(n.len())?).find(|&i| h[i..i + n.len()].eq_ignore_ascii_case(n))
}

fn collapse(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for w in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
    }
    out
}

/// Decodes `&amp;`, `&#39;`, `&#x27;` and the common named HTML entities.
pub(crate) fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(pos) = rest.find('&') {
        out.push_str(&rest[..pos]);
        rest = &rest[pos..];
        let end = rest[1..]
            .find(|c: char| c == ';' || c == '&' || c.is_whitespace())
            .map(|e| e + 1);
        match end {
            Some(e) if rest.as_bytes()[e] == b';' && e <= 12 => {
                let name = &rest[1..e];
                let ch = if let Some(num) = name.strip_prefix('#') {
                    let n = match num.strip_prefix(['x', 'X']) {
                        Some(hex) => u32::from_str_radix(hex, 16).ok(),
                        None => num.parse::<u32>().ok(),
                    };
                    n.and_then(char::from_u32).map(|c| c.to_string())
                } else {
                    named_entity(name).map(|c| c.to_string())
                };
                match ch {
                    Some(c) => {
                        out.push_str(&c);
                        rest = &rest[e + 1..];
                    }
                    None => {
                        out.push('&');
                        rest = &rest[1..];
                    }
                }
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

pub(crate) fn named_entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => ' ',
        "ndash" => '–',
        "mdash" => '—',
        "hellip" => '…',
        "lsquo" => '‘',
        "rsquo" => '’',
        "ldquo" => '“',
        "rdquo" => '”',
        "laquo" => '«',
        "raquo" => '»',
        "copy" => '©',
        "reg" => '®',
        "trade" => '™',
        "middot" => '·',
        "bull" => '•',
        "deg" => '°',
        "euro" => '€',
        "pound" => '£',
        "yen" => '¥',
        "times" => '×',
        "shy" => '\u{ad}',
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_headings_and_drops_scripts() {
        let html = "<html><head><title>x</title><style>p{}</style></head><body><h2>Intro</h2><p>Hello &amp; <b>welcome</b></p><script>bad()</script><p>Bye&nbsp;now</p></body></html>";
        let b = html_to_blocks(html);
        assert_eq!(
            b[0],
            Block {
                heading: Some(2),
                text: "Intro".into(),
                ..Block::default()
            }
        );
        assert_eq!(b[1].text, "Hello & welcome");
        assert_eq!(b[2].text, "Bye now");
        assert_eq!(b.len(), 3);
    }

    #[test]
    fn unspaced_less_than_is_text() {
        let b = html_to_blocks(
            "<p>Compare a<b.</p><p>x<y and y>z</p><noscript>a<b</noscript><p>End</p>",
        );
        let t: Vec<&str> = b.iter().map(|b| b.text.as_str()).collect();
        assert_eq!(t, ["Compare a<b.", "x<y and y>z", "End"]);
    }

    #[test]
    fn quoted_attribute_with_angle_brackets_stays_in_tag() {
        let html = "<table><caption>Staff</caption><tr><th title='a<b'><h4 class=\"n\">name</h4></th><th data-x=\"a>b\">role</th></tr><tr><td><h3 title=\"x<y\">Alice</h3></td><td>Lead</td></tr></table>";
        assert_eq!(
            html_to_markdown(html),
            "### Staff\n\n| name | role |\n|---|---|\n| Alice | Lead |"
        );
    }

    #[test]
    fn heading_in_cell_keeps_row() {
        let html = "<table><tr><th><h4>name</h4></th><th><h4>role</h4></th></tr><tr><td><h1>Alice</h1></td><td>Lead</td></tr></table>";
        assert_eq!(
            html_to_markdown(html),
            "| name | role |\n|---|---|\n| Alice | Lead |"
        );
    }

    #[test]
    fn rowspan_and_colspan_expand_to_a_grid() {
        let html = "<table><tr><th rowspan=2>지역</th><th colspan='2'>2023</th><th COLSPAN=\"2\">2024</th></tr>\
<tr><th>매출</th><th>이익</th><th>매출</th><th>이익</th></tr>\
<tr><td>서울</td><td>100</td><td>10</td><td>120</td><td>12</td></tr></table>";
        let md = html_to_markdown_located(html);
        assert_eq!(
            md.text,
            "| 지역 | 2023 | 2023 | 2024 | 2024 |\n|---|---|---|---|---|\n| 지역 | 매출 | 이익 | 매출 | 이익 |\n| 서울 | 100 | 10 | 120 | 12 |"
        );
        use crate::FillFrom::{self, *};
        let f: Vec<(u32, u32, FillFrom)> =
            md.fills.iter().map(|f| (f.line, f.col, f.from)).collect();
        assert_eq!(f, [(0, 2, Left), (0, 4, Left), (2, 0, Above)]);

        let html = "<table><tr><th>부서</th><th>이름</th></tr><tr><td rowspan=\"3\">영업부</td><td>김철수</td></tr><tr><td>이영희</td></tr><tr><td>박민수</td></tr><tr><td>개발부</td><td>최지훈</td></tr></table>";
        let md = html_to_markdown_located(html);
        assert_eq!(
            md.text,
            "| 부서 | 이름 |\n|---|---|\n| 영업부 | 김철수 |\n| 영업부 | 이영희 |\n| 영업부 | 박민수 |\n| 개발부 | 최지훈 |"
        );
        let f: Vec<(u32, u32)> = md.fills.iter().map(|f| (f.line, f.col)).collect();
        assert_eq!(f, [(3, 0), (4, 0)]);
    }

    #[test]
    fn tables_next_to_each_other_stay_apart() {
        let html = "<table><tr><th>지역</th><th>매출</th><th>이익</th></tr><tr><td>서울</td><td>100</td><td>10</td></tr></table>\
<table><tr><th>부서</th><th>이름</th></tr><tr><td>영업부</td><td>김철수</td></tr></table>";
        assert_eq!(
            html_to_markdown(html),
            "| 지역 | 매출 | 이익 |\n|---|---|---|\n| 서울 | 100 | 10 |\n\n| 부서 | 이름 |\n|---|---|\n| 영업부 | 김철수 |"
        );
        // A pipe inside a cell does not open a column.
        assert_eq!(
            html_to_markdown(
                "<table><tr><th>a</th><th>b</th></tr><tr><td>x|y</td><td>z</td></tr></table>"
            ),
            "| a | b |\n|---|---|\n| x/y | z |"
        );
    }

    #[test]
    fn markdown_keeps_headings_and_tables() {
        let html = "<h1>Team</h1><p>Our people.</p><table><tr><th>name</th><th>role</th></tr><tr><td>Alice</td><td>Lead</td></tr></table><p>End.</p>";
        assert_eq!(
            html_to_markdown(html),
            "# Team\n\nOur people.\n\n| name | role |\n|---|---|\n| Alice | Lead |\n\nEnd."
        );
    }
}
