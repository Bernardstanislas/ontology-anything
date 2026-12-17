//! ZIP helpers shared by the OOXML, HWPX, EPUB and ODF readers. A ZIP whose central
//! directory is gone (the file was cut short) is read from its local file headers.

use std::io::{Cursor, Read};
use tracing::warn;
use zip::read::{read_zipfile_from_stream_with_options, ZipReadOptions};
use zip::ZipArchive;

use crate::damage::{complete_prefix, Damage, Records};
use crate::Format;

/// Entries larger than this are refused, so a zip bomb cannot exhaust memory.
pub(crate) const MAX_ENTRY_BYTES: u64 = 256 * 1024 * 1024;

/// The format label [`sniff`] opens a package with.
const SNIFF: &str = "zip";

/// Local file headers walked before giving up on a ZIP without a central directory.
const MAX_LOCAL_ENTRIES: usize = 100_000;

pub(crate) struct Archive<'a> {
    inner: Inner<'a>,
    format: &'static str,
}

enum Inner<'a> {
    Central(ZipArchive<Cursor<&'a [u8]>>),
    /// The central directory is gone (the file was cut short): entries found by walking
    /// their local headers from the start.
    Local {
        data: &'a [u8],
        entries: Vec<LocalEntry>,
        damage: Damage,
    },
}

impl<'a> Archive<'a> {
    pub(crate) fn open(data: &'a [u8], format: &'static str) -> crate::Result<Self> {
        let e = match ZipArchive::new(Cursor::new(data)) {
            Ok(zip) => {
                return Ok(Archive {
                    inner: Inner::Central(zip),
                    format,
                })
            }
            Err(e) => e,
        };
        let not_zip = || crate::malformed(format, format!("not a ZIP archive: {e}"));
        if !data.starts_with(b"PK\x03\x04") {
            return Err(not_zip());
        }
        let walked = walk_local(data, MAX_LOCAL_ENTRIES);
        let damage = walked.damage(data, &e, xml_part);
        if walked.entries.iter().all(|x| x.cut && !xml_part(&x.name)) {
            tracing::debug!(format, at = data.len(), error = %e, "zip without a central directory has no complete entry");
            return Err(crate::malformed(format, damage.nothing_left(format)));
        }
        // Sniffing opens the package too; the reader that keeps it logs the warning.
        if format == SNIFF {
            tracing::debug!(
                at = data.len(),
                recovered = damage.recovered,
                "zip sniffed from its local headers"
            );
        } else {
            warn!(
                format,
                at = data.len(),
                recovered = damage.recovered,
                partial = damage.partial.as_deref().unwrap_or(""),
                dropped = damage.dropped.join(", "),
                error = %e,
                "zip central directory unreadable; entries read from their local headers"
            );
        }
        Ok(Archive {
            inner: Inner::Local {
                data,
                entries: walked.entries,
                damage,
            },
            format,
        })
    }

    /// Set when the archive was read without its central directory (cut short).
    pub(crate) fn damage(&self) -> Option<Damage> {
        match &self.inner {
            Inner::Central(_) => None,
            Inner::Local { damage, .. } => Some(damage.clone()),
        }
    }

    pub(crate) fn names(&self) -> Vec<String> {
        match &self.inner {
            Inner::Central(zip) => zip
                .file_names()
                .filter_map(|n| n.ok())
                .map(|n| n.into_owned())
                .collect(),
            Inner::Local { entries, .. } => entries
                .iter()
                .filter(|e| !e.cut || xml_part(&e.name))
                .map(|e| e.name.clone())
                .collect(),
        }
    }

    pub(crate) fn has(&self, name: &str) -> bool {
        match &self.inner {
            Inner::Central(zip) => zip.index_for_name(name).is_some(),
            Inner::Local { entries, .. } => entries
                .iter()
                .any(|e| e.name == name && (!e.cut || xml_part(name))),
        }
    }

    pub(crate) fn bytes(&mut self, name: &str) -> crate::Result<Vec<u8>> {
        let format = self.format;
        let zip = match &mut self.inner {
            Inner::Central(zip) => zip,
            Inner::Local { data, entries, .. } => {
                let e = entries
                    .iter()
                    .find(|e| e.name == name)
                    .ok_or_else(|| crate::malformed(format, format!("missing part {name}")))?;
                if e.cut && !xml_part(name) {
                    return Err(crate::malformed(
                        format,
                        format!("part {name} is cut short"),
                    ));
                }
                let (out, whole) = read_local(data, e, MAX_ENTRY_BYTES).map_err(|why| {
                    crate::malformed(format, format!("cannot read part {name}: {why}"))
                })?;
                if whole {
                    return Ok(out);
                }
                // An XML part cut short: its complete elements, closed again.
                let kept = complete_prefix(&out, Records::Xml).into_owned();
                if kept.is_empty() {
                    return Err(crate::malformed(
                        format,
                        format!("part {name} is cut short before its first complete element"),
                    ));
                }
                return Ok(kept);
            }
        };
        let mut f = zip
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

    /// The first `limit` bytes of a part, as text (for sniffing).
    fn head(&mut self, name: &str, limit: usize) -> Option<String> {
        let b = match &mut self.inner {
            Inner::Central(zip) => {
                let f = zip.by_name(name).ok()?;
                let mut b = Vec::new();
                f.take(limit as u64).read_to_end(&mut b).ok()?;
                b
            }
            Inner::Local { .. } => {
                let mut b = self.bytes(name).ok()?;
                b.truncate(limit);
                b
            }
        };
        String::from_utf8(b).ok()
    }
}

/// Parts of a document package that are XML, so a part cut short still gives its
/// complete elements.
fn xml_part(name: &str) -> bool {
    let n = name.to_ascii_lowercase();
    [
        ".xml", ".rels", ".xhtml", ".html", ".htm", ".opf", ".hpf", ".ncx",
    ]
    .iter()
    .any(|e| n.ends_with(e))
}

/// One entry found by walking local file headers.
#[derive(Debug, Clone)]
pub(crate) struct LocalEntry {
    pub(crate) name: String,
    /// Offset of the local header.
    start: usize,
    data_start: usize,
    /// Compressed bytes the entry takes (as declared, or found from its data descriptor).
    pub(crate) packed: u64,
    /// Declared uncompressed size (0 when unknown).
    pub(crate) size: u64,
    /// The entry's data runs past the end of the input.
    pub(crate) cut: bool,
    pub(crate) encrypted: bool,
    /// (crc, uncompressed size) from a data descriptor that follows the data.
    descriptor: Option<(u32, u64)>,
}

/// What walking the local headers found.
pub(crate) struct Walked {
    pub(crate) entries: Vec<LocalEntry>,
    /// The name (when readable) of an entry whose header itself is cut.
    pub(crate) cut_header: Option<String>,
    /// More entries than the walk was allowed to look at.
    pub(crate) over_limit: bool,
}

impl Walked {
    /// The damage note: entries read whole, the one cut short (when `partial_ok` says it
    /// can still be read up to its cut), the ones lost.
    pub(crate) fn damage(
        &self,
        data: &[u8],
        err: &zip::result::ZipError,
        partial_ok: impl Fn(&str) -> bool,
    ) -> Damage {
        let msg = err.to_string();
        let state = if msg.contains("EOCD") || msg.contains("end of central directory") {
            "missing"
        } else {
            "unreadable"
        };
        let mut d = Damage::new("zip central directory", state, data.len() as u64);
        for e in &self.entries {
            if !e.cut {
                d.recovered += 1;
            } else if partial_ok(&e.name) && (e.data_start as u64) < data.len() as u64 {
                d.partial = Some(e.name.clone());
            } else {
                d.dropped.push(e.name.clone());
            }
        }
        if let Some(n) = &self.cut_header {
            d.dropped.push(if n.is_empty() {
                "an entry whose header is cut".to_string()
            } else {
                n.clone()
            });
        }
        d
    }
}

fn u16_at(d: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([d[i], d[i + 1]])
}

fn u32_at(d: &[u8], i: usize) -> u32 {
    u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]])
}

fn u64_at(d: &[u8], i: usize) -> u64 {
    u64::from_le_bytes(d[i..i + 8].try_into().unwrap_or([0; 8]))
}

/// Walks the local file headers (`PK\x03\x04`) of a ZIP from its first byte, the way a
/// reader recovers an archive whose central directory is lost. Stops at the first entry
/// the input ends inside, at anything that is not a local header, or after `max` entries.
pub(crate) fn walk_local(data: &[u8], max: usize) -> Walked {
    let mut out = Walked {
        entries: Vec::new(),
        cut_header: None,
        over_limit: false,
    };
    let n = data.len();
    let mut pos = 0usize;
    while pos + 4 <= n && &data[pos..pos + 4] == b"PK\x03\x04" {
        if out.entries.len() >= max {
            out.over_limit = true;
            break;
        }
        if pos + 30 > n {
            out.cut_header = Some(String::new());
            break;
        }
        let flags = u16_at(data, pos + 6);
        let mut packed = u32_at(data, pos + 18) as u64;
        let mut size = u32_at(data, pos + 22) as u64;
        let name_len = u16_at(data, pos + 26) as usize;
        let extra_len = u16_at(data, pos + 28) as usize;
        let name_end = pos + 30 + name_len;
        let data_start = name_end + extra_len;
        if data_start > n {
            out.cut_header = Some(if name_end <= n {
                String::from_utf8_lossy(&data[pos + 30..name_end]).into_owned()
            } else {
                String::new()
            });
            break;
        }
        let name = String::from_utf8_lossy(&data[pos + 30..name_end]).into_owned();
        // ZIP64 sizes live in extra field 0x0001.
        if packed == 0xFFFF_FFFF || size == 0xFFFF_FFFF {
            let mut x = name_end;
            while x + 4 <= data_start {
                let id = u16_at(data, x);
                let len = u16_at(data, x + 2) as usize;
                let body = x + 4;
                if id == 0x0001 && body + len <= data_start {
                    let mut f = body;
                    if size == 0xFFFF_FFFF && f + 8 <= body + len {
                        size = u64_at(data, f);
                        f += 8;
                    }
                    if packed == 0xFFFF_FFFF && f + 8 <= body + len {
                        packed = u64_at(data, f);
                    }
                    break;
                }
                x = body + len;
            }
        }
        let streamed = flags & 0x0008 != 0;
        let mut descriptor = None;
        let mut desc_len = 0usize;
        let avail = (n - data_start) as u64;
        let cut = if streamed {
            match find_descriptor(data, data_start) {
                Some((crc, csize, usize_, len)) => {
                    packed = csize;
                    size = usize_;
                    descriptor = Some((crc, usize_));
                    desc_len = len;
                    false
                }
                None => {
                    packed = avail;
                    size = 0;
                    true
                }
            }
        } else {
            packed > avail
        };
        out.entries.push(LocalEntry {
            name,
            start: pos,
            data_start,
            packed,
            size,
            cut,
            encrypted: flags & 0x0001 != 0,
            descriptor,
        });
        if cut {
            break;
        }
        pos = data_start
            .saturating_add(packed as usize)
            .saturating_add(desc_len);
    }
    out
}

/// The data descriptor after a streamed entry's data starting at `from`: `(crc,
/// compressed size, uncompressed size, descriptor length)`, found where its compressed
/// size matches the distance walked.
fn find_descriptor(data: &[u8], from: usize) -> Option<(u32, u64, u64, usize)> {
    let n = data.len();
    let mut p = from;
    while p + 4 <= n {
        if data[p] == b'P' && data[p + 1] == b'K' {
            let sig = &data[p..p + 4];
            let dist = (p - from) as u64;
            if sig == b"PK\x07\x08" {
                if p + 16 <= n && u32_at(data, p + 8) as u64 == dist {
                    return Some((u32_at(data, p + 4), dist, u32_at(data, p + 12) as u64, 16));
                }
                if p + 24 <= n && u64_at(data, p + 8) == dist {
                    return Some((u32_at(data, p + 4), dist, u64_at(data, p + 16), 24));
                }
            } else if (sig == b"PK\x03\x04" || sig == b"PK\x01\x02") && p >= from + 12 {
                // A descriptor without its signature, right before the next header.
                let q = p - 12;
                if u32_at(data, q + 4) as u64 == (q - from) as u64 {
                    return Some((
                        u32_at(data, q),
                        (q - from) as u64,
                        u32_at(data, q + 8) as u64,
                        12,
                    ));
                }
            }
        }
        p += 1;
    }
    None
}

/// Decompresses one walked entry, never past `cap` bytes. `(bytes, whole)`: an entry the
/// input ends inside gives what decompresses before the cut, with `whole` false; a
/// complete entry that fails its checksum is an error.
pub(crate) fn read_local(data: &[u8], e: &LocalEntry, cap: u64) -> Result<(Vec<u8>, bool), String> {
    if e.encrypted {
        return Err("encrypted".to_string());
    }
    let avail = data.len().saturating_sub(e.data_start) as u64;
    let mut opts = ZipReadOptions::new().override_compressed_size(e.packed.min(avail));
    if let Some((crc, size)) = e.descriptor {
        opts = opts.override_crc(crc).override_uncompressed_size(size);
    }
    if e.cut {
        opts = opts.ignore_crc32(true);
    }
    let mut cur = Cursor::new(&data[e.start..]);
    let mut f = match read_zipfile_from_stream_with_options(&mut cur, opts) {
        Ok(Some(f)) => f,
        Ok(None) => return Err("not a local file header".to_string()),
        Err(err) => return Err(err.to_string()),
    };
    let mut buf = Vec::with_capacity(e.size.min(cap).min(64 << 20) as usize);
    let res = f.by_ref().take(cap + 1).read_to_end(&mut buf);
    if buf.len() as u64 > cap {
        return Err(format!("larger than {cap} bytes"));
    }
    match res {
        Ok(_) => Ok((buf, !e.cut)),
        Err(_) if e.cut => Ok((buf, false)),
        Err(err) => Err(err.to_string()),
    }
}

/// Tells OOXML (by `[Content_Types].xml` and the main part folder), EPUB and HWPX (by
/// their `mimetype` entry, or HWPX's `Contents/content.hpf`) apart. Any other ZIP is not a
/// document. A ZIP cut short is told apart by the entries before the cut.
pub(crate) fn sniff(data: &[u8]) -> Option<Format> {
    let mut zip = Archive::open(data, SNIFF).ok()?;
    if zip.has("mimetype") {
        if let Some(s) = zip.head("mimetype", 64) {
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
    if zip.has("Contents/content.hpf") || zip.has("Contents/section0.xml") {
        return Some(Format::Hwpx);
    }
    if !zip.has("[Content_Types].xml") {
        return None;
    }
    let ct = zip.head("[Content_Types].xml", 1 << 20).unwrap_or_default();
    let names = zip.names();
    let has_prefix = |p: &str| names.iter().any(|n| n.starts_with(p));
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::{unpack, Budget, ZipLimits};
    use std::io::Write;

    fn csv(tag: &str, rows: usize) -> String {
        let mut s = String::from("id,name,city\n");
        for i in 0..rows {
            s.push_str(&format!("{tag}{i},Person {tag} {i},City {}\n", i % 17));
        }
        s
    }

    fn files() -> Vec<(String, String)> {
        ["a", "b", "c"]
            .iter()
            .map(|t| (format!("{t}.csv"), csv(t, 300)))
            .collect()
    }

    fn seekable_zip(files: &[(String, String)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new(Cursor::new(Vec::new()));
        for (n, body) in files {
            w.start_file(n.as_str(), zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn streamed_zip(files: &[(String, String)]) -> Vec<u8> {
        let mut w = zip::ZipWriter::new_stream(Vec::new());
        for (n, body) in files {
            w.start_file(n.as_str(), zip::write::SimpleFileOptions::default())
                .unwrap();
            w.write_all(body.as_bytes()).unwrap();
        }
        w.finish().unwrap().into_inner()
    }

    fn offset_of(data: &[u8], name: &str) -> usize {
        let pat = [b"PK\x03\x04".as_slice()].concat();
        data.windows(4)
            .enumerate()
            .filter(|(_, w)| *w == pat.as_slice())
            .map(|(i, _)| i)
            .find(|&i| data[i + 30..].starts_with(name.as_bytes()))
            .unwrap()
    }

    #[test]
    fn a_zip_without_its_central_directory_is_read_from_local_headers() {
        let f = files();
        for (label, z) in [
            ("seekable", seekable_zip(&f)),
            ("streamed", streamed_zip(&f)),
        ] {
            // Cut in the middle of c.csv's data: a and b are whole, c keeps whole lines.
            let cut = offset_of(&z, "c.csv") + 30 + 5 + 800;
            let data = &z[..cut];
            assert!(ZipArchive::new(Cursor::new(data)).is_err());
            let limits = ZipLimits::default();
            let u = unpack(data, &limits, &mut Budget::new(&limits)).unwrap();
            let names: Vec<&str> = u.entries.iter().map(|e| e.path.as_str()).collect();
            assert_eq!(names, ["a.csv", "b.csv", "c.csv"], "{label}");
            assert_eq!(u.entries[0].data, f[0].1.as_bytes(), "{label}");
            assert_eq!(u.entries[1].data, f[1].1.as_bytes(), "{label}");
            let c = &u.entries[2].data;
            assert!(!c.is_empty() && c.ends_with(b"\n"), "{label}");
            assert!(
                f[2].1.as_bytes().starts_with(c),
                "{label}: only original bytes"
            );
            assert!(c.len() < f[2].1.len(), "{label}");
            let d = u.damage.expect("damage noted");
            assert_eq!(d.cause(), "zip central directory missing", "{label}");
            assert_eq!(d.recovered, 2, "{label}");
            assert_eq!(d.partial.as_deref(), Some("c.csv"), "{label}");
            assert_eq!(d.at, cut as u64);
        }
    }

    #[test]
    fn the_last_30_bytes_cut_keeps_every_entry_whole() {
        let f = files();
        let z = seekable_zip(&f);
        let data = &z[..z.len() - 30];
        let limits = ZipLimits::default();
        let u = unpack(data, &limits, &mut Budget::new(&limits)).unwrap();
        assert_eq!(u.entries.len(), 3);
        for (e, (_, body)) in u.entries.iter().zip(&f) {
            assert_eq!(e.data, body.as_bytes());
        }
        let d = u.damage.unwrap();
        assert_eq!((d.recovered, d.partial.as_deref()), (3, None));
    }

    #[test]
    fn limits_hold_on_the_recovery_path() {
        let f = files();
        let z = seekable_zip(&f);
        let data = &z[..z.len() - 30];
        let few = ZipLimits {
            max_entries: 2,
            ..ZipLimits::default()
        };
        assert!(unpack(data, &few, &mut Budget::new(&few)).is_err());
        let small = ZipLimits {
            max_entry_bytes: 100,
            ..ZipLimits::default()
        };
        let u = unpack(data, &small, &mut Budget::new(&small));
        assert!(u.is_err(), "every entry is over the entry limit");
        // A bomb: 4 MiB of zeros squeezed small.
        let bomb = seekable_zip(&[("z.csv".to_string(), "0".repeat(4 << 20))]);
        let cut = &bomb[..bomb.len() - 30];
        let l = ZipLimits::default();
        assert!(unpack(cut, &l, &mut Budget::new(&l)).is_err());
    }

    #[test]
    fn a_complete_entry_with_a_bad_checksum_is_skipped_not_read() {
        let f = files();
        let mut z = seekable_zip(&f);
        // Flip a byte inside b.csv's stored CRC in its local header.
        let b = offset_of(&z, "b.csv");
        z[b + 14] ^= 0xFF;
        let data = &z[..z.len() - 30];
        let limits = ZipLimits::default();
        let u = unpack(data, &limits, &mut Budget::new(&limits)).unwrap();
        let names: Vec<&str> = u.entries.iter().map(|e| e.path.as_str()).collect();
        assert_eq!(names, ["a.csv", "c.csv"]);
        assert!(u.skipped.iter().any(|s| s.contains("b.csv")));
    }

    #[test]
    fn nothing_before_the_cut_is_an_error_naming_the_cause() {
        let z = seekable_zip(&files());
        let e = unpack(
            &z[..40],
            &ZipLimits::default(),
            &mut Budget::new(&ZipLimits::default()),
        )
        .unwrap_err()
        .to_string();
        assert!(
            e.contains("central directory missing") || e.contains("central directory is missing"),
            "{e}"
        );
        assert!(e.contains("nothing complete to read"), "{e}");
    }

    #[test]
    fn every_cut_point_reads_or_fails_cleanly() {
        let z = seekable_zip(&files());
        for cut in (0..z.len()).step_by(7) {
            let l = ZipLimits::default();
            let _ = unpack(&z[..cut], &l, &mut Budget::new(&l));
            let _ = sniff(&z[..cut]);
        }
    }
}
