use std::borrow::Cow;

use tracing::info;

use crate::config::PreprocessingConfig;
use crate::error::{EngineError, Result};
use crate::ir::{Modality, Provenance};
use crate::preprocess::{MultimodalChunk, PreprocessedInput};

/// Legacy encodings tried, in order, when text is not UTF-8. Each must decode the whole
/// input without a single invalid sequence, which multi-byte CJK encodings rarely do by
/// accident. `windows-1252` (Western Excel exports) comes last since it accepts almost
/// any byte; the caller still rejects results full of control characters.
const LEGACY: [&encoding_rs::Encoding; 5] = [
    encoding_rs::EUC_KR,
    encoding_rs::SHIFT_JIS,
    encoding_rs::GBK,
    encoding_rs::BIG5,
    encoding_rs::WINDOWS_1252,
];

/// Text bytes as a string: a UTF-8 BOM is dropped, UTF-16 with a BOM, a declared UTF-16
/// charset or a NUL pattern of BOM-less UTF-16 is decoded, and
/// other non-UTF-8 input is decoded with the `charset` of `claimed` (if any) or the
/// first [`LEGACY`] encoding that reads it without an invalid sequence. `None` when nothing fits.
pub fn decode_text<'a>(data: &'a [u8], claimed: Option<&str>) -> Option<Cow<'a, str>> {
    if let Some((enc, bom)) = encoding_rs::Encoding::for_bom(data) {
        let body = &data[bom..];
        if enc == encoding_rs::UTF_8 {
            return std::str::from_utf8(body).ok().map(Cow::Borrowed);
        }
        let text = enc.decode_without_bom_handling_and_without_replacement(body)?;
        info!(
            encoding = enc.name(),
            bytes = data.len(),
            "text decoded from BOM encoding"
        );
        return Some(Cow::Owned(text.into_owned()));
    }
    let label = claimed.and_then(|c| {
        c.split(';').skip(1).find_map(|p| {
            let (k, v) = p.split_once('=')?;
            k.trim()
                .eq_ignore_ascii_case("charset")
                .then(|| v.trim().trim_matches('"').to_string())
        })
    });
    let named = label.and_then(|l| encoding_rs::Encoding::for_label(l.as_bytes()));
    if data.contains(&0) {
        // NUL bytes only occur in text as UTF-16 without a BOM: decode it with the
        // declared charset, or with the byte order its NUL pattern points to.
        let enc = named
            .filter(|e| *e == encoding_rs::UTF_16LE || *e == encoding_rs::UTF_16BE)
            .or_else(|| utf16_by_nuls(data))?;
        let text = enc.decode_without_bom_handling_and_without_replacement(data)?;
        info!(
            encoding = enc.name(),
            bytes = data.len(),
            declared = named.is_some(),
            "text decoded as BOM-less UTF-16"
        );
        return Some(Cow::Owned(text.into_owned()));
    }
    if let Ok(s) = std::str::from_utf8(data) {
        return Some(Cow::Borrowed(s));
    }
    let decode = |enc: &'static encoding_rs::Encoding| {
        let text = enc.decode_without_bom_handling_and_without_replacement(data)?;
        info!(
            encoding = enc.name(),
            bytes = data.len(),
            "text decoded from legacy encoding"
        );
        Some(Cow::Owned(text.into_owned()))
    };
    if let Some(text) = named.and_then(decode) {
        return Some(text);
    }
    // CP949 and Shift_JIS both read most double-byte text without an error; the one
    // that needs fewer rare characters (UHC extension syllables, half-width katakana)
    // is the encoding the file was written in.
    let (kr, jp) = (rare_cp949(data), rare_shift_jis(data));
    let order: &[&'static encoding_rs::Encoding] = if jp < kr {
        &[encoding_rs::SHIFT_JIS, encoding_rs::EUC_KR]
    } else {
        &[encoding_rs::EUC_KR, encoding_rs::SHIFT_JIS]
    };
    order.iter().chain(&LEGACY[2..]).find_map(|enc| decode(enc))
}

/// Double-byte pairs outside KS X 1001 (CP949's UHC extension, rare in real Korean text).
fn rare_cp949(data: &[u8]) -> usize {
    let (mut i, mut rare) = (0usize, 0usize);
    while i < data.len() {
        let b = data[i];
        if b < 0x80 {
            i += 1;
            continue;
        }
        let t = data.get(i + 1).copied().unwrap_or(0);
        rare += usize::from(b < 0xA1 || t < 0xA1);
        i += 2;
    }
    rare
}

/// Half-width katakana bytes of Shift_JIS, rare in real Japanese text.
fn rare_shift_jis(data: &[u8]) -> usize {
    let (mut i, mut rare) = (0usize, 0usize);
    while i < data.len() {
        let b = data[i];
        match b {
            0x81..=0x9F | 0xE0..=0xFC => i += 2,
            0xA1..=0xDF => {
                rare += 1;
                i += 1;
            }
            _ => i += 1,
        }
    }
    rare
}

/// UTF-16 byte order of BOM-less input, chosen by decoding both orders. Each order must
/// read as text ([`is_texty`] for at least 97% of its characters), and the one whose
/// characters are more often ASCII, Hangul or kana wins: the wrong order turns ASCII
/// punctuation and line breaks into `U+xx00` and Hangul into scattered code points. NUL
/// parity alone cannot decide, since Korean text full of `대` (U+B300) or `가` (U+AC00)
/// puts as many NULs in the high byte as its commas put in the low byte.
fn utf16_by_nuls(data: &[u8]) -> Option<&'static encoding_rs::Encoding> {
    if data.len() < 4 || !data.len().is_multiple_of(2) {
        return None;
    }
    let (mut even, mut odd) = (0usize, 0usize);
    for (i, b) in data.iter().enumerate() {
        if *b == 0 {
            if i % 2 == 0 {
                even += 1
            } else {
                odd += 1
            }
        }
    }
    let mut best: Option<(usize, bool, &'static encoding_rs::Encoding)> = None;
    for (enc, parity) in [
        (encoding_rs::UTF_16LE, odd >= even),
        (encoding_rs::UTF_16BE, even > odd),
    ] {
        let Some(text) = enc.decode_without_bom_handling_and_without_replacement(data) else {
            continue;
        };
        let (mut total, mut plausible, mut common) = (0usize, 0usize, 0usize);
        for c in text.chars() {
            total += 1;
            plausible += usize::from(is_texty(c));
            common += usize::from(
                c.is_ascii()
                    || matches!(c as u32, 0xac00..=0xd7a3 | 0x1100..=0x11ff | 0x3040..=0x30ff),
            );
        }
        if plausible * 100 < total.max(1) * 97 {
            tracing::debug!(
                encoding = enc.name(),
                plausible,
                total,
                even,
                odd,
                "NUL pattern looked like UTF-16 but text did not"
            );
            continue;
        }
        if best.is_none_or(|(c, p, _)| (common, parity) > (c, p)) {
            best = Some((common, parity, enc));
        }
    }
    best.map(|(_, _, enc)| enc)
}

/// A character common in real text: printable ASCII, whitespace, Latin (with combining
/// marks, so NFD text from macOS reads), Greek, Cyrillic, Hebrew, Arabic, Indic, Thai,
/// Hangul (syllables and the conjoining jamo of NFD Hangul), kana, CJK, punctuation,
/// symbols, fullwidth forms and emoji.
fn is_texty(c: char) -> bool {
    matches!(c as u32,
        0x09 | 0x0a | 0x0d | 0x20..=0x7e | 0xa0..=0x52f | 0x590..=0x6ff | 0x900..=0xeff
        | 0x1100..=0x11ff | 0x1e00..=0x1fff | 0x2000..=0x2bff | 0x2e80..=0x2fdf | 0x3000..=0x33ff
        | 0x3400..=0x4dbf | 0x4e00..=0x9fff | 0xa960..=0xa97f | 0xac00..=0xd7a3 | 0xd7b0..=0xd7ff
        | 0xf900..=0xfaff | 0xfe00..=0xfe0f | 0xfe30..=0xfe4f | 0xfeff | 0xff00..=0xffef
        | 0x1f000..=0x1faff | 0x20000..=0x3134f)
}

/// True for an HTML MIME type (`text/html`, `application/xhtml+xml`).
pub fn is_html(mime: &str) -> bool {
    let base = mime
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    base == "text/html" || base == "application/xhtml+xml"
}

pub fn preprocess_text(
    data: &[u8],
    detected_mime: String,
    cfg: &PreprocessingConfig,
) -> Result<PreprocessedInput> {
    let text = std::str::from_utf8(data)
        .map_err(|e| EngineError::InvalidMedia(format!("invalid UTF-8 text: {e}")))?;

    if text.trim().is_empty() {
        return Err(EngineError::InvalidMedia(
            "text input is empty or whitespace only".to_string(),
        ));
    }

    let max_chars = cfg.text_chunk_chars.max(200);
    let overlap_ratio = cfg.text_overlap_ratio.clamp(0.0, 0.4);
    let overlap_chars = ((max_chars as f32) * overlap_ratio) as usize;

    // Only one chunk's worth of `(byte, char)` pairs is held at a time: a pair per
    // character of the whole text is 16 bytes a character, several times the input.
    let mut window: Vec<(usize, char)> = Vec::with_capacity(max_chars + 1);
    let mut chunks = Vec::new();
    let mut start_char = 0usize;
    let mut byte_start = 0usize;
    let mut chunk_id = 0usize;

    loop {
        window.clear();
        window.extend(
            text[byte_start..]
                .char_indices()
                .take(max_chars + 1)
                .map(|(i, c)| (byte_start + i, c)),
        );
        // More than `max_chars` characters left: this chunk does not reach the end.
        let more = window.len() > max_chars;
        let mut end_rel = window.len().min(max_chars);

        // Prefer breaking at paragraph or sentence boundary if not at end of text
        if more {
            let search_floor = max_chars * 2 / 3;
            let mut best_break = None;
            for idx in (search_floor..end_rel).rev() {
                let c = window[idx].1;
                if c == '\n' || c == '.' || c == '!' || c == '?' || c == '。' {
                    best_break = Some(idx + 1);
                    break;
                }
            }
            if let Some(b) = best_break {
                end_rel = b;
            }
        }

        let end_char = start_char + end_rel;
        let byte_end = if more { window[end_rel].0 } else { text.len() };

        let slice = &text[byte_start..byte_end];
        chunks.push(MultimodalChunk {
            chunk_id,
            modality: Modality::Text,
            text: Some(slice.to_string()),
            images: Vec::new(),
            audio: None,
            provenance: Provenance {
                modality: Modality::Text,
                chunk_id: Some(chunk_id),
                char_start: Some(start_char),
                char_end: Some(end_char),
                frame_index: None,
                start_ms: None,
                end_ms: None,
                evidence: None,
                bbox: None,
                verified: None,
                doc: Default::default(),
            },
        });

        chunk_id += 1;
        if !more {
            break;
        }
        let next_start = end_char.saturating_sub(overlap_chars);
        let next_start = if next_start <= start_char {
            end_char
        } else {
            next_start
        };
        byte_start = window[next_start - start_char].0;
        start_char = next_start;
    }

    Ok(PreprocessedInput {
        modality: Modality::Text,
        detected_mime,
        duration_ms: None,
        chunks,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Chunk spans as the chunker computed them before it kept only one window: a
    /// `(byte, char)` pair for every character of the text.
    fn reference(
        text: &str,
        max_chars: usize,
        overlap_chars: usize,
    ) -> Vec<(usize, usize, String)> {
        let ci: Vec<(usize, char)> = text.char_indices().collect();
        let total = ci.len();
        let (mut out, mut start) = (Vec::new(), 0usize);
        while start < total {
            let mut end = (start + max_chars).min(total);
            if end < total {
                let floor = start + (max_chars * 2 / 3);
                if let Some(idx) = (floor..end)
                    .rev()
                    .find(|&i| matches!(ci[i].1, '\n' | '.' | '!' | '?' | '。'))
                {
                    end = idx + 1;
                }
            }
            let b0 = ci[start].0;
            let b1 = if end < total { ci[end].0 } else { text.len() };
            out.push((start, end, text[b0..b1].to_string()));
            if end >= total {
                break;
            }
            let next = end.saturating_sub(overlap_chars);
            start = if next <= start { end } else { next };
        }
        out
    }

    #[test]
    fn windowed_chunks_match_the_whole_text_reference() {
        let mut texts = vec![
            "a".to_string(),
            "short text.".to_string(),
            "x".repeat(200),
            "x".repeat(201),
            "x".repeat(1000),
        ];
        let mut mixed = String::new();
        for i in 0..400 {
            mixed.push_str(&format!("행 {i}, 도시 é{}。 ", i % 7));
            if i % 9 == 0 {
                mixed.push('\n');
            }
            if i % 13 == 0 {
                mixed.push_str("Done! Next? ");
            }
        }
        texts.push(mixed);
        texts.push("order_id,city\n".to_string() + &"ORD-1,Seoul\n".repeat(300));
        for text in &texts {
            for (max, ratio) in [(200usize, 0.12f32), (200, 0.0), (250, 0.4), (3000, 0.12)] {
                let cfg = PreprocessingConfig {
                    text_chunk_chars: max,
                    text_overlap_ratio: ratio,
                    ..PreprocessingConfig::default()
                };
                let got = preprocess_text(text.as_bytes(), "text/plain".into(), &cfg).unwrap();
                let got: Vec<(usize, usize, String)> = got
                    .chunks
                    .into_iter()
                    .map(|c| {
                        (
                            c.provenance.char_start.unwrap(),
                            c.provenance.char_end.unwrap(),
                            c.text.unwrap(),
                        )
                    })
                    .collect();
                let overlap = ((max as f32) * ratio) as usize;
                assert_eq!(
                    got,
                    reference(text, max, overlap),
                    "max {max} ratio {ratio}"
                );
            }
        }
    }
}
