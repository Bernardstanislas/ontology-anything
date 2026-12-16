//! PowerPoint 97-2003 presentations (`.ppt`), written from the public [MS-PPT] layout.
//!
//! `Current User` points at the newest UserEditAtom in `PowerPoint Document`; the chain
//! of edits gives the persist directory (object id -> byte offset), which locates the
//! DocumentContainer. Its SlideListWithText for slides lists every slide in order with
//! the placeholder text (TextCharsAtom as UTF-16, TextBytesAtom as Latin-1); each
//! slide's own container adds text boxes drawn outside placeholders and names its
//! notes page, whose text becomes speaker notes. A file without a readable edit chain
//! is scanned record by record instead. An encrypted file (CryptSession10Container)
//! is refused.

use std::collections::{HashMap, HashSet};
use std::time::Instant;

use tracing::{debug, info};

use crate::cfb::Cfb;
use crate::ole::{self, clean_line, latin1, u32_at, utf16le, Reader, MAX_DEPTH, MAX_RECORDS};
use crate::{Document, Error, Format, Locator, Role, Segment};

const FMT: &str = "ppt";

const DOCUMENT: u16 = 0x03E8;
const SLIDE: u16 = 0x03EE;
const SLIDE_ATOM: u16 = 0x03EF;
const NOTES: u16 = 0x03F0;
const SLIDE_PERSIST_ATOM: u16 = 0x03F3;
const SLWT: u16 = 0x0FF0;
const USER_EDIT_ATOM: u16 = 0x0FF5;
const PERSIST_DIRECTORY_ATOM: u16 = 0x1772;
const TEXT_CHARS_ATOM: u16 = 0x0FA0;
const TEXT_BYTES_ATOM: u16 = 0x0FA8;
const CRYPT_SESSION: u16 = 0x2F14;
const ENCRYPTED_TOKEN: u32 = 0xF3D1_C4DF;

fn protected() -> Error {
    Error::Protected {
        format: FMT,
        reason: "the presentation is encrypted or password protected",
    }
}

#[derive(Clone, Copy)]
struct Rec<'a> {
    container: bool,
    instance: u16,
    ty: u16,
    body: &'a [u8],
}

fn rec_at(b: &[u8], pos: usize) -> crate::Result<(Rec<'_>, usize)> {
    let mut r = Reader::at(b, pos, FMT);
    let vi = r.u16()?;
    let ty = r.u16()?;
    let len = r.u32()? as usize;
    let body = r.bytes(len)?;
    Ok((
        Rec {
            container: vi & 0xF == 0xF,
            instance: vi >> 4,
            ty,
            body,
        },
        r.pos,
    ))
}

/// The direct children of a container body.
fn children(body: &[u8]) -> crate::Result<Vec<Rec<'_>>> {
    let mut out = Vec::new();
    let mut pos = 0;
    while pos + 8 <= body.len() {
        let (rec, next) = rec_at(body, pos)?;
        out.push(rec);
        if out.len() > MAX_RECORDS {
            return Err(crate::malformed(FMT, "too many records"));
        }
        pos = next;
    }
    Ok(out)
}

fn atom_text(rec: &Rec) -> Option<String> {
    let raw = match rec.ty {
        TEXT_CHARS_ATOM => utf16le(rec.body),
        TEXT_BYTES_ATOM => latin1(rec.body),
        _ => return None,
    };
    let lines: Vec<String> = raw
        .split(['\r', '\x0b', '\n'])
        .map(clean_line)
        .filter(|l| !l.is_empty() && l != "*")
        .collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Every text atom under a record, depth first.
fn texts_in(rec: &Rec, depth: usize, out: &mut Vec<String>, budget: &mut usize) {
    if let Some(t) = atom_text(rec) {
        out.push(t);
        return;
    }
    if !rec.container || depth >= MAX_DEPTH {
        return;
    }
    let Ok(kids) = children(rec.body) else {
        return;
    };
    for k in &kids {
        if *budget == 0 {
            return;
        }
        *budget -= 1;
        texts_in(k, depth + 1, out, budget);
    }
}

/// Persist object id -> byte offset, merged over the edit chain (newest wins), and the
/// DocumentContainer's id.
fn persist_directory(
    pd: &[u8],
    cu: Option<&[u8]>,
) -> crate::Result<Option<(HashMap<u32, usize>, u32)>> {
    let Some(cu) = cu else {
        return Ok(None);
    };
    // CurrentUserAtom: header, size, headerToken, offsetToCurrentEdit.
    if u32_at(cu, 12) == Some(ENCRYPTED_TOKEN) {
        return Err(protected());
    }
    let Some(mut edit) = u32_at(cu, 16).map(|v| v as usize) else {
        return Ok(None);
    };
    let mut map: HashMap<u32, usize> = HashMap::new();
    let mut doc_ref: Option<u32> = None;
    let mut seen = HashSet::new();
    while edit != 0 && seen.insert(edit) && seen.len() < 4096 {
        let Ok((ue, _)) = rec_at(pd, edit) else {
            return Ok(None);
        };
        if ue.ty != USER_EDIT_ATOM {
            return Ok(None);
        }
        if doc_ref.is_none() {
            if ue.body.len() >= 32 && u32_at(ue.body, 28).unwrap_or(0) != 0 {
                return Err(protected());
            }
            doc_ref = u32_at(ue.body, 16);
        }
        let dir_at = u32_at(ue.body, 12).unwrap_or(0) as usize;
        let Ok((dir, _)) = rec_at(pd, dir_at) else {
            return Ok(None);
        };
        if dir.ty != PERSIST_DIRECTORY_ATOM {
            return Ok(None);
        }
        let mut r = Reader::new(dir.body, FMT);
        while r.remaining() >= 4 {
            let v = r.u32()?;
            let (first, count) = (v & 0xF_FFFF, v >> 20);
            for k in 0..count {
                let off = r.u32()? as usize;
                map.entry(first + k).or_insert(off);
            }
        }
        edit = u32_at(ue.body, 8).unwrap_or(0) as usize;
    }
    Ok(doc_ref.map(|d| (map, d)))
}

struct Slide {
    persist: Option<u32>,
    texts: Vec<String>,
    notes: Vec<String>,
}

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let started = Instant::now();
    let cfb = Cfb::open_as(data, FMT)?;
    let pd = cfb.read("PowerPoint Document")?;
    let cu = cfb.read("Current User").ok();

    // Top-level records, for the encryption check and the fallback scan. Padding or a
    // damaged tail after the last whole record is ignored.
    let mut top = Vec::new();
    let mut pos = 0;
    while let Ok((rec, next)) = rec_at(&pd, pos) {
        top.push(rec);
        if top.len() > MAX_RECORDS {
            return Err(crate::malformed(FMT, "too many records"));
        }
        pos = next;
    }
    if top.is_empty() {
        return Err(crate::malformed(
            FMT,
            "PowerPoint Document holds no records",
        ));
    }
    if top.iter().any(|r| r.ty == CRYPT_SESSION) {
        return Err(protected());
    }
    let mut doc = Document::new(Format::Ppt);
    doc.title = ole::summary_title(&cfb);

    let persist = persist_directory(&pd, cu.as_deref())?;
    let at = |id: u32| -> Option<Rec<'_>> {
        let (map, _) = persist.as_ref()?;
        rec_at(&pd, *map.get(&id)?).ok().map(|(r, _)| r)
    };
    let document = persist
        .as_ref()
        .and_then(|(_, d)| at(*d))
        .filter(|r| r.ty == DOCUMENT)
        .or_else(|| {
            debug!("ppt edit chain unreadable; scanning records in file order");
            top.iter().copied().find(|r| r.ty == DOCUMENT)
        })
        .ok_or_else(|| crate::malformed(FMT, "no DocumentContainer"))?;

    let mut slides: Vec<Slide> = Vec::new();
    let mut notes_by_id: HashMap<u32, u32> = HashMap::new();
    for list in children(document.body)?
        .into_iter()
        .filter(|r| r.ty == SLWT)
    {
        let kids = children(list.body)?;
        match list.instance {
            0 => {
                for k in &kids {
                    if k.ty == SLIDE_PERSIST_ATOM {
                        slides.push(Slide {
                            persist: u32_at(k.body, 0),
                            texts: Vec::new(),
                            notes: Vec::new(),
                        });
                    } else if let (Some(t), Some(s)) = (atom_text(k), slides.last_mut()) {
                        s.texts.push(t);
                    }
                }
            }
            2 => {
                for k in kids.iter().filter(|k| k.ty == SLIDE_PERSIST_ATOM) {
                    if let (Some(p), Some(id)) = (u32_at(k.body, 0), u32_at(k.body, 12)) {
                        notes_by_id.insert(id, p);
                    }
                }
            }
            _ => {}
        }
    }

    let mut budget = MAX_RECORDS;
    if persist.is_some() {
        for s in &mut slides {
            let Some(slide) = s.persist.and_then(at).filter(|r| r.ty == SLIDE) else {
                continue;
            };
            let mut drawn = Vec::new();
            let mut notes_ref = None;
            for k in children(slide.body).unwrap_or_default() {
                if k.ty == SLIDE_ATOM {
                    notes_ref = u32_at(k.body, 16).filter(|&n| n != 0);
                } else {
                    texts_in(&k, 1, &mut drawn, &mut budget);
                }
            }
            for t in drawn {
                if !s.texts.contains(&t) {
                    s.texts.push(t);
                }
            }
            if let Some(n) = notes_ref
                .and_then(|id| notes_by_id.get(&id).copied())
                .and_then(at)
                .filter(|r| r.ty == NOTES)
            {
                texts_in(&n, 0, &mut s.notes, &mut budget);
            }
        }
    } else {
        // File order: the n-th NotesContainer belongs to the n-th slide.
        let notes: Vec<Rec> = top.iter().copied().filter(|r| r.ty == NOTES).collect();
        for (s, n) in slides.iter_mut().zip(&notes) {
            texts_in(n, 0, &mut s.notes, &mut budget);
        }
    }

    for (i, s) in slides.iter().enumerate() {
        let n = (i + 1) as u32;
        if !s.texts.is_empty() {
            doc.segments.push(Segment::text(
                Role::Body,
                Locator {
                    slide: Some(n),
                    ..Locator::default()
                },
                s.texts.join("\n"),
            ));
        }
        if !s.notes.is_empty() {
            doc.segments.push(Segment::text(
                Role::Notes,
                Locator {
                    slide: Some(n),
                    section: Some("notes".to_string()),
                    ..Locator::default()
                },
                s.notes.join("\n"),
            ));
        }
    }
    info!(
        format = FMT,
        bytes = data.len(),
        slides = slides.len(),
        segments = doc.segments.len(),
        persist_directory = persist.is_some(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "ppt read"
    );
    Ok(doc)
}
