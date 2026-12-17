//! Plain ZIP, TAR and TAR.GZ archives: their files are read into memory (never written to
//! disk) under limits on entry count, total and per-entry size, compression ratio and
//! nesting depth, so a zip/gzip bomb or a `../` path cannot do harm. The engine then
//! reads each file as if it had been uploaded alone.

use std::io::{Cursor, Read};

use flate2::read::GzDecoder;
use tracing::{debug, info, warn};
use zip::ZipArchive;

/// Limits for reading an archive (and the archives nested in it).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ZipLimits {
    /// An archive with more entries than this is refused.
    pub max_entries: usize,
    /// Uncompressed bytes read across the archive and everything nested in it.
    pub max_total_bytes: u64,
    /// Uncompressed bytes of one entry.
    pub max_entry_bytes: u64,
    /// Uncompressed ÷ compressed size above this (for entries over
    /// [`RATIO_MIN_BYTES`]) marks a zip bomb; the entry is skipped.
    pub max_ratio: u64,
    /// Archives inside archives are opened this many levels deep.
    pub max_depth: usize,
}

/// Entries smaller than this are never treated as bombs, whatever their ratio.
pub const RATIO_MIN_BYTES: u64 = 1 << 20;

impl Default for ZipLimits {
    fn default() -> Self {
        ZipLimits {
            max_entries: 10_000,
            max_total_bytes: 512 << 20,
            max_entry_bytes: 256 << 20,
            max_ratio: 250,
            max_depth: 3,
        }
    }
}

/// What is left of the limits while an archive tree is read.
#[derive(Debug, Clone, Copy)]
pub struct Budget {
    pub bytes_left: u64,
    pub entries_left: usize,
}

impl Budget {
    pub fn new(l: &ZipLimits) -> Self {
        Budget {
            bytes_left: l.max_total_bytes,
            entries_left: l.max_entries,
        }
    }
}

#[derive(Debug, Clone)]
pub struct Entry {
    /// Normalized path inside the archive (`docs/a.txt`), never absolute or with `..`.
    pub path: String,
    pub data: Vec<u8>,
}

#[derive(Debug, Clone, Default)]
pub struct Unpacked {
    pub entries: Vec<Entry>,
    /// Plain-English notes on entries that were not read, for the result's warnings.
    pub skipped: Vec<String>,
    /// Set when the archive was cut short and read from its local file headers: what
    /// was lost. The entry the cut runs through keeps its complete records only.
    pub damage: Option<crate::damage::Damage>,
}

/// True for a ZIP local file header.
pub fn is_zip(data: &[u8]) -> bool {
    data.starts_with(b"PK\x03\x04")
}

/// The damage of a ZIP cut short (it opens with a local header but has no readable
/// central directory), or `None` for a whole ZIP and for anything else.
pub fn cut_short(data: &[u8]) -> Option<crate::damage::Damage> {
    if !is_zip(data) {
        return None;
    }
    let err = ZipArchive::new(Cursor::new(data)).err()?;
    Some(crate::zipx::walk_local(data, 100_000).damage(data, &err, |_| true))
}

/// True for a gzip stream (`1F 8B 08`).
pub fn is_gzip(data: &[u8]) -> bool {
    data.len() >= 10 && data[0] == 0x1F && data[1] == 0x8B && data[2] == 0x08
}

/// Verifies a 512-byte TAR header checksum (unsigned or signed byte sum).
fn tar_checksum_ok(hdr: &[u8]) -> bool {
    if hdr.len() < 512 || hdr.iter().all(|&b| b == 0) {
        return false;
    }
    let Some(expected) = parse_tar_octal(&hdr[148..156]) else {
        return false;
    };
    let mut unsigned_sum: u64 = 0;
    let mut signed_sum: i64 = 0;
    for (i, &b) in hdr[..512].iter().enumerate() {
        let v = if (148..156).contains(&i) { b' ' } else { b };
        unsigned_sum += v as u64;
        signed_sum += (v as i8) as i64;
    }
    expected == unsigned_sum || (signed_sum >= 0 && expected == signed_sum as u64)
}

/// True for a POSIX ustar, GNU tar, or valid v7 tar archive.
pub fn is_tar(data: &[u8]) -> bool {
    if data.len() < 512 {
        return false;
    }
    let magic = &data[257..263];
    if magic == b"ustar\0" || magic == b"ustar " {
        return tar_checksum_ok(data);
    }
    // Reject plain text files that might coincidentally have valid octal bytes; require
    // NUL padding in the name field and valid checksum + typeflag.
    let has_nul_name = data[..100].contains(&0) && data[0] != 0;
    let tf = data[156];
    let valid_tf = matches!(tf, 0 | b'0'..=b'7' | b'x' | b'g' | b'L' | b'K');
    has_nul_name && valid_tf && tar_checksum_ok(data)
}

/// True when `data` is a gzip-compressed TAR archive (`.tar.gz` / `.tgz`).
pub fn is_tar_gz(data: &[u8]) -> bool {
    if !is_gzip(data) {
        return false;
    }
    let mut dec = GzDecoder::new(Cursor::new(data));
    let mut head = [0u8; 512];
    let mut n = 0;
    while n < 512 {
        match dec.read(&mut head[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(_) => return false,
        }
    }
    n == 512 && is_tar(&head)
}

fn parse_tar_octal(field: &[u8]) -> Option<u64> {
    // GNU base-256 encoding when the high bit of the first byte is set.
    if let Some(&first) = field.first() {
        if first & 0x80 != 0 {
            if first & 0x40 != 0 {
                return None; // negative
            }
            let mut val = (first & 0x7F) as u64;
            for &b in &field[1..] {
                val = val.checked_shl(8)?.checked_add(b as u64)?;
            }
            return Some(val);
        }
    }
    let s = std::str::from_utf8(field).ok()?;
    let trimmed = s.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if trimmed.is_empty() {
        return Some(0);
    }
    u64::from_str_radix(trimmed, 8).ok()
}

fn cstr(field: &[u8]) -> String {
    let end = field.iter().position(|&b| b == 0).unwrap_or(field.len());
    String::from_utf8_lossy(&field[..end]).into_owned()
}

fn parse_pax(data: &[u8]) -> (Option<String>, Option<u64>) {
    let mut path = None;
    let mut size = None;
    let mut rest = data;
    while !rest.is_empty() {
        let Some(sp) = rest.iter().position(|&b| b == b' ') else {
            break;
        };
        let Ok(len_str) = std::str::from_utf8(&rest[..sp]) else {
            break;
        };
        let Ok(rec_len) = len_str.parse::<usize>() else {
            break;
        };
        if rec_len == 0 || rec_len > rest.len() || sp + 1 >= rec_len {
            break;
        }
        let body = &rest[sp + 1..rec_len];
        let body = body.strip_suffix(b"\n").unwrap_or(body);
        if let Some(eq) = body.iter().position(|&b| b == b'=') {
            let k = &body[..eq];
            let v = &body[eq + 1..];
            if k == b"path" {
                path = Some(String::from_utf8_lossy(v).into_owned());
            } else if k == b"size" {
                size = std::str::from_utf8(v).ok().and_then(|s| s.parse().ok());
            }
        }
        rest = &rest[rec_len..];
    }
    (path, size)
}

fn skip_archive(kind: &str, out: &mut Unpacked, path: &str, why: String) {
    warn!(archive = kind, entry = path, reason = %why, "archive entry skipped");
    out.skipped
        .push(format!("{kind} entry {path} skipped: {why}"));
}

/// Reads every regular file of a TAR archive within `budget` and `limits`.
pub fn unpack_tar(data: &[u8], limits: &ZipLimits, budget: &mut Budget) -> crate::Result<Unpacked> {
    let started = std::time::Instant::now();
    if !is_tar(data) {
        return Err(crate::malformed("tar", "not a TAR archive"));
    }
    let mut out = Unpacked::default();
    let mut pos = 0usize;
    let mut count = 0usize;
    let mut pax_path: Option<String> = None;
    let mut pax_size: Option<u64> = None;
    let mut gnu_long_name: Option<String> = None;

    while pos + 512 <= data.len() {
        let hdr = &data[pos..pos + 512];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        if !tar_checksum_ok(hdr) {
            return Err(crate::malformed(
                "tar",
                format!("corrupt header checksum at offset {pos}"),
            ));
        }
        pos += 512;
        let tf = hdr[156];
        let raw_size = parse_tar_octal(&hdr[124..136])
            .ok_or_else(|| crate::malformed("tar", "invalid entry size"))?;
        let size = pax_size.take().unwrap_or(raw_size);
        let padded = (size as usize).saturating_add(511) & !511;
        let payload_end = pos.saturating_add(size as usize);
        if payload_end > data.len() {
            return Err(crate::malformed("tar", "truncated archive entry"));
        }
        let payload = &data[pos..payload_end];
        pos = pos.saturating_add(padded).min(data.len());

        // PAX extended header (`x`) or global PAX (`g`) or GNU LongLink (`L`).
        if tf == b'x' {
            let (p, s) = parse_pax(payload);
            if p.is_some() {
                pax_path = p;
            }
            if s.is_some() {
                pax_size = s;
            }
            continue;
        }
        if tf == b'g' || tf == b'K' {
            continue;
        }
        if tf == b'L' {
            gnu_long_name = Some(cstr(payload));
            continue;
        }

        count += 1;
        if budget.entries_left == 0 {
            warn!(entries = count, "tar refused: too many entries");
            return Err(crate::malformed(
                "tar",
                format!("archive exceeds the {}-entry limit", limits.max_entries),
            ));
        }
        budget.entries_left -= 1;

        let raw_name = gnu_long_name
            .take()
            .or_else(|| pax_path.take())
            .unwrap_or_else(|| {
                let name = cstr(&hdr[..100]);
                let prefix = cstr(&hdr[345..500]);
                if prefix.is_empty() {
                    name
                } else {
                    format!("{prefix}/{name}")
                }
            });

        // Directories.
        if tf == b'5' || raw_name.ends_with('/') {
            continue;
        }
        let Some(path) = safe_path(&raw_name) else {
            skip_archive(
                "tar",
                &mut out,
                &raw_name,
                "unsafe path (absolute or `..`)".to_string(),
            );
            continue;
        };
        if is_junk(&path) {
            debug!(entry = %path, "tar metadata entry ignored");
            continue;
        }
        // Symlinks and hardlinks.
        if tf == b'1' || tf == b'2' {
            skip_archive("tar", &mut out, &path, "symbolic link".to_string());
            continue;
        }
        // Only regular files (`0`, `\0`, `7`).
        if !matches!(tf, 0 | b'0' | b'7') {
            skip_archive("tar", &mut out, &path, "non-regular entry".to_string());
            continue;
        }
        if size > limits.max_entry_bytes {
            skip_archive(
                "tar",
                &mut out,
                &path,
                format!(
                    "{size} bytes is over the {}-byte entry limit",
                    limits.max_entry_bytes
                ),
            );
            continue;
        }
        if size > budget.bytes_left {
            skip_archive(
                "tar",
                &mut out,
                &path,
                format!(
                    "the archive's {}-byte total size limit is reached",
                    limits.max_total_bytes
                ),
            );
            budget.bytes_left = 0;
            continue;
        }
        budget.bytes_left -= size;
        out.entries.push(Entry {
            path,
            data: payload.to_vec(),
        });
    }
    info!(
        entries = count,
        read = out.entries.len(),
        skipped = out.skipped.len(),
        bytes = out.entries.iter().map(|e| e.data.len()).sum::<usize>(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "tar unpacked"
    );
    Ok(out)
}

/// Decompresses a `.tar.gz` / `.tgz` archive under bomb & total-size limits and unpacks it.
pub fn unpack_tar_gz(
    data: &[u8],
    limits: &ZipLimits,
    budget: &mut Budget,
) -> crate::Result<Unpacked> {
    if !is_gzip(data) {
        return Err(crate::malformed("tar.gz", "not a gzip stream"));
    }
    let packed = (data.len() as u64).max(1);
    // Allow tar header framing overhead beyond remaining file budget, capped strictly.
    let tar_cap = budget
        .bytes_left
        .saturating_add(16 << 20)
        .min(limits.max_total_bytes.saturating_add(16 << 20));
    let mut dec = GzDecoder::new(Cursor::new(data));
    let mut tar_bytes = Vec::new();
    let mut chunk = [0u8; 32 * 1024];
    loop {
        let n = dec
            .read(&mut chunk)
            .map_err(|e| crate::malformed("tar.gz", format!("cannot decompress gzip: {e}")))?;
        if n == 0 {
            break;
        }
        tar_bytes.extend_from_slice(&chunk[..n]);
        let real = tar_bytes.len() as u64;
        if real > tar_cap {
            return Err(crate::malformed(
                "tar.gz",
                format!(
                    "decompressed archive exceeds the {}-byte total size limit",
                    limits.max_total_bytes
                ),
            ));
        }
        if real > RATIO_MIN_BYTES && real / packed > limits.max_ratio {
            return Err(crate::malformed(
                "tar.gz",
                format!(
                    "compression ratio {}:1 is over {}:1 (gzip bomb)",
                    real / packed,
                    limits.max_ratio
                ),
            ));
        }
    }
    unpack_tar(&tar_bytes, limits, budget)
}

/// A safe relative path, or `None` for absolute paths, drive letters and `..`.
pub fn safe_path(name: &str) -> Option<String> {
    let n = name.replace('\\', "/");
    if n.starts_with('/') || n.contains('\0') {
        return None;
    }
    let mut parts = Vec::new();
    for (i, seg) in n.split('/').enumerate() {
        match seg {
            "" | "." => {}
            ".." => return None,
            s if i == 0 && s.len() >= 2 && s.as_bytes()[1] == b':' => return None,
            s => parts.push(s),
        }
    }
    (!parts.is_empty()).then(|| parts.join("/"))
}

/// OS metadata that is never content: `__MACOSX/`, `.DS_Store`, hidden files.
fn is_junk(path: &str) -> bool {
    path.split('/')
        .any(|s| s == "__MACOSX" || s.starts_with('.') || s == "Thumbs.db" || s == "desktop.ini")
}

fn skip(out: &mut Unpacked, path: &str, why: String) {
    warn!(entry = path, reason = %why, "zip entry skipped");
    out.skipped.push(format!("zip entry {path} skipped: {why}"));
}

/// Reads every file of a ZIP archive within `budget`. Fails only when the archive cannot
/// be opened or has more entries than allowed; other problems skip the entry and are
/// listed in [`Unpacked::skipped`].
pub fn unpack(data: &[u8], limits: &ZipLimits, budget: &mut Budget) -> crate::Result<Unpacked> {
    let started = std::time::Instant::now();
    let mut zip = match ZipArchive::new(Cursor::new(data)) {
        Ok(z) => z,
        Err(e) if is_zip(data) => return unpack_local(data, limits, budget, &e, started),
        Err(e) => return Err(crate::malformed("zip", format!("not a ZIP archive: {e}"))),
    };
    let count = zip.len();
    if count > budget.entries_left {
        warn!(
            entries = count,
            limit = budget.entries_left,
            "zip refused: too many entries"
        );
        return Err(crate::malformed(
            "zip",
            format!(
                "archive has {count} entries; the limit is {}",
                budget.entries_left
            ),
        ));
    }
    budget.entries_left -= count;
    let mut out = Unpacked::default();
    for i in 0..count {
        let mut f = match zip.by_index(i) {
            Ok(f) => f,
            Err(e) => {
                skip(&mut out, &format!("#{i}"), format!("unreadable ({e})"));
                continue;
            }
        };
        let raw = f
            .name()
            .map(|n| n.into_owned())
            .unwrap_or_else(|_| format!("#{i}"));
        if f.is_dir() {
            continue;
        }
        let Some(path) = safe_path(&raw) else {
            skip(&mut out, &raw, "unsafe path (absolute or `..`)".to_string());
            continue;
        };
        if is_junk(&path) {
            debug!(entry = %path, "zip metadata entry ignored");
            continue;
        }
        if f.is_symlink() {
            skip(&mut out, &path, "symbolic link".to_string());
            continue;
        }
        if f.encrypted() {
            skip(&mut out, &path, "encrypted".to_string());
            continue;
        }
        let size = f.size();
        let packed = f.compressed_size().max(1);
        if size > limits.max_entry_bytes {
            skip(
                &mut out,
                &path,
                format!(
                    "{size} bytes is over the {}-byte entry limit",
                    limits.max_entry_bytes
                ),
            );
            continue;
        }
        if size > RATIO_MIN_BYTES && size / packed > limits.max_ratio {
            skip(
                &mut out,
                &path,
                format!(
                    "compression ratio {}:1 is over {}:1 (zip bomb)",
                    size / packed,
                    limits.max_ratio
                ),
            );
            continue;
        }
        if size > budget.bytes_left {
            skip(
                &mut out,
                &path,
                format!(
                    "the archive's {}-byte total size limit is reached",
                    limits.max_total_bytes
                ),
            );
            budget.bytes_left = 0;
            continue;
        }
        // The declared size can lie: never read more than the budget allows.
        let cap = budget.bytes_left.min(limits.max_entry_bytes);
        let mut buf = Vec::with_capacity(size.min(cap) as usize);
        if let Err(e) = f.by_ref().take(cap + 1).read_to_end(&mut buf) {
            skip(&mut out, &path, format!("cannot decompress ({e})"));
            continue;
        }
        let real = buf.len() as u64;
        if real > cap || (real > size.max(RATIO_MIN_BYTES) && real / packed > limits.max_ratio) {
            skip(
                &mut out,
                &path,
                "inflates past its declared size (zip bomb)".to_string(),
            );
            budget.bytes_left = budget.bytes_left.saturating_sub(real.min(cap));
            continue;
        }
        budget.bytes_left -= real;
        out.entries.push(Entry { path, data: buf });
    }
    info!(
        entries = count,
        read = out.entries.len(),
        skipped = out.skipped.len(),
        bytes = out.entries.iter().map(|e| e.data.len()).sum::<usize>(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "zip unpacked"
    );
    Ok(out)
}

/// [`unpack`] for a ZIP whose central directory cannot be read (the file was cut short):
/// entries are walked from their local headers under the same limits. Entries before
/// the cut are read whole; the one the cut runs through keeps its complete records
/// (lines, rows, elements) and the half record is dropped.
fn unpack_local(
    data: &[u8],
    limits: &ZipLimits,
    budget: &mut Budget,
    err: &zip::result::ZipError,
    started: std::time::Instant,
) -> crate::Result<Unpacked> {
    use crate::damage::{complete_prefix, Records};
    let walked = crate::zipx::walk_local(data, budget.entries_left);
    let mut damage = walked.damage(data, err, |_| true);
    if walked.over_limit {
        warn!(limit = budget.entries_left, "zip refused: too many entries");
        return Err(crate::malformed(
            "zip",
            format!("archive has more than {} entries", budget.entries_left),
        ));
    }
    budget.entries_left -= walked.entries.len();
    let mut out = Unpacked::default();
    for e in &walked.entries {
        let raw = e.name.clone();
        if raw.ends_with('/') {
            continue;
        }
        let Some(path) = safe_path(&raw) else {
            skip(&mut out, &raw, "unsafe path (absolute or `..`)".to_string());
            continue;
        };
        if is_junk(&path) {
            debug!(entry = %path, "zip metadata entry ignored");
            continue;
        }
        if e.encrypted {
            skip(&mut out, &path, "encrypted".to_string());
            continue;
        }
        let size = e.size;
        let packed = e.packed.max(1);
        if size > limits.max_entry_bytes {
            skip(
                &mut out,
                &path,
                format!(
                    "{size} bytes is over the {}-byte entry limit",
                    limits.max_entry_bytes
                ),
            );
            continue;
        }
        if size > RATIO_MIN_BYTES && size / packed > limits.max_ratio {
            skip(
                &mut out,
                &path,
                format!(
                    "compression ratio {}:1 is over {}:1 (zip bomb)",
                    size / packed,
                    limits.max_ratio
                ),
            );
            continue;
        }
        if size > budget.bytes_left {
            skip(
                &mut out,
                &path,
                format!(
                    "the archive's {}-byte total size limit is reached",
                    limits.max_total_bytes
                ),
            );
            budget.bytes_left = 0;
            continue;
        }
        let cap = budget.bytes_left.min(limits.max_entry_bytes);
        let (buf, whole) = match crate::zipx::read_local(data, e, cap) {
            Ok(r) => r,
            Err(why) => {
                skip(&mut out, &path, format!("cannot decompress ({why})"));
                if e.cut {
                    damage.partial = None;
                    damage.dropped.push(path);
                }
                continue;
            }
        };
        let real = buf.len() as u64;
        if real > size.max(RATIO_MIN_BYTES) && real / packed > limits.max_ratio {
            skip(
                &mut out,
                &path,
                "inflates past its declared size (zip bomb)".to_string(),
            );
            budget.bytes_left = budget.bytes_left.saturating_sub(real.min(cap));
            continue;
        }
        budget.bytes_left -= real;
        let buf = if whole {
            buf
        } else if is_zip(&buf) {
            // A package or archive cut short: its own reader recovers its entries.
            buf
        } else if crate::damage::is_binary(&buf) {
            skip(
                &mut out,
                &path,
                "cut short (binary, cannot be read in part)".to_string(),
            );
            damage.partial = None;
            damage.dropped.push(path);
            continue;
        } else {
            let kept = complete_prefix(&buf, Records::of(Some(&path), None, &buf)).into_owned();
            damage.dropped_tail = buf.len().saturating_sub(kept.len()) as u64;
            if kept.iter().all(u8::is_ascii_whitespace) {
                damage.partial = None;
                damage.dropped.push(path);
                continue;
            }
            kept
        };
        out.entries.push(Entry { path, data: buf });
    }
    warn!(
        at = data.len(),
        recovered = damage.recovered,
        partial = damage.partial.as_deref().unwrap_or(""),
        dropped = damage.dropped.join(", "),
        error = %err,
        "zip central directory unreadable; entries read from their local headers"
    );
    if out.entries.is_empty() {
        return Err(crate::malformed("zip", damage.nothing_left("zip")));
    }
    info!(
        entries = walked.entries.len(),
        read = out.entries.len(),
        skipped = out.skipped.len(),
        bytes = out.entries.iter().map(|e| e.data.len()).sum::<usize>(),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "zip unpacked from local headers"
    );
    out.damage = Some(damage);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn safe_paths() {
        assert_eq!(safe_path("a/./b.txt").as_deref(), Some("a/b.txt"));
        assert_eq!(safe_path("a\\b.txt").as_deref(), Some("a/b.txt"));
        assert_eq!(safe_path("../etc/passwd"), None);
        assert_eq!(safe_path("a/../../x"), None);
        assert_eq!(safe_path("/etc/passwd"), None);
        assert_eq!(safe_path("C:/win.ini"), None);
        assert!(is_junk("__MACOSX/a.txt") && is_junk("x/.DS_Store") && !is_junk("x/a.txt"));
    }
}
