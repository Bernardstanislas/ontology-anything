//! Documents (PDF, DOCX, PPTX, XLSX, HWP, HWPX, EPUB, EML) through `oa-convert`: located segments
//! become text and image chunks, and a [`LocatorMap`] remembers where each came from.

use tracing::{info, warn};

use crate::config::PreprocessingConfig;
use crate::error::{EngineError, Result};
use crate::ir::{DocLocator, Modality};
use crate::preprocess::{image, text, LocatedInput, LocatorMap, PreprocessedInput};

pub(crate) fn to_doc(l: &oa_convert::Locator) -> DocLocator {
    DocLocator {
        page: l.page,
        slide: l.slide,
        sheet: l.sheet.clone(),
        cell_range: l.cell_range.clone(),
        paragraph: l.paragraph,
        chapter: l.chapter,
        section: l.section.clone(),
        file: l.file.clone(),
        line: l.line,
        cell: l.cell,
        timestamp: l.timestamp.clone(),
        thread: l.thread.clone(),
        pointer: l.pointer.clone(),
        image: l.image,
        image_bbox: l.image_bbox,
        span_ms: l.start_ms.map(|s| [s, l.end_ms.unwrap_or(s)]),
    }
}

/// Text segments of one part, joined with known offsets.
pub(crate) struct TextPart {
    mime: String,
    sep: &'static str,
    text: String,
    chars: usize,
    spans: Vec<(usize, usize, DocLocator)>,
}

impl TextPart {
    pub(crate) fn new(mime: &str, sep: &'static str) -> Self {
        TextPart {
            mime: mime.to_string(),
            sep,
            text: String::new(),
            chars: 0,
            spans: Vec::new(),
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub(crate) fn push(&mut self, body: &str, loc: DocLocator) {
        self.push_with_sep(body, loc, self.sep);
    }

    pub(crate) fn push_with_sep(&mut self, body: &str, loc: DocLocator, sep: &str) {
        let body = body.trim();
        if body.is_empty() {
            return;
        }
        if !self.text.is_empty() {
            self.text.push_str(sep);
            self.chars += sep.chars().count();
        }
        let start = self.chars;
        self.text.push_str(body);
        self.chars += body.chars().count();
        self.spans.push((start, self.chars, loc));
    }

    pub(crate) fn finish(self, cfg: &PreprocessingConfig) -> Result<LocatedInput> {
        let mut input = text::preprocess_text(self.text.as_bytes(), self.mime, cfg)?;
        let map = LocatorMap {
            chunk_starts: input
                .chunks
                .iter()
                .map(|c| c.provenance.char_start.unwrap_or(0))
                .collect(),
            spans: self.spans,
            frames: Vec::new(),
        };
        for c in &mut input.chunks {
            if let Some(l) = c.provenance.char_start.and_then(|s| map.at_char(s)) {
                c.provenance.set_doc(l.clone());
            }
        }
        Ok(LocatedInput::new(input, Some(map)))
    }
}

/// Formats a run of pipe-delimited single-row table segments (`a | b`, as emitted by
/// DOCX, HWP and HWPX) into a Markdown table while keeping each row's own `DocLocator`.
fn push_table_run(part: &mut TextPart, run: &mut Vec<(String, DocLocator)>) {
    if run.is_empty() {
        return;
    }
    if run.len() == 1 {
        let (text, loc) = run.remove(0);
        part.push(&text, loc);
        return;
    }
    let parsed: Vec<(Vec<String>, DocLocator)> = run
        .drain(..)
        .map(|(text, loc)| {
            let cells = text
                .split(" | ")
                .map(|c| c.trim().replace('|', "/").replace('\n', " "))
                .collect();
            (cells, loc)
        })
        .collect();
    let width = parsed
        .iter()
        .map(|(cells, _)| cells.len())
        .max()
        .unwrap_or(1)
        .max(1);
    let fmt_row = |cells: &[String]| {
        let mut s = String::from("|");
        for i in 0..width {
            let c = cells.get(i).map(String::as_str).unwrap_or("");
            s.push(' ');
            s.push_str(c);
            s.push_str(" |");
        }
        s
    };
    let sep_line = format!("|{}", " --- |".repeat(width));
    for (idx, (cells, loc)) in parsed.into_iter().enumerate() {
        let line = fmt_row(&cells);
        if idx == 0 {
            part.push(&line, loc.clone());
            part.push_with_sep(&sep_line, loc, "\n");
        } else {
            part.push_with_sep(&line, loc, "\n");
        }
    }
}

pub fn preprocess_document(
    data: &[u8],
    format: oa_convert::Format,
    cfg: &PreprocessingConfig,
) -> Result<Vec<LocatedInput>> {
    let ext = format.extension();
    let doc = oa_convert::convert_as(data, format)
        .map_err(|e| EngineError::InvalidMedia(format!("cannot read {ext}: {e}")))?;
    for w in &doc.warnings {
        warn!(format = ext, "{w}");
    }

    // XLSX / XLS / ODS: one CSV part per sheet, so table parsing sees a real CSV. Others: one text part.
    let mut texts: Vec<(Option<String>, TextPart)> = Vec::new();
    let mut images: Vec<(DocLocator, String, Vec<u8>)> = Vec::new();
    let mut pending_table: Vec<(String, DocLocator)> = Vec::new();
    let mut pending_table_idx: Option<usize> = None;

    let flush_pending = |texts: &mut [(Option<String>, TextPart)],
                         pending: &mut Vec<(String, DocLocator)>,
                         idx: &mut Option<usize>| {
        if let Some(i) = idx.take() {
            push_table_run(&mut texts[i].1, pending);
        }
        pending.clear();
    };

    let is_sheet_format = matches!(
        format,
        oa_convert::Format::Xlsx | oa_convert::Format::Xls | oa_convert::Format::Ods
    );
    for seg in doc.segments {
        let loc = to_doc(&seg.locator);
        match seg.content {
            oa_convert::Content::Text { text } => {
                let key = if is_sheet_format {
                    seg.locator.sheet.clone()
                } else {
                    None
                };
                let idx = match texts.iter().position(|(k, _)| *k == key) {
                    Some(i) => i,
                    None => {
                        let (mime, sep) = if key.is_some() {
                            ("text/csv", "\n")
                        } else {
                            (format.mime(), "\n\n")
                        };
                        texts.push((key, TextPart::new(mime, sep)));
                        texts.len() - 1
                    }
                };
                let is_single_pipe_row = !is_sheet_format
                    && seg.role == oa_convert::Role::Table
                    && !text.contains('\n')
                    && !text.trim_start().starts_with('|')
                    && text.contains(" | ");
                if is_single_pipe_row {
                    if pending_table_idx.is_some_and(|pi| pi != idx) {
                        flush_pending(&mut texts, &mut pending_table, &mut pending_table_idx);
                    }
                    pending_table_idx = Some(idx);
                    pending_table.push((text, loc));
                } else {
                    flush_pending(&mut texts, &mut pending_table, &mut pending_table_idx);
                    texts[idx].1.push(&text, loc);
                }
            }
            oa_convert::Content::Image { mime, data } => {
                flush_pending(&mut texts, &mut pending_table, &mut pending_table_idx);
                images.push((loc, mime, data));
            }
        }
    }
    flush_pending(&mut texts, &mut pending_table, &mut pending_table_idx);

    let mut parts = Vec::with_capacity(texts.len() + 1);
    for (_, t) in texts {
        if !t.text.is_empty() {
            parts.push(t.finish(cfg)?);
        }
    }

    if !images.is_empty() {
        let mut chunks = Vec::with_capacity(images.len());
        let mut frames = Vec::with_capacity(images.len());
        for (loc, mime, bytes) in images {
            match image::preprocess_image(&bytes, mime.clone(), cfg) {
                Ok(mut one) if !one.chunks.is_empty() => {
                    let i = chunks.len();
                    let mut c = one.chunks.swap_remove(0);
                    c.chunk_id = i;
                    c.provenance.chunk_id = Some(i);
                    c.provenance.frame_index = Some(i);
                    for img in &mut c.images {
                        img.frame_index = i;
                    }
                    c.provenance.doc = loc.clone();
                    frames.push(loc);
                    chunks.push(c);
                }
                Ok(_) => {}
                Err(e) => {
                    warn!(format = ext, locator = %loc.describe(), error = %e, "embedded page image skipped")
                }
            }
        }
        if !chunks.is_empty() {
            info!(
                format = ext,
                images = chunks.len(),
                "scanned pages routed to the image path"
            );
            parts.push(LocatedInput::new(
                PreprocessedInput {
                    modality: Modality::Image,
                    detected_mime: format.mime().to_string(),
                    duration_ms: None,
                    chunks,
                },
                Some(LocatorMap {
                    spans: Vec::new(),
                    frames,
                    chunk_starts: Vec::new(),
                }),
            ));
        }
    }

    if parts.is_empty() {
        return Err(EngineError::InvalidMedia(format!(
            "{ext} has no readable text or page images"
        )));
    }
    if let Some(first) = parts.first_mut() {
        first.title = doc.title.clone();
    }
    info!(
        format = ext,
        parts = parts.len(),
        chunks = parts.iter().map(|p| p.input.chunks.len()).sum::<usize>(),
        "document preprocessed"
    );
    Ok(parts)
}
