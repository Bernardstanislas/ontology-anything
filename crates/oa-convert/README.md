# oa-convert

Turn PDF, DOCX, PPTX, XLSX, Office 97-2003 (DOC, PPT, XLS), HWP, HWPX, EPUB, EML and Outlook MSG files into **located segments**: text, or a page image for scanned PDF pages, plus where it came from.

| Format | Locator |
|---|---|
| PDF | `page`, read in column order, with table rows as `cell \| cell` (a page with no text layer yields its embedded JPEG or PNG image) |
| DOCX | `paragraph`, with the heading above it as `section`; headings keep their level |
| DOC | `paragraph`; table rows as `a \| b`, with empty cells kept; fields keep only their result text |
| PPTX, PPT | `slide`, with speaker notes as `section: "notes"` |
| XLSX, XLS | `sheet` and `cell_range`; rows are rendered as CSV, 50 rows per segment |
| HWP, HWPX | `paragraph`, with the outline heading (`개요 N` style or outline paragraph shape) above it as `section`; table rows as `a \| b` |
| EPUB | `chapter` (spine order), with the chapter heading as `section` |
| EML, MSG | `section`: `headers` (From, To, Cc, Date, Subject), `body` (plain text, else HTML stripped), `attachments` |

Pure Rust with permissively licensed dependencies (`pdf-extract`, `lopdf`, `zip`, `quick-xml`, `flate2`), so it needs no system libraries and builds wherever Rust does. We wrote the HWP and HWPX readers, and the compound-file (OLE2) reader that opens HWP files, from Hancom's public format documents, with no third-party HWP code. The DOC, XLS, PPT and MSG readers follow Microsoft's public [MS-DOC], [MS-XLS], [MS-PPT] and [MS-OXMSG] specifications and use no third-party Office code. A password-protected file fails with `Error::Protected`, and a cut or damaged one fails with `Error::Malformed` instead of a panic. It is part of [ontology-anything](https://github.com/gogoymh/ontology-anything), which uses it to keep page, slide and cell locators on every extracted fact.

## PDF layout

`pdf-extract` decodes the glyphs; oa-convert places them. It rebuilds words from glyph gaps, so Korean text in CID fonts keeps its spaces, then splits the page into columns and looks for tables inside each column, so a table in one column of a two-column paper keeps the other column's lines out of its rows. Aligned rows become `cell | cell` lines, unless a figure caption follows them: then they are the labels of a diagram. Line numbers in the margins of a review copy are dropped, and sideways margin stamps (arXiv IDs) go to the end of the page.

CJK CID fonts that `pdf-extract` cannot read on its own are rewritten first. Fonts with no `ToUnicode` map on the Adobe-Japan1, GB1, CNS1 or Korea1 collections (macOS Quartz writes them for Hiragino and Apple SD Gothic Neo) decode through each collection's legacy CMap ranges, taken from Adobe's BSD-licensed [cmap-resources](https://github.com/adobe-type-tools/cmap-resources) by `tools/gen_cid_tables.py`. Fonts on a predefined CMap (`UniJIS-UCS2-H`, `UniGB-UCS2-H`, `UniKS-UCS2-H`, `90ms-RKSJ-H`, `GBK-EUC-H`, `KSCms-UHC-H`, `ETen-B5-H` and their variants) no longer make `pdf-extract` panic.

The gold set in [`tests/pdf-gold`](tests/pdf-gold) has thirty-two PDFs from real producers, Chrome's Skia/PDF, macOS Quartz and ReportLab: CSS and plain-text columns, columns painted line by line across the page, an ACL-style review copy with a table in one column, a page of diagram labels next to a real table, ruled and borderless tables, Japanese, Chinese and Korean in CID, Type3 and non-embedded fonts, and vertical writing both on `-V` CMaps and as Chrome's `writing-mode: vertical-rl`, with digits combined upright in one cell and ruby beside the columns, and horizontal ruby over and under the lines: furigana, hangul over and under hanja, pinyin with and without tone marks, short and capitalised, and Taiwanese bopomofo. The benchmark scores each one against text we wrote by hand. In each cell, the left number is `pdf-extract` alone, in content-stream order:

| Document | Text | Reading order | Table rows |
|---|---|---|---|
| Two CSS columns (Chrome) | 1.00 → 1.00 | 1.00 → 1.00 | – |
| Three positioned columns, painted 3-1-2 (Chrome) | 0.43 → **1.00** | 0.29 → **1.00** | – |
| Korean columns, painted line by line (Chrome, Type3) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Korean ruled table (Chrome, CID TrueType) | 1.00 → 1.00 | 1.00 → 1.00 | 0.00 → **1.00** |
| Borderless table, right-aligned numbers (Chrome) | 1.00 → 1.00 | 1.00 → 1.00 | 0.00 → **1.00** |
| Korean report with a space-aligned table (Quartz, CID without ToUnicode) | 0.67 → **1.00** | 0.67 → **1.00** | 0.00 → **1.00** |
| Plain-text columns sharing each line (Quartz) | 0.33 → **1.00** | 0.33 → **1.00** | – |
| ACL review copy: two columns, line numbers, table in one column (Chrome) | 0.87 → **1.00** | 0.87 → **1.00** | 0.00 → **1.00** |
| Diagram labels in a grid, a bar chart and a table (Chrome) | 0.80 → **1.00** | 0.80 → **1.00** | 0.00 → **1.00** |
| Japanese, Hiragino Sans on Adobe-Japan1 (Quartz, CID without ToUnicode) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Chinese, Hiragino Sans GB on Adobe-GB1 (Quartz, CID without ToUnicode) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Japanese set in an Adobe-Korea1 font (Quartz) | 0.33 → **1.00** | 0.33 → **1.00** | – |
| Japanese on `UniJIS-UCS2-H` (ReportLab, not embedded) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Chinese on `UniGB-UCS2-H` (ReportLab, not embedded) | 1.00 → 1.00 | 1.00 → 1.00 | – |
| Korean on `UniKS-UCS2-H` (ReportLab, not embedded) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Vertical Japanese on `UniJIS-UCS2-V` (ReportLab, not embedded) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Vertical Chinese on `UniGB-UCS2-V` (ReportLab, not embedded) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Vertical Japanese, `writing-mode: vertical-rl` (Chrome, CID Identity-H) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Vertical Korean, `writing-mode: vertical-rl` (Chrome, CID Identity-H) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Vertical Japanese with `text-combine-upright` digits and ruby (Chrome) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Vertical Korean with combined digits and ruby on both sides (Chrome) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Vertical Japanese with combined digits at column edges and in dates, long edge ruby (Chrome) | 0.00 → **1.00** | 0.00 → **1.00** | – |
| Horizontal Japanese with ruby over the lines (Chrome) | 0.83 → **1.00** | 0.83 → **1.00** | – |
| Horizontal Japanese with ruby under the lines and a note close under one (Chrome) | 0.83 → **1.00** | 0.83 → **1.00** | – |
| Horizontal Korean with hangul ruby over hanja (Chrome) | 1.00 → **1.00** | 1.00 → **1.00** | – |
| Horizontal Chinese with pinyin ruby (Chrome) | 1.00 → **1.00** | 1.00 → **1.00** | – |
| Horizontal Chinese with short and capitalised pinyin ruby (Chrome) | 1.00 → **1.00** | 1.00 → **1.00** | – |
| Horizontal Traditional Chinese with bopomofo ruby (Chrome) | 0.67 → **1.00** | 0.67 → **1.00** | – |
| Horizontal Chinese with pinyin under the lines, neutral tone included (Chrome) | 1.00 → **1.00** | 1.00 → **1.00** | – |
| Horizontal Korean with hangul ruby under hanja (Chrome) | 1.00 → **1.00** | 1.00 → **1.00** | – |
| Chinese whose `ToUnicode` maps ideographs to radicals (Quartz, STHeiti) | 0.00 → **1.00** | 0.00 → **1.00** | – |

```bash
cargo test -p oa-convert --test pdf_gold -- --nocapture   # prints this table
crates/oa-convert/tests/pdf-gold/build.sh                  # rebuilds the PDFs (macOS, Chrome, reportlab)
```

## CLI

```bash
cargo install --git https://github.com/gogoymh/ontology-anything oa-convert

oa-convert report.pdf            # one JSON document
oa-convert deck.pptx --jsonl     # one segment per line
oa-convert book.xlsx --text      # [Sales!A1:D50] name,region,... for a quick look
oa-convert 공고.hwp --text         # [paragraph 3, 개요] ...
cat mail.eml | oa-convert - --type eml
```

Logs go to stderr; set `RUST_LOG=info` to see progress.

## Library

```rust
let bytes = std::fs::read("report.pdf")?;
let doc = oa_convert::convert(&bytes, None)?; // format detected from the bytes
for seg in &doc.segments {
    match &seg.content {
        oa_convert::Content::Text { text } => println!("[{}] {text}", seg.locator.describe()),
        oa_convert::Content::Image { mime, data } => println!("[{}] {mime}, {} bytes", seg.locator.describe(), data.len()),
    }
}
for w in &doc.warnings {
    eprintln!("warning: {w}"); // e.g. "page 7 skipped: no text and no image that could be decoded"
}
```

`oa_convert::sniff(&bytes)` tells the format from magic bytes alone: `%PDF-`, a ZIP with OOXML parts or an EPUB or HWPX `mimetype`, a compound file with an HWP 5.0 header or a Word, Excel, PowerPoint or Outlook stream, or an RFC 822 header block.

## License

Apache-2.0

We built the HWP reader using the HWP document file (.hwp) format that Hancom Inc. publishes as a reference. (본 제품은 한글과컴퓨터의 한/글 문서 파일(.hwp) 공개 문서를 참고하여 개발하였습니다.)
