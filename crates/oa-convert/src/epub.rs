//! EPUB: a ZIP with an OPF package whose spine lists the chapters in reading order.

use std::collections::HashMap;
use tracing::{debug, info};

use crate::html::html_to_blocks;
use crate::xml::{walk, Ev};
use crate::zipx::{resolve, Archive};
use crate::{Document, Format, Locator, Role, Segment};

/// Decodes `%20`-style escapes in a manifest href.
fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

pub(crate) fn convert(data: &[u8]) -> crate::Result<Document> {
    let mut zip = Archive::open(data, "epub")?;
    let mut doc = Document::new(Format::Epub);
    doc.damage = zip.damage();

    let container = zip.text("META-INF/container.xml")?;
    let mut opf_path = None;
    let _ = walk(&container, |ev| {
        if let Ev::Start { ref name, .. } = ev {
            if name == "rootfile" && opf_path.is_none() {
                opf_path = ev.attr("full-path").map(str::to_string);
            }
        }
    });
    let opf_path =
        opf_path.ok_or_else(|| crate::malformed("epub", "container.xml names no rootfile"))?;
    let opf_dir = opf_path
        .rsplit_once('/')
        .map(|(d, _)| d.to_string())
        .unwrap_or_default();
    let opf = zip.text(&opf_path)?;

    let mut manifest: HashMap<String, (String, String)> = HashMap::new();
    let mut spine: Vec<String> = Vec::new();
    let mut in_title = false;
    let mut title = String::new();
    walk(&opf, |ev| match ev {
        Ev::Start { ref name, .. } => match name.as_str() {
            "item" => {
                if let (Some(id), Some(href)) = (ev.attr("id"), ev.attr("href")) {
                    manifest.insert(
                        id.to_string(),
                        (
                            href.to_string(),
                            ev.attr("media-type").unwrap_or("").to_string(),
                        ),
                    );
                }
            }
            "itemref" => {
                if ev.attr("linear") != Some("no") {
                    if let Some(id) = ev.attr("idref") {
                        spine.push(id.to_string());
                    }
                }
            }
            "title" if title.is_empty() => in_title = true,
            _ => {}
        },
        Ev::Text(t) if in_title => title.push_str(&t),
        Ev::End { ref name } if name == "title" => in_title = false,
        _ => {}
    })
    .map_err(|e| crate::malformed("epub", e))?;
    let t = title.trim();
    if !t.is_empty() {
        doc.title = Some(t.to_string());
    }

    let mut chapter = 0u32;
    for idref in &spine {
        let Some((href, media)) = manifest.get(idref) else {
            doc.warn(format!("spine item {idref} is not in the manifest"));
            continue;
        };
        if !media.is_empty() && !media.contains("html") {
            debug!(href = %href, media = %media, "non-HTML spine item skipped");
            continue;
        }
        let path = resolve(&opf_dir, &percent_decode(href));
        let html = match zip.text(&path) {
            Ok(h) => h,
            Err(e) => {
                doc.warn(format!("chapter {href} skipped: {e}"));
                continue;
            }
        };
        chapter += 1;
        let blocks = html_to_blocks(&html);
        if blocks.is_empty() {
            debug!(chapter, href = %href, "chapter has no text");
            continue;
        }
        let heading = blocks
            .iter()
            .find(|b| b.heading.is_some())
            .map(|b| b.text.clone());
        let file = href.rsplit('/').next().unwrap_or(href).to_string();
        let text = blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        doc.segments.push(Segment::text(
            Role::Body,
            Locator {
                chapter: Some(chapter),
                section: Some(heading.unwrap_or(file)),
                ..Locator::default()
            },
            text,
        ));
    }
    info!(
        chapters = chapter,
        segments = doc.segments.len(),
        "epub read"
    );
    Ok(doc)
}
