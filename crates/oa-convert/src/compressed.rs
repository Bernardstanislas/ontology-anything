//! Single compressed streams (`orders.csv.gz`, `events.jsonl.zst`, `dump.json.bz2`,
//! `sitemap.xml.xz`): one file squeezed on its own, not an archive of many. The stream is
//! decompressed into memory under the same limits as an archive entry (size, total budget,
//! compression ratio), stopping the moment a limit is crossed, so a compression bomb
//! cannot exhaust memory. The caller then reads the bytes as if the inner file had been
//! uploaded alone.

use std::io::{self, Cursor, Read, Write};

use flate2::read::MultiGzDecoder;
use tracing::{info, warn};

use crate::archive::{Budget, ZipLimits, RATIO_MIN_BYTES};

/// A single-stream compression format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Codec {
    Gzip,
    Zstd,
    Bzip2,
    Xz,
}

impl Codec {
    pub const ALL: [Codec; 4] = [Codec::Gzip, Codec::Zstd, Codec::Bzip2, Codec::Xz];

    /// The format's name, as messages and logs say it.
    pub fn label(self) -> &'static str {
        match self {
            Codec::Gzip => "gzip",
            Codec::Zstd => "zstd",
            Codec::Bzip2 => "bzip2",
            Codec::Xz => "xz",
        }
    }

    /// The MIME type a detected stream is reported as. Gzip is `application/x-gzip` here
    /// because `application/gzip` already names a `.tar.gz` archive.
    pub fn mime(self) -> &'static str {
        match self {
            Codec::Gzip => "application/x-gzip",
            Codec::Zstd => "application/zstd",
            Codec::Bzip2 => "application/x-bzip2",
            Codec::Xz => "application/x-xz",
        }
    }

    /// The codec a MIME type names, including the upload aliases (`application/gzip`,
    /// `application/x-zstd`, `application/x-bzip`, `application/x-lzma`...).
    pub fn from_mime(mime: &str) -> Option<Codec> {
        let base = mime
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_ascii_lowercase();
        match base.as_str() {
            "application/gzip" | "application/x-gzip" | "application/gzip-compressed" => {
                Some(Codec::Gzip)
            }
            "application/zstd" | "application/x-zstd" => Some(Codec::Zstd),
            "application/x-bzip2" | "application/x-bzip" | "application/bzip2" => {
                Some(Codec::Bzip2)
            }
            "application/x-xz" | "application/xz" => Some(Codec::Xz),
            _ => None,
        }
    }

    /// File extensions of the format, without the dot.
    pub fn extensions(self) -> &'static [&'static str] {
        match self {
            Codec::Gzip => &["gz", "gzip"],
            Codec::Zstd => &["zst", "zstd"],
            Codec::Bzip2 => &["bz2", "bzip2"],
            Codec::Xz => &["xz"],
        }
    }

    /// The codec a file name's last extension names (`t.csv.gz` → gzip).
    pub fn from_name(name: &str) -> Option<Codec> {
        let (_, ext) = name.rsplit_once('.')?;
        Codec::ALL
            .into_iter()
            .find(|c| c.extensions().iter().any(|e| e.eq_ignore_ascii_case(ext)))
    }
}

/// The codec of `data`, known by its magic bytes. A gzip stream holding a TAR archive is
/// also gzip here; callers that read `.tar.gz` as an archive check
/// [`crate::archive::is_tar_gz`] first.
pub fn sniff(data: &[u8]) -> Option<Codec> {
    if crate::archive::is_gzip(data) {
        return Some(Codec::Gzip);
    }
    if data.len() >= 9 && data.starts_with(&[0x28, 0xB5, 0x2F, 0xFD]) {
        return Some(Codec::Zstd);
    }
    // "BZh" + block size digit + the first block's magic (π) or, for an empty stream,
    // the end-of-stream magic (√π); text that opens with "BZh9" does not match.
    if data.len() >= 10
        && data.starts_with(b"BZh")
        && (b'1'..=b'9').contains(&data[3])
        && (data[4..10] == [0x31, 0x41, 0x59, 0x26, 0x53, 0x59]
            || data[4..10] == [0x17, 0x72, 0x45, 0x38, 0x50, 0x90])
    {
        return Some(Codec::Bzip2);
    }
    if data.starts_with(&[0xFD, b'7', b'z', b'X', b'Z', 0x00]) {
        return Some(Codec::Xz);
    }
    None
}

/// The inner file's name: `t.csv.gz` → `t.csv`, `logs/a.jsonl.zst` → `logs/a.jsonl`.
/// `None` when the name has no compression extension or nothing is left without it.
pub fn inner_name(name: &str) -> Option<&str> {
    Codec::from_name(name)?;
    let (inner, _) = name.rsplit_once('.')?;
    let base = inner.rsplit(['/', '\\']).next().unwrap_or(inner);
    (!base.is_empty()).then_some(inner)
}

/// A decompressed stream.
#[derive(Debug, Clone)]
pub struct Decompressed {
    pub codec: Codec,
    pub data: Vec<u8>,
    /// The original file name a gzip header carries (FNAME), reduced to its last
    /// path segment; `None` for other codecs or when the header has none.
    pub stored_name: Option<String>,
    /// The stream ends before its end marker (a download cut short): `data` is what
    /// decompressed before the cut, its last record possibly incomplete.
    pub truncated: bool,
}

impl Decompressed {
    /// What the cut cost, for warnings and errors; `None` for a whole stream.
    pub fn damage(&self, packed: usize) -> Option<crate::damage::Damage> {
        self.truncated.then(|| {
            crate::damage::Damage::new(
                format!("{} stream", self.codec.label()),
                "truncated",
                packed as u64,
            )
        })
    }
}

/// True when a decoder stopped because its input ended early, not because the data
/// is corrupt (a checksum mismatch, a bad block).
fn is_cut_short(e: &io::Error) -> bool {
    if e.kind() == io::ErrorKind::UnexpectedEof {
        return true;
    }
    let m = e.to_string();
    [
        "failed to fill whole buffer",
        "incomplete deflate",
        "incomplete frame",
        "EOF reached",
    ]
    .iter()
    .any(|p| m.contains(p))
}

/// Collects output under the limits; fails with `InvalidData` the moment one is crossed.
struct Capped<'a> {
    out: Vec<u8>,
    cap: u64,
    packed: u64,
    limits: &'a ZipLimits,
    codec: Codec,
}

impl Capped<'_> {
    fn check(&self) -> io::Result<()> {
        let real = self.out.len() as u64;
        if real > self.cap {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "decompressed {} is over the {}-byte size limit",
                    self.codec.label(),
                    self.cap
                ),
            ));
        }
        if real > RATIO_MIN_BYTES && real / self.packed > self.limits.max_ratio {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!(
                    "compression ratio {}:1 is over {}:1 ({} bomb)",
                    real / self.packed,
                    self.limits.max_ratio,
                    self.codec.label()
                ),
            ));
        }
        Ok(())
    }
}

impl Write for Capped<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // Never grow past the cap by more than one buffer.
        self.out.extend_from_slice(buf);
        self.check()?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Streams `reader` into `sink` in 64 KiB steps so a limit stops the decoder early.
fn pump(mut reader: impl Read, sink: &mut Capped<'_>) -> io::Result<()> {
    let mut chunk = vec![0u8; 64 * 1024];
    loop {
        let n = match reader.read(&mut chunk) {
            Ok(0) => return Ok(()),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        sink.write_all(&chunk[..n])?;
    }
}

/// Decompresses one gzip, zstd, bzip2 or xz stream within `limits` and what is left of
/// `budget` (whose bytes it then spends). A stream cut short gives what decompressed
/// before the cut with [`Decompressed::truncated`] set; a checksum mismatch, corrupt
/// data, a size over the limit or a bomb-like ratio is an error, never a panic.
pub fn decompress(
    data: &[u8],
    limits: &ZipLimits,
    budget: &mut Budget,
) -> crate::Result<Decompressed> {
    let started = std::time::Instant::now();
    let codec = sniff(data)
        .ok_or_else(|| crate::malformed("compressed", "not a gzip, zstd, bzip2 or xz stream"))?;
    let mut sink = Capped {
        out: Vec::with_capacity(
            data.len()
                .saturating_mul(4)
                .min(limits.max_entry_bytes as usize)
                .min(64 << 20),
        ),
        cap: limits.max_entry_bytes.min(budget.bytes_left),
        packed: (data.len() as u64).max(1),
        limits,
        codec,
    };
    let mut stored_name = None;
    let res = match codec {
        Codec::Gzip => {
            let mut dec = MultiGzDecoder::new(Cursor::new(data));
            let r = pump(&mut dec, &mut sink);
            stored_name = dec
                .header()
                .and_then(|h| h.filename())
                .map(|n| String::from_utf8_lossy(n).into_owned())
                .and_then(|n| {
                    n.replace('\\', "/")
                        .rsplit('/')
                        .next()
                        .filter(|s| !s.is_empty() && *s != "." && *s != "..")
                        .map(str::to_string)
                });
            r
        }
        Codec::Zstd => {
            zstd::stream::read::Decoder::new(Cursor::new(data)).and_then(|dec| pump(dec, &mut sink))
        }
        Codec::Bzip2 => pump(
            bzip2::read::MultiBzDecoder::new(Cursor::new(data)),
            &mut sink,
        ),
        Codec::Xz => {
            lzma_rs::xz_decompress(&mut Cursor::new(data), &mut sink).map_err(|e| match e {
                lzma_rs::error::Error::IoError(io) => io,
                other => io::Error::new(io::ErrorKind::InvalidData, other.to_string()),
            })
        }
    };
    let mut truncated = false;
    if let Err(e) = res {
        if is_cut_short(&e) {
            warn!(
                codec = codec.label(),
                packed = data.len(),
                read = sink.out.len(),
                error = %e,
                "{} stream truncated at byte {}; keeping the {} bytes decompressed before the cut",
                codec.label(),
                data.len(),
                sink.out.len()
            );
            truncated = true;
        } else {
            warn!(codec = codec.label(), packed = data.len(), read = sink.out.len(), error = %e, "compressed stream refused");
            return Err(crate::malformed(
                "compressed",
                format!("cannot decompress {}: {e}", codec.label()),
            ));
        }
    }
    let out = sink.out;
    budget.bytes_left = budget.bytes_left.saturating_sub(out.len() as u64);
    info!(
        codec = codec.label(),
        packed = data.len(),
        bytes = out.len(),
        stored_name = stored_name.as_deref().unwrap_or(""),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "compressed stream decompressed"
    );
    Ok(Decompressed {
        codec,
        data: out,
        stored_name,
        truncated,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{write::GzEncoder, Compression};

    fn gz(data: &[u8]) -> Vec<u8> {
        let mut e = GzEncoder::new(Vec::new(), Compression::default());
        e.write_all(data).unwrap();
        e.finish().unwrap()
    }

    #[test]
    fn inner_names() {
        assert_eq!(inner_name("t.csv.gz"), Some("t.csv"));
        assert_eq!(inner_name("logs/a.JSONL.ZST"), Some("logs/a.JSONL"));
        assert_eq!(inner_name("data.gz"), Some("data"));
        assert_eq!(inner_name(".gz"), None);
        assert_eq!(inner_name("t.csv"), None);
    }

    #[test]
    fn gzip_round_trip_and_limits() {
        let mut b = Budget::new(&ZipLimits::default());
        let d = decompress(&gz(b"a,b\n1,2\n"), &ZipLimits::default(), &mut b).unwrap();
        assert_eq!(d.data, b"a,b\n1,2\n");
        let small = ZipLimits {
            max_entry_bytes: 4,
            ..ZipLimits::default()
        };
        let mut b = Budget::new(&small);
        assert!(decompress(&gz(b"a,b\n1,2\n"), &small, &mut b).is_err());
    }

    fn rows(n: usize) -> Vec<u8> {
        (0..n)
            .map(|i| format!("{i},name {i},{}\n", i * 7))
            .collect::<String>()
            .into_bytes()
    }

    fn all_codecs(text: &[u8]) -> Vec<(Codec, Vec<u8>)> {
        let z = zstd::stream::encode_all(text, 3).unwrap();
        let mut b = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        b.write_all(text).unwrap();
        let mut x = Vec::new();
        lzma_rs::xz_compress(&mut Cursor::new(text), &mut x).unwrap();
        vec![
            (Codec::Gzip, gz(text)),
            (Codec::Zstd, z),
            (Codec::Bzip2, b.finish().unwrap()),
            (Codec::Xz, x),
        ]
    }

    #[test]
    fn a_stream_cut_short_returns_what_decompressed_before_the_cut() {
        let text = rows(20_000);
        for (codec, packed) in all_codecs(&text) {
            let whole = decompress(
                &packed,
                &ZipLimits::default(),
                &mut Budget::new(&ZipLimits::default()),
            )
            .unwrap();
            assert!(!whole.truncated, "{codec:?}");
            assert_eq!(whole.data, text);
            let half = &packed[..packed.len() / 2];
            let d = decompress(
                half,
                &ZipLimits::default(),
                &mut Budget::new(&ZipLimits::default()),
            )
            .unwrap_or_else(|e| panic!("{codec:?}: {e}"));
            assert!(d.truncated, "{codec:?}");
            assert!(d.data.len() < text.len(), "{codec:?}");
            // Every byte kept is the original's, in order.
            assert_eq!(&text[..d.data.len()], &d.data[..], "{codec:?}");
            let dmg = d.damage(half.len()).unwrap();
            assert_eq!(dmg.cause(), format!("{} stream truncated", codec.label()));
            assert_eq!(dmg.at, half.len() as u64);
        }
        // gzip, zstd and bzip2 stream as they go: half the input gives output.
        let gz_half = gz(&text);
        let d = decompress(
            &gz_half[..gz_half.len() / 2],
            &ZipLimits::default(),
            &mut Budget::new(&ZipLimits::default()),
        )
        .unwrap();
        assert!(!d.data.is_empty());
    }

    #[test]
    fn corrupt_data_is_still_an_error() {
        let text = rows(2_000);
        for (codec, packed) in all_codecs(&text) {
            let mut bad = packed.clone();
            let n = bad.len();
            bad[n - 6] ^= 0xFF;
            assert!(
                decompress(
                    &bad,
                    &ZipLimits::default(),
                    &mut Budget::new(&ZipLimits::default())
                )
                .is_err(),
                "{codec:?} with a flipped byte must not read"
            );
        }
    }

    #[test]
    fn text_is_not_bzip2() {
        assert_eq!(sniff(b"BZh9 is a name, not a stream"), None);
    }
}
