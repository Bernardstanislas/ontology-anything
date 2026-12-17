//! Pieces every streaming writer shares: a text buffer that spills into the writer as it
//! fills, JSON string escaping that matches `serde_json` byte for byte, the envelope of a
//! text format, and a byte counter for the logs.

use std::io::{self, Write};
use std::ops::{Deref, DerefMut};

use serde::Serialize;

/// Bytes a [`TextOut`] holds before it writes them out.
const SPILL: usize = 64 * 1024;

/// A `String` a text format is built in, written into `out` every [`SPILL`] bytes, so the
/// whole text is never held. With `escape`, the text is written as the inside of a JSON
/// string (the `content` of an envelope).
pub(crate) struct TextOut<'a> {
    buf: String,
    out: &'a mut dyn Write,
    escape: bool,
}

impl<'a> TextOut<'a> {
    pub(crate) fn new(out: &'a mut dyn Write, escape: bool) -> Self {
        Self {
            buf: String::with_capacity(SPILL + SPILL / 4),
            out,
            escape,
        }
    }

    /// Writes the buffer out once it holds [`SPILL`] bytes. Called between facts.
    pub(crate) fn spill(&mut self) -> io::Result<()> {
        if self.buf.len() >= SPILL {
            self.drain()?;
        }
        Ok(())
    }

    fn drain(&mut self) -> io::Result<()> {
        if self.escape {
            write_escaped(self.out, &self.buf)?;
        } else {
            self.out.write_all(self.buf.as_bytes())?;
        }
        self.buf.clear();
        Ok(())
    }

    /// Writes what is left.
    pub(crate) fn finish(mut self) -> io::Result<()> {
        self.drain()
    }
}

impl Deref for TextOut<'_> {
    type Target = String;
    fn deref(&self) -> &String {
        &self.buf
    }
}

impl DerefMut for TextOut<'_> {
    fn deref_mut(&mut self) -> &mut String {
        &mut self.buf
    }
}

/// `s` as the inside of a JSON string, escaped exactly as `serde_json` escapes it: `"`
/// and `\`, the short forms `\b \f \n \r \t`, `\u00xx` (lowercase hex) for the other
/// control characters, everything else as it is.
pub(crate) fn write_escaped(out: &mut dyn Write, s: &str) -> io::Result<()> {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let bytes = s.as_bytes();
    let mut start = 0;
    for (i, &b) in bytes.iter().enumerate() {
        let short: &[u8] = match b {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            b'\n' => b"\\n",
            b'\r' => b"\\r",
            b'\t' => b"\\t",
            0x08 => b"\\b",
            0x0c => b"\\f",
            0x00..=0x1f => b"",
            _ => continue,
        };
        out.write_all(&bytes[start..i])?;
        if short.is_empty() {
            out.write_all(&[
                b'\\',
                b'u',
                b'0',
                b'0',
                HEX[(b >> 4) as usize],
                HEX[(b & 0xf) as usize],
            ])?;
        } else {
            out.write_all(short)?;
        }
        start = i + 1;
    }
    out.write_all(&bytes[start..])
}

/// Writes `v` as compact JSON the way a `serde_json::Value` tree holding it would be
/// written: object keys sorted at every depth, numbers as the tree keeps them.
pub(crate) fn write_value<T: Serialize + ?Sized>(out: &mut dyn Write, v: &T) -> io::Result<()> {
    let v = serde_json::to_value(v).map_err(io::Error::other)?;
    serde_json::to_writer(&mut *out, &v).map_err(io::Error::other)
}

/// Writes the items of a JSON array one by one, a comma between them.
pub(crate) struct Items {
    first: bool,
}

impl Items {
    pub(crate) fn new() -> Self {
        Self { first: true }
    }

    /// The separator before the next item.
    pub(crate) fn next(&mut self, out: &mut dyn Write) -> io::Result<()> {
        if !std::mem::take(&mut self.first) {
            out.write_all(b",")?;
        }
        Ok(())
    }

    /// Writes one item, a `Value` already built.
    pub(crate) fn value(&mut self, out: &mut dyn Write, v: &serde_json::Value) -> io::Result<()> {
        self.next(out)?;
        serde_json::to_writer(&mut *out, v).map_err(io::Error::other)
    }
}

/// The tail of a text format's envelope after its body: `format`, `media_type` and `meta`,
/// in the key order of the `Value` envelope (`content` | `files`, `format`,
/// `media_type`, `meta`).
pub(crate) fn envelope_tail(
    out: &mut dyn Write,
    format: crate::schema::OutputFormat,
    meta: &serde_json::Value,
) -> io::Result<()> {
    out.write_all(b",\"format\":")?;
    serde_json::to_writer(&mut *out, format.as_str()).map_err(io::Error::other)?;
    out.write_all(b",\"media_type\":")?;
    serde_json::to_writer(&mut *out, format.media_type()).map_err(io::Error::other)?;
    out.write_all(b",\"meta\":")?;
    serde_json::to_writer(&mut *out, meta).map_err(io::Error::other)?;
    out.write_all(b"}")
}

/// Counts the bytes written through it, for the logs.
pub(crate) struct Counted<'a> {
    pub(crate) inner: &'a mut dyn Write,
    pub(crate) bytes: u64,
}

impl Write for Counted<'_> {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        let n = self.inner.write(b)?;
        self.bytes += n as u64;
        Ok(n)
    }
    fn write_all(&mut self, b: &[u8]) -> io::Result<()> {
        self.inner.write_all(b)?;
        self.bytes += b.len() as u64;
        Ok(())
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escapes_like_serde_json() {
        let mut s = String::from("plain \"q\" \\ \u{7f} ünï 日本 \u{2028}");
        for b in 0u8..0x20 {
            s.push(b as char);
        }
        let mut out = Vec::new();
        write_escaped(&mut out, &s).unwrap();
        let want = serde_json::to_string(&s).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), want[1..want.len() - 1]);
    }

    #[test]
    fn text_out_spills_and_escapes_the_same_text() {
        let text: String = (0..20_000).map(|i| format!("line {i}\t\"x\"\n")).collect();
        for escape in [false, true] {
            let mut out = Vec::new();
            let mut t = TextOut::new(&mut out, escape);
            for line in text.split_inclusive('\n') {
                t.push_str(line);
                t.spill().unwrap();
            }
            t.finish().unwrap();
            let want = if escape {
                let q = serde_json::to_string(&text).unwrap();
                q[1..q.len() - 1].to_string()
            } else {
                text.clone()
            };
            assert_eq!(String::from_utf8(out).unwrap(), want);
        }
    }
}
