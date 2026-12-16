//! Meeting transcripts and subtitles: SubRip (`.srt`), WebVTT (`.vtt`, Teams, Zoom,
//! Google Meet, YouTube and Whisper exports) and YouTube SBV (`.sbv`). Each cue becomes an
//! `Utterance` with its speaker (`Person`), the `Recording` it belongs to, and its start
//! and end time in milliseconds, all without a model. The cue text also goes out as prose
//! so a model, or the offline symbolic extractor, reads what was said; each of those
//! facts keeps the cue's time and line.
//!
//! The graph has the shape of a chat export: `Person -SPOKE-> Utterance -PART_OF->
//! Recording`, `Person -PARTICIPATED_IN-> Recording` and `Utterance -NEXT-> Utterance`.

use std::collections::{HashMap, HashSet};

use tracing::info;

use crate::graph::{clip_chars, Graph};
use crate::structured::Extracted;
use crate::{Locator, Role, Segment};

/// Most cues read from one file; the rest are dropped with a warning.
pub const MAX_CUES: usize = 200_000;
/// Longest utterance text kept as a property, in characters.
const MAX_TEXT: usize = 1_000;

/// The subtitle dialect, from the header or the first timing line.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    Srt,
    WebVtt,
    Sbv,
}

impl Dialect {
    pub fn name(self) -> &'static str {
        match self {
            Dialect::Srt => "srt",
            Dialect::WebVtt => "webvtt",
            Dialect::Sbv => "sbv",
        }
    }
}

/// One timed cue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cue {
    /// 1-based line of the timing line (`00:00:05,000 --> 00:00:08,000`).
    pub line: u32,
    pub start_ms: u64,
    pub end_ms: u64,
    pub speaker: Option<String>,
    /// The spoken text, tags and speaker label removed, lines joined with spaces.
    pub text: String,
}

/// What [`parse`] read, with counts of what it skipped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Parsed {
    pub dialect: Dialect,
    pub cues: Vec<Cue>,
    /// Cues whose end comes before their start.
    pub reversed: usize,
    /// Cues with no text left after the tags are removed.
    pub empty: usize,
    /// Cues past [`MAX_CUES`].
    pub truncated: usize,
}

/// True when `head` (the start of a decoded text, BOM and leading blanks removed) is a
/// WebVTT file, or an SRT or SBV file whose first cue is well formed.
pub(crate) fn sniff(head: &str) -> bool {
    if is_vtt_header(head) {
        return true;
    }
    let mut lines = head.lines().map(str::trim).filter(|l| !l.is_empty());
    let Some(first) = lines.next() else {
        return false;
    };
    if timing(first).is_some() {
        return true;
    }
    // SRT: a cue number, then the timing line.
    first.len() <= 9
        && first.bytes().all(|b| b.is_ascii_digit())
        && lines.next().is_some_and(|l| timing(l).is_some())
}

fn is_vtt_header(head: &str) -> bool {
    head.get(..6)
        .is_some_and(|h| h.eq_ignore_ascii_case("WEBVTT"))
        && head[6..]
            .chars()
            .next()
            .is_none_or(|c| c == ' ' || c == '\t' || c == '\n' || c == '\r')
}

/// `HH:MM:SS,mmm`, `HH:MM:SS.mmm`, `MM:SS.mmm` or `H:MM:SS` as milliseconds.
pub fn parse_time(s: &str) -> Option<u64> {
    let s = s.trim();
    let (clock, frac) = match s.find([',', '.']) {
        Some(i) => (&s[..i], Some(&s[i + 1..])),
        None => (s, None),
    };
    let mut parts = clock.split(':');
    let mut fields = [0u64; 3];
    let mut n = 0;
    for p in parts.by_ref() {
        if n == 3 || p.is_empty() || p.len() > 4 || !p.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        fields[n] = p.parse().ok()?;
        n += 1;
    }
    let (h, m, sec) = match n {
        2 => (0, fields[0], fields[1]),
        3 => (fields[0], fields[1], fields[2]),
        _ => return None,
    };
    if m >= 60 || sec >= 60 {
        return None;
    }
    let ms = match frac {
        None => 0,
        Some(f) if !f.is_empty() && f.len() <= 9 && f.bytes().all(|b| b.is_ascii_digit()) => {
            // A decimal fraction: `5` is 500 ms, `0505` is 50 ms.
            let mut digits = [b'0'; 3];
            for (d, b) in digits.iter_mut().zip(f.bytes()) {
                *d = b;
            }
            std::str::from_utf8(&digits).ok()?.parse::<u64>().ok()?
        }
        Some(_) => return None,
    };
    Some(((h * 60 + m) * 60 + sec) * 1000 + ms)
}

/// `HH:MM:SS.mmm`.
pub fn format_ms(ms: u64) -> String {
    let (s, ms) = (ms / 1000, ms % 1000);
    format!(
        "{:02}:{:02}:{:02}.{ms:03}",
        s / 3600,
        (s % 3600) / 60,
        s % 60
    )
}

/// The start and end of a timing line: `a --> b [settings]` (SRT, WebVTT) or `a,b` (SBV).
fn timing(line: &str) -> Option<(u64, u64, Dialect)> {
    let line = line.trim();
    if let Some((a, b)) = line.split_once("-->") {
        let end = b.split_whitespace().next()?;
        let start = parse_time(a)?;
        let dialect = if a.contains(',') {
            Dialect::Srt
        } else {
            Dialect::WebVtt
        };
        return Some((start, parse_time(end)?, dialect));
    }
    // SBV: `0:00:01.000,0:00:04.000`.
    if !line.starts_with(|c: char| c.is_ascii_digit()) || line.len() > 40 {
        return None;
    }
    let (a, b) = line.split_once(',')?;
    if !a.contains(':') || !b.contains(':') {
        return None;
    }
    Some((parse_time(a)?, parse_time(b)?, Dialect::Sbv))
}

/// Removes `<...>` tags (voice, class, italics, bold, cue timestamps) and `{\an8}` style
/// overrides, and decodes the HTML entities subtitles use. Returns the text and the
/// first `<v Name>` voice.
fn strip_tags(s: &str) -> (String, Option<String>) {
    if !s.contains(['<', '{', '&']) {
        return (s.to_string(), None);
    }
    let mut out = String::with_capacity(s.len());
    let mut voice = None;
    let mut rest = s;
    while let Some(i) = rest.find(['<', '{']) {
        out.push_str(&rest[..i]);
        let open = rest.as_bytes()[i];
        let close = if open == b'<' { '>' } else { '}' };
        let tail = &rest[i + 1..];
        let Some(j) = tail.find(close) else {
            out.push_str(&rest[i..]);
            rest = "";
            break;
        };
        let tag = &tail[..j];
        if open == b'{' && !tag.starts_with('\\') {
            // Not a style override: keep the braces as text.
            out.push_str(&rest[i..i + 2 + j]);
        } else if open == b'<' && voice.is_none() {
            if let Some(v) = tag
                .strip_prefix('v')
                .filter(|v| v.starts_with([' ', '.', '\t']))
            {
                // `<v.loud Alex Chen>`: classes, then the name.
                let name = v.trim_start_matches(|c: char| c != ' ' && c != '\t').trim();
                if !name.is_empty() {
                    voice = Some(name.to_string());
                }
            }
        }
        rest = &tail[j + 1..];
    }
    out.push_str(rest);
    if out.contains('&') {
        for (e, r) in [
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&nbsp;", " "),
            ("&lrm;", ""),
            ("&rlm;", ""),
            ("&quot;", "\""),
            ("&#39;", "'"),
            ("&amp;", "&"),
        ] {
            out = out.replace(e, r);
        }
    }
    (out, voice)
}

/// Sound and music cues written in brackets (`[Music]`), which name no speaker.
fn is_sound_label(s: &str) -> bool {
    const SOUNDS: [&str; 16] = [
        "music",
        "applause",
        "laughter",
        "laughs",
        "laughing",
        "inaudible",
        "crosstalk",
        "silence",
        "noise",
        "cheering",
        "foreign",
        "background noise",
        "음악",
        "박수",
        "웃음",
        "silent",
    ];
    let s = s.trim().to_lowercase();
    SOUNDS.iter().any(|w| s == *w)
}

/// `Name:` at the start of a line (Zoom). The name is short, has a letter and no
/// sentence punctuation, so `Note: ...` style prose rarely matches and times never do.
fn colon_speaker(line: &str) -> Option<(String, &str)> {
    let i = line.find([':', '：'])?;
    let name = line[..i].trim();
    let colon_len = line[i..].chars().next()?.len_utf8();
    let rest = &line[i + colon_len..];
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    let chars = name.chars().count();
    if chars == 0
        || chars > 48
        || name.split_whitespace().count() > 5
        || !name.chars().any(char::is_alphabetic)
        || name.starts_with(['-', '>', '[', '('])
        || name.contains(['.', '?', '!', '"', ',', ';', '/', '='])
        || name
            .get(..4)
            .is_some_and(|h| h.eq_ignore_ascii_case("http"))
    {
        return None;
    }
    Some((name.to_string(), rest.trim_start()))
}

/// The speaker of a cue's first line and the line without the label, in the order
/// `Name:`, `[Name]`, `- Name:`, `>> Name:`.
fn line_speaker(line: &str) -> Option<(String, &str)> {
    if let Some(s) = colon_speaker(line) {
        return Some(s);
    }
    if let Some(b) = line.strip_prefix('[') {
        let j = b.find(']')?;
        let name = b[..j].trim();
        let rest = b[j + 1..].trim_start();
        let rest = rest.strip_prefix([':', '：']).unwrap_or(rest).trim_start();
        if name.is_empty() || name.chars().count() > 48 || rest.is_empty() || is_sound_label(name) {
            return None;
        }
        return Some((name.to_string(), rest));
    }
    if let Some(r) = line.strip_prefix("- ").or_else(|| line.strip_prefix('-')) {
        return colon_speaker(r.trim_start());
    }
    if let Some(r) = line.strip_prefix(">>") {
        return colon_speaker(r.trim_start());
    }
    None
}

/// Reads the cue text lines into a cue, or `None` when no text is left.
fn finish(line: u32, start_ms: u64, end_ms: u64, raw: &[&str]) -> Option<Cue> {
    let mut voice = None;
    let mut lines: Vec<String> = Vec::with_capacity(raw.len());
    for l in raw {
        let (t, v) = strip_tags(l);
        if voice.is_none() {
            voice = v;
        }
        let mut one = String::with_capacity(t.len());
        for w in t.split_whitespace() {
            if !one.is_empty() {
                one.push(' ');
            }
            one.push_str(w);
        }
        if !one.is_empty() {
            lines.push(one);
        }
    }
    let mut speaker = voice;
    if speaker.is_none() {
        if let Some(first) = lines.first_mut() {
            if let Some((name, rest)) = line_speaker(first) {
                let rest = rest.to_string();
                speaker = Some(name);
                *first = rest;
            }
        }
    } else if let Some(first) = lines.first_mut() {
        // `<v Alex>Alex: hello` says the name twice.
        if let Some((name, rest)) = colon_speaker(first) {
            if speaker.as_deref() == Some(name.as_str()) {
                *first = rest.to_string();
            }
        }
    }
    let mut text = String::with_capacity(lines.iter().map(|l| l.len() + 1).sum());
    for l in lines.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
        if !text.is_empty() {
            text.push(' ');
        }
        text.push_str(l);
    }
    (!text.is_empty()).then_some(Cue {
        line,
        start_ms,
        end_ms,
        speaker,
        text,
    })
}

/// Parses SRT, WebVTT or SBV text. Never fails: what it cannot read is skipped and
/// counted. Line breaks may be `\n`, `\r\n` or `\r`.
pub fn parse(text: &str) -> Parsed {
    let text = text.trim_start_matches('\u{feff}');
    let mut dialect = if is_vtt_header(text.trim_start()) {
        Some(Dialect::WebVtt)
    } else {
        None
    };
    let mut cues = Vec::new();
    let (mut reversed, mut empty, mut truncated) = (0usize, 0usize, 0usize);
    // The open cue: its timing line, times and raw text lines.
    let mut cur: Option<(u32, u64, u64)> = None;
    let mut raw: Vec<&str> = Vec::new();
    // Inside a WebVTT NOTE, STYLE or REGION block, which ends at a blank line.
    let mut skipping = false;
    let mut close =
        |cur: &mut Option<(u32, u64, u64)>, raw: &mut Vec<&str>, cues: &mut Vec<Cue>| {
            if let Some((line, s, e)) = cur.take() {
                if e < s {
                    reversed += 1;
                } else if cues.len() >= MAX_CUES {
                    truncated += 1;
                } else if let Some(c) = finish(line, s, e, raw) {
                    cues.push(c);
                } else {
                    empty += 1;
                }
            }
            raw.clear();
        };
    let lines = text.split('\n').flat_map(|l| {
        // A lone `\r` (classic Mac) also ends a line.
        let l = l.strip_suffix('\r').unwrap_or(l);
        l.split('\r')
    });
    for (i, l) in lines.enumerate() {
        let n = u32::try_from(i + 1).unwrap_or(u32::MAX);
        let t = l.trim();
        if t.is_empty() {
            close(&mut cur, &mut raw, &mut cues);
            skipping = false;
            continue;
        }
        if skipping {
            continue;
        }
        if let Some((s, e, d)) = timing(t) {
            // SRT without a blank line before the next cue: its number was read as text.
            if cur.is_some()
                && raw
                    .last()
                    .is_some_and(|p| p.len() <= 9 && p.trim().bytes().all(|b| b.is_ascii_digit()))
                && raw.len() > 1
            {
                raw.pop();
            }
            close(&mut cur, &mut raw, &mut cues);
            dialect.get_or_insert(d);
            cur = Some((n, s, e));
            continue;
        }
        if cur.is_some() {
            raw.push(t);
        } else if dialect == Some(Dialect::WebVtt)
            && ["NOTE", "STYLE", "REGION"].iter().any(|k| {
                t == *k || t.starts_with(&format!("{k} ")) || t.starts_with(&format!("{k}\t"))
            })
        {
            skipping = true;
        }
        // Anything else outside a cue (the header, a cue number or id) is not spoken text.
    }
    close(&mut cur, &mut raw, &mut cues);
    Parsed {
        dialect: dialect.unwrap_or(Dialect::Srt),
        cues,
        reversed,
        empty,
        truncated,
    }
}

/// Reads a subtitle or transcript file into a graph of speakers and utterances, with the
/// cue text as prose. Fails with [`crate::Error::Empty`] when it has no cue, so the caller
/// can read it as plain text.
pub(crate) fn convert(text: &str, file: Option<&str>) -> crate::Result<Extracted> {
    let p = parse(text);
    if p.cues.is_empty() {
        info!(
            file = file.unwrap_or(""),
            reversed = p.reversed,
            empty = p.empty,
            "subtitle has no cues"
        );
        return Err(crate::Error::Empty("subtitle"));
    }
    let mut g = Graph::default();
    let title = file
        .map(|f| f.rsplit(['/', '\\']).next().unwrap_or(f).to_string())
        .filter(|f| !f.is_empty())
        .unwrap_or_else(|| "transcript".to_string());
    let at = |c: &Cue| Locator {
        line: Some(c.line),
        timestamp: Some(format_ms(c.start_ms)),
        start_ms: Some(c.start_ms),
        end_ms: Some(c.end_ms),
        ..Locator::default()
    };
    let first = &p.cues[0];
    let rec = g.node(
        format!("rec:{title}"),
        "Recording",
        &title,
        &at(first),
        &first.text,
    );
    g.prop(&rec, "format", p.dialect.name());
    g.prop(&rec, "cues", p.cues.len() as u64);
    g.prop(
        &rec,
        "duration_ms",
        p.cues.iter().map(|c| c.end_ms).max().unwrap_or(0),
    );
    let mut speakers: HashSet<&str> = HashSet::new();
    let mut names: HashMap<String, usize> = HashMap::new();
    let mut prose = Vec::with_capacity(p.cues.len());
    let mut prev: Option<String> = None;
    for (i, c) in p.cues.iter().enumerate() {
        let loc = at(c);
        let start = format_ms(c.start_ms);
        let base = match &c.speaker {
            Some(s) => format!("{s} {start}"),
            None => format!("Cue {} {start}", i + 1),
        };
        let seen = names.entry(base.clone()).or_insert(0);
        *seen += 1;
        let name = if *seen == 1 {
            base
        } else {
            format!("{base} #{seen}")
        };
        let uk = g.node(format!("utt:{i}"), "Utterance", &name, &loc, &c.text);
        g.prop(&uk, "text", clip_chars(&c.text, MAX_TEXT));
        g.prop(&uk, "start", start.as_str());
        g.prop(&uk, "end", format_ms(c.end_ms));
        g.prop(&uk, "start_ms", c.start_ms);
        g.prop(&uk, "end_ms", c.end_ms);
        g.edge("PART_OF", &uk, &rec, &loc, &c.text);
        let spoken = match &c.speaker {
            Some(s) => {
                g.prop(&uk, "speaker", s.as_str());
                let pk = format!("person:{s}");
                // A speaker is cited where they first speak; each utterance has its own
                // `SPOKE`. Citing every cue would rescan up to 64 citations per cue.
                if speakers.insert(s.as_str()) {
                    g.node(pk.as_str(), "Person", s, &loc, &c.text);
                    g.edge("PARTICIPATED_IN", &pk, &rec, &loc, &c.text);
                }
                g.edge("SPOKE", &pk, &uk, &loc, &c.text);
                format!("{s}: {}", c.text)
            }
            None => c.text.clone(),
        };
        if let Some(pk) = prev.replace(uk.clone()) {
            g.edge("NEXT", &pk, &uk, &loc, &c.text);
        }
        prose.push(Segment::text(Role::Body, loc, spoken));
    }
    if p.reversed > 0 {
        g.warn(format!(
            "{} subtitle cues skipped: end time before start time",
            p.reversed
        ));
    }
    if p.truncated > 0 {
        g.warn(format!(
            "{} subtitle cues dropped past the limit of {MAX_CUES}",
            p.truncated
        ));
    }
    info!(
        file = file.unwrap_or(""),
        dialect = p.dialect.name(),
        cues = p.cues.len(),
        speakers = speakers.len(),
        skipped_reversed = p.reversed,
        skipped_empty = p.empty,
        truncated = p.truncated,
        "subtitle read"
    );
    Ok(Extracted {
        graph: g,
        prose,
        title: Some(title),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speakers(p: &Parsed) -> Vec<Option<&str>> {
        p.cues.iter().map(|c| c.speaker.as_deref()).collect()
    }

    #[test]
    fn subtitle_srt_cues_and_times() {
        let srt = "1\n00:00:01,000 --> 00:00:04,500\nHello <i>there</i>.\nSecond line\n\n\
                   2\n00:01:02,250 --> 00:01:05,000\nAlex Chen: We ship on Friday.\n";
        let p = parse(srt);
        assert_eq!(p.dialect, Dialect::Srt);
        assert_eq!(p.cues.len(), 2);
        assert_eq!(p.cues[0].start_ms, 1_000);
        assert_eq!(p.cues[0].end_ms, 4_500);
        assert_eq!(p.cues[0].line, 2);
        assert_eq!(p.cues[0].text, "Hello there. Second line");
        assert_eq!(p.cues[1].start_ms, 62_250);
        assert_eq!(p.cues[1].text, "We ship on Friday.");
        assert_eq!(speakers(&p), vec![None, Some("Alex Chen")]);
        assert!(sniff(srt));
    }

    #[test]
    fn subtitle_webvtt_teams_voice_tags() {
        let vtt =
            "WEBVTT\n\nNOTE exported by Teams\nwith two lines\n\nSTYLE\n::cue { color: red }\n\n\
                   REGION\nid:fred\n\n\
                   a1b2/12-0\n00:00:05.000 --> 00:00:08.000 align:start position:10%\n\
                   <v Alex Chen>We start <c.yellow>Atlas</c> <00:00:06.500>today.</v>\n\n\
                   00:09.250 --> 00:12.000\n<v.loud Dana Kim>I own the <b>budget</b>.</v>\n\n\
                   00:00:12.000 --> 00:00:13.000\n<v Alex Chen>Great &amp; thanks.</v>\n";
        let p = parse(vtt);
        assert_eq!(p.dialect, Dialect::WebVtt);
        assert_eq!(p.cues.len(), 3);
        assert_eq!(
            speakers(&p),
            vec![Some("Alex Chen"), Some("Dana Kim"), Some("Alex Chen")]
        );
        assert_eq!(p.cues[0].text, "We start Atlas today.");
        assert_eq!((p.cues[0].start_ms, p.cues[0].end_ms), (5_000, 8_000));
        assert_eq!((p.cues[1].start_ms, p.cues[1].end_ms), (9_250, 12_000));
        assert_eq!(p.cues[1].text, "I own the budget.");
        assert_eq!(p.cues[2].text, "Great & thanks.");
        assert!(sniff(vtt));
        assert!(!sniff("WEBVTTX nope"));
    }

    #[test]
    fn subtitle_zoom_and_other_speaker_labels() {
        let vtt = "WEBVTT\n\n1\n00:00:01.000 --> 00:00:02.000\nAlex Chen: Morning all.\n\n\
                   2\n00:00:02.000 --> 00:00:03.000\n[Dana Kim] Hi Alex.\n\n\
                   3\n00:00:03.000 --> 00:00:04.000\n- Lee Min: Present.\n\n\
                   4\n00:00:04.000 --> 00:00:05.000\n>> Sam Ortiz: Joining late.\n\n\
                   5\n00:00:05.000 --> 00:00:06.000\n[Music] la la\n\n\
                   6\n00:00:06.000 --> 00:00:07.000\nThe ratio is 3:1 today.\n\n\
                   7\n00:00:07.000 --> 00:00:08.000\nAlex Chen: Second cue, same speaker.\n";
        let p = parse(vtt);
        assert_eq!(
            p.cues.len(),
            7,
            "consecutive cues of one speaker stay separate"
        );
        assert_eq!(
            speakers(&p),
            vec![
                Some("Alex Chen"),
                Some("Dana Kim"),
                Some("Lee Min"),
                Some("Sam Ortiz"),
                None,
                None,
                Some("Alex Chen")
            ]
        );
        assert_eq!(p.cues[0].text, "Morning all.");
        assert_eq!(p.cues[1].text, "Hi Alex.");
        assert_eq!(p.cues[4].text, "[Music] la la");
    }

    #[test]
    fn subtitle_sbv_youtube() {
        let sbv = "0:00:01.000,0:00:04.000\nWelcome to the channel.\n\n\
                   0:00:04.500,0:00:07.250\nHost: Today we test Atlas.\n";
        let p = parse(sbv);
        assert_eq!(p.dialect, Dialect::Sbv);
        assert_eq!(p.cues.len(), 2);
        assert_eq!((p.cues[1].start_ms, p.cues[1].end_ms), (4_500, 7_250));
        assert_eq!(speakers(&p), vec![None, Some("Host")]);
        assert!(sniff(sbv));
    }

    #[test]
    fn subtitle_damaged_input() {
        // CRLF, BOM, a missing number, no blank line between cues, extra blank lines,
        // a reversed cue and a cue with only tags.
        let srt = "\u{feff}1\r\n00:00:01,000 --> 00:00:02,000\r\nOne\r\n2\r\n\
                   00:00:02,000 --> 00:00:03,000\r\nTwo\r\n\r\n\r\n\r\n\
                   00:00:04,000 --> 00:00:03,500\r\nBackwards\r\n\r\n\
                   4\r\n00:00:05,000 --> 00:00:06,000\r\n<i></i>\r\n\r\n\
                   5\r\n00:00:07,000 --> 00:00:08,000\r\nFive\r\n";
        let p = parse(srt);
        let texts: Vec<&str> = p.cues.iter().map(|c| c.text.as_str()).collect();
        assert_eq!(texts, vec!["One", "Two", "Five"]);
        assert_eq!(p.reversed, 1);
        assert_eq!(p.empty, 1);
        // Garbage and half lines never panic.
        for junk in [
            "",
            "WEBVTT",
            "-->",
            "00:00 --> ",
            "1\n99:99:99,999 --> 00:00:01,000\nx",
            "0:00:01.000,\n",
            "<v ",
            "{\\an8",
            "00:00:01.000 --> 00:00:02.000\n<v Alex",
        ] {
            let _ = parse(junk);
        }
        assert!(convert("WEBVTT\n\nNOTE only a note\n", None).is_err());
        assert_eq!(parse_time("01:02:03,004"), Some(3_723_004));
        assert_eq!(parse_time("02:03.5"), Some(123_500));
        assert_eq!(parse_time("1:00:00"), Some(3_600_000));
        assert_eq!(parse_time("aa:bb"), None);
        assert_eq!(parse_time("00:61:00.000"), None);
        assert_eq!(format_ms(3_723_004), "01:02:03.004");
    }

    #[test]
    fn subtitle_graph_shape() {
        let vtt = "WEBVTT\n\n00:00:05.000 --> 00:00:08.000\n<v Alex Chen>Hello.</v>\n\n\
                   00:00:08.000 --> 00:00:09.000\n<v Dana Kim>Hi.</v>\n\n\
                   00:00:09.000 --> 00:00:10.000\nNo speaker here.\n";
        let out = convert(vtt, Some("meeting.vtt")).unwrap();
        let g = &out.graph;
        let count = |k: &str| g.nodes.iter().filter(|n| n.kind == k).count();
        let edges = |k: &str| g.edges.iter().filter(|e| e.kind == k).count();
        assert_eq!(count("Recording"), 1);
        assert_eq!(count("Person"), 2);
        assert_eq!(count("Utterance"), 3);
        assert_eq!(edges("SPOKE"), 2);
        assert_eq!(edges("PART_OF"), 3);
        assert_eq!(edges("PARTICIPATED_IN"), 2);
        assert_eq!(edges("NEXT"), 2);
        let u = g.get("utt:0").unwrap();
        assert_eq!(u.props["start_ms"], 5_000);
        assert_eq!(u.props["end_ms"], 8_000);
        assert_eq!(u.props["start"], "00:00:05.000");
        assert_eq!(u.cites[0].at.start_ms, Some(5_000));
        assert_eq!(u.cites[0].at.line, Some(3));
        assert_eq!(out.prose.len(), 3);
        assert_eq!(out.prose[0].as_text(), Some("Alex Chen: Hello."));
        assert_eq!(out.prose[0].locator.end_ms, Some(8_000));
    }

    #[test]
    fn subtitle_cue_limit() {
        let mut s = String::new();
        for i in 0..(MAX_CUES + 3) {
            s.push_str(&format!(
                "{} --> {}\nx\n\n",
                format_ms(i as u64),
                format_ms(i as u64 + 1)
            ));
        }
        let p = parse(&s);
        assert_eq!(p.cues.len(), MAX_CUES);
        assert_eq!(p.truncated, 3);
    }
}
