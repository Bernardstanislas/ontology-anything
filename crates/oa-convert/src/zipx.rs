//! ZIP helpers shared by the OOXML, HWPX and EPUB readers.

use std::io::{Cursor, Read};
use zip::ZipArchive;

use crate::Format;

/// Entries larger than this are refused, so a zip bomb cannot exhaust memory.
pub(crate) const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

pub(crate) struct Archive<'a> {
    zip: ZipArchive<Cursor<&'a [u8]>>,
    format: &'static str,
}

impl<'a> Archive<'a> {
    pub(crate) fn open(data: &'a [u8], format: &'static str) -> crate::Result<Self> {
        let zip = ZipArchive::new(Cursor::new(data))
            .map_err(|e| crate::malformed(format, format!("not a ZIP archive: {e}")))?;
        Ok(Archive { zip, format })
    }

    pub(crate) fn names(&self) -> Vec<String> {
        self.zip
            .file_names()
            .filter_map(|n| n.ok())
            .map(|n| n.into_owned())
            .collect()
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        self.zip.index_for_name(name).is_some()
    }

    pub(crate) fn bytes(&mut self, name: &str) -> crate::Result<Vec<u8>> {
        let format = self.format;
        let mut f = self
            .zip
            .by_name(name)
            .map_err(|e| crate::malformed(format, format!("missing part {name}: {e}")))?;
        if f.size() > MAX_ENTRY_BYTES {
            return Err(crate::malformed(
                format,
                format!("part {name} is larger than {MAX_ENTRY_BYTES} bytes"),
            ));
        }
        let mut out = Vec::with_capacity(f.size() as usize);
        f.by_ref()
            .take(MAX_ENTRY_BYTES + 1)
            .read_to_end(&mut out)
            .map_err(|e| crate::malformed(format, format!("cannot read part {name}: {e}")))?;
        Ok(out)
    }

    pub(crate) fn text(&mut self, name: &str) -> crate::Result<String> {
        let b = self.bytes(name)?;
        Ok(match String::from_utf8(b) {
            Ok(s) => s.trim_start_matches('\u{feff}').to_string(),
            Err(e) => String::from_utf8_lossy(e.as_bytes()).into_owned(),
        })
    }
}

/// Tells OOXML (by `[Content_Types].xml` and the main part folder), EPUB and HWPX (by
/// their `mimetype` entry, or HWPX's `Contents/content.hpf`) apart. Any other ZIP is not a document.
pub(crate) fn sniff(data: &[u8]) -> Option<Format> {
    let mut zip = ZipArchive::new(Cursor::new(data)).ok()?;
    if let Ok(mut f) = zip.by_name("mimetype") {
        let mut s = String::new();
        if f.by_ref().take(64).read_to_string(&mut s).is_ok() {
            match s.trim() {
                "application/epub+zip" => return Some(Format::Epub),
                crate::hwp::HWPX_MIMETYPE => return Some(Format::Hwpx),
                crate::odt::ODT_MIMETYPE => return Some(Format::Odt),
                crate::odt::ODS_MIMETYPE => return Some(Format::Ods),
                crate::odt::ODP_MIMETYPE => return Some(Format::Odp),
                _ => {}
            }
        }
    }
    if zip.index_for_name("Contents/content.hpf").is_some()
        || zip.index_for_name("Contents/section0.xml").is_some()
    {
        return Some(Format::Hwpx);
    }
    zip.index_for_name("[Content_Types].xml")?;
    let mut ct = String::new();
    if let Ok(f) = zip.by_name("[Content_Types].xml") {
        let _ = f.take(1 << 20).read_to_string(&mut ct);
    }
    let has_prefix = |p: &str| {
        zip.file_names()
            .filter_map(|n| n.ok())
            .any(|n| n.starts_with(p))
    };
    if ct.contains("wordprocessingml.document.main") || has_prefix("word/") {
        Some(Format::Docx)
    } else if ct.contains("presentationml.presentation.main") || has_prefix("ppt/") {
        Some(Format::Pptx)
    } else if ct.contains("spreadsheetml.sheet.main") || has_prefix("xl/") {
        Some(Format::Xlsx)
    } else {
        None
    }
}

/// Resolves a relationship target against the folder of the part that owns it.
pub(crate) fn resolve(base_dir: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = base_dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// Reads a `.rels` part into `(Id, Target, Type)` triples.
pub(crate) fn rels(xml: &str) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    let _ = crate::xml::walk(xml, |ev| {
        if let crate::xml::Ev::Start { ref name, .. } = ev {
            if name == "Relationship" {
                if let (Some(id), Some(t)) = (ev.attr("Id"), ev.attr("Target")) {
                    out.push((
                        id.to_string(),
                        t.to_string(),
                        ev.attr("Type").unwrap_or("").to_string(),
                    ));
                }
            }
        }
    });
    out
}
