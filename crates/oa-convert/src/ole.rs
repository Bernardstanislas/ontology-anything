//! Shared pieces of the legacy (97-2003) Office readers: bounds-checked little-endian
//! reads, code page decoding, and the limits that keep a hostile file from using
//! unbounded memory or time.

use crate::cfb::Cfb;
use crate::Format;

/// Records read from one stream before the reader stops with a warning.
pub(crate) const MAX_RECORDS: usize = 4_000_000;
/// Characters of text a reader keeps from one file.
pub(crate) const MAX_TEXT_CHARS: usize = 64 << 20;
/// Non-empty cells kept from one workbook.
pub(crate) const MAX_CELLS: usize = 4_000_000;
/// Container nesting followed in record trees.
pub(crate) const MAX_DEPTH: usize = 32;

/// A cursor over a byte slice whose every read is checked, so truncated or lying
/// lengths end in [`crate::Error::Malformed`] instead of a panic.
#[derive(Clone)]
pub(crate) struct Reader<'a> {
    pub(crate) b: &'a [u8],
    pub(crate) pos: usize,
    format: &'static str,
}

impl<'a> Reader<'a> {
    pub(crate) fn new(b: &'a [u8], format: &'static str) -> Self {
        Reader { b, pos: 0, format }
    }

    pub(crate) fn at(b: &'a [u8], pos: usize, format: &'static str) -> Self {
        Reader { b, pos, format }
    }

    pub(crate) fn remaining(&self) -> usize {
        self.b.len().saturating_sub(self.pos)
    }

    pub(crate) fn bytes(&mut self, n: usize) -> crate::Result<&'a [u8]> {
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.b.len())
            .ok_or_else(|| {
                crate::malformed(
                    self.format,
                    format!("needs {n} bytes at offset {} of {}", self.pos, self.b.len()),
                )
            })?;
        let s = &self.b[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    pub(crate) fn skip(&mut self, n: usize) -> crate::Result<()> {
        self.bytes(n).map(|_| ())
    }

    pub(crate) fn u8(&mut self) -> crate::Result<u8> {
        Ok(self.bytes(1)?[0])
    }

    pub(crate) fn u16(&mut self) -> crate::Result<u16> {
        let s = self.bytes(2)?;
        Ok(u16::from_le_bytes([s[0], s[1]]))
    }

    pub(crate) fn u32(&mut self) -> crate::Result<u32> {
        let s = self.bytes(4)?;
        Ok(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
    }

    pub(crate) fn f64(&mut self) -> crate::Result<f64> {
        let s = self.bytes(8)?;
        let mut a = [0u8; 8];
        a.copy_from_slice(s);
        Ok(f64::from_le_bytes(a))
    }
}

pub(crate) fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o.checked_add(2)?)
        .map(|s| u16::from_le_bytes([s[0], s[1]]))
}

pub(crate) fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o.checked_add(4)?)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

/// UTF-16LE bytes to text; a trailing odd byte and lone surrogates are replaced.
pub(crate) fn utf16le(b: &[u8]) -> String {
    let units: Vec<u16> = b
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes(*c))
        .collect();
    String::from_utf16_lossy(&units)
}

/// "Compressed" UTF-16: each byte is the low byte of a code unit (ISO-8859-1).
pub(crate) fn latin1(b: &[u8]) -> String {
    b.iter().map(|&c| c as char).collect()
}

/// Decodes bytes in a Windows code page number (1252, 949, 932, 936, 950, 125x,
/// 874, 10000, 1200, 65001). Unknown pages fall back to Windows-1252.
pub(crate) fn decode_codepage(b: &[u8], codepage: u16) -> String {
    let label: &[u8] = match codepage {
        1200 => return utf16le(b),
        65001 => return String::from_utf8_lossy(b).into_owned(),
        949 | 1361 => b"euc-kr",
        932 => b"shift_jis",
        936 => b"gbk",
        950 => b"big5",
        874 => b"windows-874",
        1250 => b"windows-1250",
        1251 => b"windows-1251",
        1253 => b"windows-1253",
        1254 => b"windows-1254",
        1255 => b"windows-1255",
        1256 => b"windows-1256",
        1257 => b"windows-1257",
        1258 => b"windows-1258",
        10000 | 32768 => b"macintosh",
        20866 => b"koi8-r",
        _ => b"windows-1252",
    };
    let enc = encoding_rs::Encoding::for_label(label).unwrap_or(encoding_rs::WINDOWS_1252);
    enc.decode_without_bom_handling(b).0.into_owned()
}

/// Which legacy Office format a compound file holds, judged by its stream names:
/// `WordDocument`, `Workbook` / `Book`, `PowerPoint Document`, or an Outlook message's
/// `__properties_version1.0` with `__substg1.0_*` property streams.
pub(crate) fn sniff(cfb: &Cfb) -> Option<Format> {
    if cfb.find("WordDocument").is_some() {
        return Some(Format::Doc);
    }
    if cfb.find("Workbook").is_some() || cfb.find("Book").is_some() {
        return Some(Format::Xls);
    }
    if cfb.find("PowerPoint Document").is_some() {
        return Some(Format::Ppt);
    }
    let top: Vec<&str> = cfb
        .streams()
        .into_iter()
        .filter(|p| !p.contains('/'))
        .collect();
    if top
        .iter()
        .any(|p| p.eq_ignore_ascii_case("__properties_version1.0"))
        && top.iter().any(|p| {
            p.len() > 12 && p.is_char_boundary(12) && p[..12].eq_ignore_ascii_case("__substg1.0_")
        })
    {
        return Some(Format::Msg);
    }
    None
}

/// `PIDSI_TITLE` from the `\u{5}SummaryInformation` property set of an Office file,
/// read as `VT_LPSTR` in the set's code page or as `VT_LPWSTR`.
pub(crate) fn summary_title(cfb: &Cfb) -> Option<String> {
    let b = cfb.read("\u{5}SummaryInformation").ok()?;
    let rd = |o: usize| u32_at(&b, o).map(|v| v as usize);
    let sec = rd(44)?;
    let count = rd(sec.checked_add(4)?)?.min(256);
    let mut codepage = 1252u16;
    let mut title: Option<(usize, u32)> = None;
    for p in 0..count {
        let id = rd(sec + 8 + p * 8)?;
        let at = sec.checked_add(rd(sec + 12 + p * 8)?)?;
        match id {
            1 if rd(at)? == 0x02 => codepage = u16_at(&b, at + 4)?,
            2 => title = Some((at, u32_at(&b, at)?)),
            _ => {}
        }
    }
    let (at, ty) = title?;
    let n = rd(at + 4)?.min(4096);
    let t = match ty {
        0x1E => {
            let raw = b.get(at + 8..at + 8 + n)?;
            let raw = raw.split(|&c| c == 0).next().unwrap_or(raw);
            decode_codepage(raw, codepage)
        }
        0x1F => {
            let raw = b.get(at + 8..at + 8 + n * 2)?;
            utf16le(raw).split('\0').next().unwrap_or("").to_string()
        }
        _ => return None,
    };
    let t = t.trim().to_string();
    (!t.is_empty()).then_some(t)
}

/// Strips C0 controls other than tab and newline, and folds no-break spaces.
pub(crate) fn clean_line(s: &str) -> String {
    let out: String = s
        .chars()
        .filter_map(|c| match c {
            '\t' | '\n' => Some(c),
            '\u{a0}' => Some(' '),
            c if (c as u32) < 0x20 || c == '\u{fffe}' || c == '\u{ffff}' => None,
            c => Some(c),
        })
        .collect();
    out.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_refuses_reads_past_the_end() {
        let mut r = Reader::new(&[1, 2, 3], "doc");
        assert_eq!(r.u16().unwrap(), 0x0201);
        assert!(r.u16().is_err());
        assert!(r.bytes(usize::MAX).is_err());
        assert_eq!(r.u8().unwrap(), 3);
    }

    #[test]
    fn code_pages_decode() {
        assert_eq!(decode_codepage(&[0xC7, 0xD1, 0xB1, 0xDB], 949), "한글");
        assert_eq!(
            decode_codepage(&[0x93, b'a', 0x94], 1252),
            "\u{201c}a\u{201d}"
        );
        assert_eq!(decode_codepage(&[b'a', 0], 1200), "a");
    }
}
