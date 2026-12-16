//! A read-only Compound File Binary (OLE2) reader, the container of HWP 5.0 files and
//! of the legacy Office formats (.doc, .xls, .ppt, .msg).
//!
//! Written from the published [MS-CFB] layout: a 512-byte header, a FAT of sector
//! chains (located through the DIFAT), a directory of 128-byte entries kept as a
//! red-black tree per storage, and a mini stream for streams under 4 KiB.
//! Every chain walk is bounded, so a looped or truncated file fails instead of hanging.

use std::collections::HashMap;

use crate::zipx::MAX_ENTRY_BYTES;

pub(crate) const MAGIC: [u8; 8] = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1];

const END: u32 = 0xFFFF_FFFE;
const FREE: u32 = 0xFFFF_FFFF;
const NOSTREAM: u32 = 0xFFFF_FFFF;

struct Entry {
    kind: u8,
    left: u32,
    right: u32,
    child: u32,
    start: u32,
    size: u64,
}

pub(crate) struct Cfb<'a> {
    data: &'a [u8],
    /// Format name used in error messages (`hwp`, `doc`, `xls`, ...).
    format: &'static str,
    sector: usize,
    mini_sector: usize,
    cutoff: u64,
    fat: Vec<u32>,
    minifat: Vec<u32>,
    mini_stream: Vec<u8>,
    entries: Vec<Entry>,
    /// `Storage/Stream` path to entry index; only streams are listed.
    paths: HashMap<String, usize>,
}

fn u16_at(b: &[u8], o: usize) -> Option<u16> {
    b.get(o..o + 2).map(|s| u16::from_le_bytes([s[0], s[1]]))
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    b.get(o..o + 4)
        .map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn err_as(format: &'static str, detail: impl std::fmt::Display) -> crate::Error {
    crate::malformed(format, format!("compound file: {detail}"))
}

impl<'a> Cfb<'a> {
    pub(crate) fn open(data: &'a [u8]) -> crate::Result<Self> {
        Self::open_as(data, "hwp")
    }

    /// Opens a compound file; errors name `format`.
    pub(crate) fn open_as(data: &'a [u8], format: &'static str) -> crate::Result<Self> {
        let err = |detail: String| err_as(format, detail);
        if data.len() < 512 || data[..8] != MAGIC {
            return Err(err("bad signature".to_string()));
        }
        let major = u16_at(data, 0x1A).unwrap_or(0);
        let shift = u16_at(data, 0x1E).unwrap_or(0);
        let sector = match shift {
            9 | 12 => 1usize << shift,
            s => return Err(err(format!("unsupported sector shift {s}"))),
        };
        let mini_sector = 1usize << u16_at(data, 0x20).unwrap_or(6).min(12);
        let mut cfb = Cfb {
            data,
            format,
            sector,
            mini_sector,
            cutoff: u32_at(data, 0x38).unwrap_or(4096) as u64,
            fat: Vec::new(),
            minifat: Vec::new(),
            mini_stream: Vec::new(),
            entries: Vec::new(),
            paths: HashMap::new(),
        };
        let max_sectors = data.len() / sector + 1;

        // DIFAT: 109 entries in the header, then a chain of DIFAT sectors.
        let mut fat_sectors: Vec<u32> = (0..109)
            .filter_map(|i| u32_at(data, 0x4C + i * 4))
            .filter(|&s| s < END)
            .collect();
        let mut difat = u32_at(data, 0x44).unwrap_or(END);
        let per = sector / 4;
        let mut hops = 0;
        while difat < END && hops < max_sectors {
            let s = cfb
                .sector_bytes(difat)
                .ok_or_else(|| err("DIFAT sector out of range".to_string()))?;
            fat_sectors.extend(
                (0..per - 1)
                    .filter_map(|i| u32_at(s, i * 4))
                    .filter(|&v| v < END),
            );
            difat = u32_at(s, (per - 1) * 4).unwrap_or(END);
            hops += 1;
        }
        for sid in fat_sectors {
            let s = cfb
                .sector_bytes(sid)
                .ok_or_else(|| err("FAT sector out of range".to_string()))?;
            cfb.fat.extend((0..per).filter_map(|i| u32_at(s, i * 4)));
        }

        let dir = cfb.read_chain(u32_at(data, 0x30).unwrap_or(END), None)?;
        for e in dir.as_chunks::<128>().0 {
            let size = u32_at(e, 120).unwrap_or(0) as u64
                | if major >= 4 {
                    (u32_at(e, 124).unwrap_or(0) as u64) << 32
                } else {
                    0
                };
            cfb.entries.push(Entry {
                kind: e[66],
                left: u32_at(e, 68).unwrap_or(NOSTREAM),
                right: u32_at(e, 72).unwrap_or(NOSTREAM),
                child: u32_at(e, 76).unwrap_or(NOSTREAM),
                start: u32_at(e, 116).unwrap_or(END),
                size,
            });
        }
        let root = cfb
            .entries
            .first()
            .filter(|r| r.kind == 5)
            .ok_or_else(|| err("no root entry".to_string()))?;
        let (root_start, root_size, root_child) = (root.start, root.size, root.child);

        let minifat = cfb.read_chain(u32_at(data, 0x3C).unwrap_or(END), None)?;
        cfb.minifat = minifat
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| u32::from_le_bytes(*c))
            .collect();
        cfb.mini_stream = cfb.read_chain(root_start, Some(root_size))?;

        // Collect stream paths: every storage keeps its children as a binary tree.
        let names: Vec<String> = dir
            .as_chunks::<128>()
            .0
            .iter()
            .map(|e| {
                let len = (u16_at(e, 64).unwrap_or(0) as usize).min(64) / 2;
                let units: Vec<u16> = (0..len)
                    .filter_map(|i| u16_at(e, i * 2))
                    .take_while(|&u| u != 0)
                    .collect();
                String::from_utf16_lossy(&units)
            })
            .collect();
        let mut stack: Vec<(u32, String)> = vec![(root_child, String::new())];
        let mut seen = vec![false; cfb.entries.len()];
        while let Some((id, prefix)) = stack.pop() {
            let Some(e) = cfb.entries.get(id as usize) else {
                continue;
            };
            if std::mem::replace(&mut seen[id as usize], true) {
                continue;
            }
            stack.push((e.left, prefix.clone()));
            stack.push((e.right, prefix.clone()));
            let path = if prefix.is_empty() {
                names[id as usize].clone()
            } else {
                format!("{prefix}/{}", names[id as usize])
            };
            match e.kind {
                1 => stack.push((e.child, path)),
                2 => {
                    cfb.paths.insert(path, id as usize);
                }
                _ => {}
            }
        }
        Ok(cfb)
    }

    fn sector_bytes(&self, sid: u32) -> Option<&'a [u8]> {
        let start = (sid as usize).checked_add(1)?.checked_mul(self.sector)?;
        let data: &'a [u8] = self.data;
        data.get(start..start + self.sector)
            .or_else(|| data.get(start..))
            .filter(|s| !s.is_empty())
    }

    /// Reads a FAT chain; `size` trims the result when known.
    fn read_chain(&self, mut sid: u32, size: Option<u64>) -> crate::Result<Vec<u8>> {
        let mut out = Vec::new();
        let limit = size.unwrap_or(MAX_ENTRY_BYTES);
        let mut hops = 0usize;
        while sid != END && sid != FREE {
            if hops > self.fat.len() || out.len() as u64 > limit.saturating_add(self.sector as u64)
            {
                return Err(self.err("sector chain loops or is too long"));
            }
            out.extend_from_slice(
                self.sector_bytes(sid)
                    .ok_or_else(|| self.err(format!("sector {sid} out of range")))?,
            );
            sid = *self
                .fat
                .get(sid as usize)
                .ok_or_else(|| self.err(format!("sector {sid} not in FAT")))?;
            hops += 1;
        }
        if let Some(s) = size {
            if (out.len() as u64) < s {
                return Err(self.err("stream is shorter than its directory size"));
            }
            out.truncate(s as usize);
        }
        Ok(out)
    }

    fn read_mini(&self, mut sid: u32, size: u64) -> crate::Result<Vec<u8>> {
        let mut out = Vec::with_capacity(size as usize);
        let mut hops = 0usize;
        while sid != END && sid != FREE && (out.len() as u64) < size {
            if hops > self.minifat.len() {
                return Err(self.err("mini chain loops"));
            }
            let start = sid as usize * self.mini_sector;
            let chunk = self
                .mini_stream
                .get(start..start + self.mini_sector)
                .ok_or_else(|| self.err(format!("mini sector {sid} out of range")))?;
            out.extend_from_slice(chunk);
            sid = *self
                .minifat
                .get(sid as usize)
                .ok_or_else(|| self.err(format!("mini sector {sid} not in mini FAT")))?;
            hops += 1;
        }
        if (out.len() as u64) < size {
            return Err(self.err("mini stream is shorter than its directory size"));
        }
        out.truncate(size as usize);
        Ok(out)
    }

    fn err(&self, detail: impl std::fmt::Display) -> crate::Error {
        err_as(self.format, detail)
    }

    pub(crate) fn has(&self, path: &str) -> bool {
        self.paths.contains_key(path)
    }

    /// The stored spelling of `path`, matched without regard to ASCII case as CFB
    /// names are compared.
    pub(crate) fn find(&self, path: &str) -> Option<&str> {
        if let Some((k, _)) = self.paths.get_key_value(path) {
            return Some(k.as_str());
        }
        self.paths
            .keys()
            .find(|k| k.eq_ignore_ascii_case(path))
            .map(String::as_str)
    }

    /// Every stream path, sorted, such as `__recip_version1.0_#00000000/__substg1.0_3001001F`.
    pub(crate) fn streams(&self) -> Vec<&str> {
        let mut v: Vec<&str> = self.paths.keys().map(String::as_str).collect();
        v.sort_unstable();
        v
    }

    /// Reads a stream by its `/`-joined path, such as `BodyText/Section0`.
    pub(crate) fn read(&self, path: &str) -> crate::Result<Vec<u8>> {
        let e = self
            .find(path)
            .and_then(|p| self.paths.get(p))
            .map(|&i| &self.entries[i])
            .ok_or_else(|| self.err(format!("missing stream {path}")))?;
        if e.size > MAX_ENTRY_BYTES {
            return Err(self.err(format!(
                "stream {path} is larger than {MAX_ENTRY_BYTES} bytes"
            )));
        }
        if e.size < self.cutoff {
            self.read_mini(e.start, e.size)
        } else {
            self.read_chain(e.start, Some(e.size))
        }
    }
}
