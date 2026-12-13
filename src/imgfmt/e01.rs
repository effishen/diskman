// SPDX-License-Identifier: GPL-3.0-or-later
//! Expert Witness / EnCase E01 images (EWF-E01, multi-segment).

use super::{VirtualDisk, read_exact_at};
use crate::ext4::raw::{r32, r64};
use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const SIG: &[u8; 8] = b"EVF\x09\x0d\x0a\xff\x00";

struct Chunk {
    seg: usize,
    off: u64,
    compressed: bool,
    /// bytes available for this chunk in the segment (upper bound)
    avail: u64,
}

pub struct E01 {
    segs: Vec<File>,
    chunks: Vec<Chunk>,
    chunk_size: u64,
    size: u64,
    cache: Option<(usize, Vec<u8>)>,
}

/// E01, E02 … E99, EAA … EZZ, FAA … (keeps the case of the first name)
fn segment_path(first: &Path, n: usize) -> PathBuf {
    let ext = first.extension().and_then(|e| e.to_str()).unwrap_or("E01");
    let lower = ext.chars().next().is_some_and(|c| c.is_ascii_lowercase());
    let base = ext.chars().next().unwrap_or('E').to_ascii_uppercase();
    let name = if n < 100 {
        format!("{}{:02}", base, n)
    } else {
        let k = n - 100;
        let c0 = (base as u8 + (k / 676) as u8) as char;
        let c1 = (b'A' + ((k / 26) % 26) as u8) as char;
        let c2 = (b'A' + (k % 26) as u8) as char;
        format!("{c0}{c1}{c2}")
    };
    first.with_extension(if lower {
        name.to_ascii_lowercase()
    } else {
        name
    })
}

impl E01 {
    pub fn open(path: &Path) -> Result<Self> {
        let mut segs = Vec::new();
        let mut chunks: Vec<Chunk> = Vec::new();
        let (mut chunk_size, mut sectors, mut bps) = (0u64, 0u64, 512u64);
        let mut n = 1;
        loop {
            let p = segment_path(path, n);
            let p = if n == 1 { path.to_path_buf() } else { p };
            let Ok(mut f) = File::open(&p) else {
                if n == 1 {
                    bail!("cannot open {}", p.display());
                }
                bail!("segment {} is missing", p.display());
            };
            let flen = f.metadata()?.len();
            let mut hdr = [0u8; 13];
            read_exact_at(&mut f, 0, &mut hdr)?;
            if &hdr[..8] != SIG {
                bail!("{} is not an EWF segment", p.display());
            }
            let seg = segs.len();
            let mut off = 13u64;
            let mut last_sectors: Option<(u64, u64)> = None;
            let mut done = false;
            let mut next_seg = false;
            let mut guard = 0;
            while off + 76 <= flen && guard < 1_000_000 {
                guard += 1;
                let mut d = [0u8; 76];
                read_exact_at(&mut f, off, &mut d)?;
                let ty: String = d[..16]
                    .iter()
                    .take_while(|&&b| b != 0)
                    .map(|&b| b as char)
                    .collect();
                let next = r64(&d, 16);
                let size = r64(&d, 24);
                match ty.as_str() {
                    "volume" | "disk" => {
                        let mut v = vec![0u8; 94];
                        read_exact_at(&mut f, off + 76, &mut v)?;
                        let spc = r32(&v, 8) as u64;
                        bps = r32(&v, 12) as u64;
                        let s64 = r64(&v, 16);
                        sectors = if s64 > 0 && s64 < (1u64 << 48) {
                            s64
                        } else {
                            r32(&v, 16) as u64
                        };
                        chunk_size = spc * bps;
                    }
                    "sectors" => last_sectors = Some((off + 76, off + size)),
                    "table" => {
                        let mut th = [0u8; 24];
                        read_exact_at(&mut f, off + 76, &mut th)?;
                        let count = r32(&th, 0) as usize;
                        let base = r64(&th, 8);
                        let mut raw = vec![0u8; count * 4];
                        read_exact_at(&mut f, off + 76 + 24, &mut raw)?;
                        let mut offs: Vec<(u64, bool)> = Vec::with_capacity(count);
                        let mut prev = 0u64;
                        let mut overflow = 0u64;
                        for i in 0..count {
                            let e = r32(&raw, i * 4);
                            let mut o = base + (e & 0x7FFF_FFFF) as u64 + overflow;
                            // EnCase 6 segments > 2 GiB: offsets wrap at 2^31
                            if o < prev && base == 0 {
                                overflow += 1 << 31;
                                o += 1 << 31;
                            }
                            prev = o;
                            offs.push((o, e & 0x8000_0000 != 0));
                        }
                        let end = last_sectors.map(|s| s.1).unwrap_or(off);
                        for i in 0..count {
                            let (o, c) = offs[i];
                            let nxt = if i + 1 < count { offs[i + 1].0 } else { end };
                            chunks.push(Chunk {
                                seg,
                                off: o,
                                compressed: c,
                                avail: nxt.saturating_sub(o),
                            });
                        }
                    }
                    "next" => {
                        next_seg = true;
                        break;
                    }
                    "done" => {
                        done = true;
                        break;
                    }
                    _ => {}
                }
                if next <= off {
                    break;
                }
                off = next;
            }
            segs.push(f);
            if done || !next_seg {
                break;
            }
            n += 1;
            if n > 2000 {
                bail!("too many segments");
            }
        }
        if chunk_size == 0 {
            bail!("E01 volume section not found");
        }
        let size = sectors * bps;
        Ok(E01 {
            segs,
            chunks,
            chunk_size,
            size,
            cache: None,
        })
    }

    fn load_chunk(&mut self, i: usize) -> Result<&[u8]> {
        if self.cache.as_ref().is_none_or(|c| c.0 != i) {
            let c = self.chunks.get(i).context("chunk index out of range")?;
            let f = &mut self.segs[c.seg];
            let data = if c.compressed {
                let flen = f.metadata()?.len();
                let avail = if c.avail > 0 {
                    c.avail
                } else {
                    (self.chunk_size * 2 + 1024).min(flen - c.off)
                };
                let mut raw = vec![0u8; avail.min(flen - c.off) as usize];
                read_exact_at(f, c.off, &mut raw)?;
                let mut out = Vec::with_capacity(self.chunk_size as usize);
                flate2::read::ZlibDecoder::new(&raw[..])
                    .take(self.chunk_size)
                    .read_to_end(&mut out)
                    .context("E01: corrupt compressed chunk")?;
                out
            } else {
                let mut out = vec![0u8; self.chunk_size as usize];
                super::read_full_at(f, c.off, &mut out)?;
                out
            };
            self.cache = Some((i, data));
        }
        Ok(&self.cache.as_ref().unwrap().1)
    }
}

impl VirtualDisk for E01 {
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let ci = (pos / self.chunk_size) as usize;
            let within = (pos % self.chunk_size) as usize;
            let n = (self.chunk_size as usize - within).min(buf.len() - done);
            if pos >= self.size || ci >= self.chunks.len() {
                buf[done..done + n].fill(0);
            } else {
                let d = self.load_chunk(ci)?;
                let avail = d.len().saturating_sub(within).min(n);
                buf[done..done + avail].copy_from_slice(&d[within..within + avail]);
                buf[done + avail..done + n].fill(0);
            }
            done += n;
        }
        Ok(())
    }
}
