// SPDX-License-Identifier: GPL-3.0-or-later
//! VMware VMDK: monolithic/split sparse, streamOptimized (compressed),
//! monolithic/split flat, ZERO extents, via the text descriptor.

use super::{VirtualDisk, read_exact_at, read_full_at};
use crate::ext4::raw::{r32, r64};
use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

const GD_AT_END: u64 = 0xFFFF_FFFF_FFFF_FFFF;
const FLAG_COMPRESSED: u32 = 1 << 16;

enum Extent {
    Flat { f: File, offset: u64 },
    Sparse(Sparse),
    Zero,
}

struct Sparse {
    f: File,
    grain: u64, // bytes
    gtes: u64,
    gd: Vec<u32>,
    gt_cache: Option<(usize, Vec<u32>)>,
    compressed: bool,
    grain_cache: Option<(u64, Vec<u8>)>,
}

pub struct Vmdk {
    extents: Vec<(u64, u64, Extent)>, // (start byte, len bytes, extent)
    size: u64,
}

fn parse_sparse_header(h: &[u8]) -> Result<(u32, u64, u64, u64, u32, u64)> {
    if &h[..4] != b"KDMV" {
        bail!("bad VMDK sparse header");
    }
    let flags = r32(h, 8);
    let capacity = r64(h, 12);
    let grain = r64(h, 20);
    let gtes = r32(h, 44) as u64;
    let gd_off = r64(h, 56);
    Ok((flags, capacity, grain, gd_off, gtes as u32, r64(h, 28)))
}

impl Sparse {
    fn open(path: &Path) -> Result<(Sparse, u64)> {
        let mut f =
            File::open(path).with_context(|| format!("opening extent {}", path.display()))?;
        let len = f.metadata()?.len();
        let mut h = vec![0u8; 512];
        read_exact_at(&mut f, 0, &mut h)?;
        let (mut flags, mut capacity, mut grain, mut gd_off, mut gtes, _) =
            parse_sparse_header(&h)?;
        if gd_off == GD_AT_END {
            // streamOptimized: the real header is in the footer
            let mut ft = vec![0u8; 512];
            read_exact_at(&mut f, len - 1024, &mut ft)?;
            (flags, capacity, grain, gd_off, gtes, _) = parse_sparse_header(&ft)?;
        }
        if grain == 0 || gtes == 0 {
            bail!("VMDK sparse extent has invalid geometry");
        }
        let n_gt = capacity.div_ceil(grain * gtes as u64) as usize;
        let mut raw = vec![0u8; n_gt * 4];
        read_exact_at(&mut f, gd_off * 512, &mut raw)?;
        let gd = raw.chunks_exact(4).map(|c| r32(c, 0)).collect();
        Ok((
            Sparse {
                f,
                grain: grain * 512,
                gtes: gtes as u64,
                gd,
                gt_cache: None,
                compressed: flags & FLAG_COMPRESSED != 0,
                grain_cache: None,
            },
            capacity * 512,
        ))
    }

    fn read(&mut self, off: u64, out: &mut [u8]) -> Result<()> {
        let mut done = 0;
        while done < out.len() {
            let pos = off + done as u64;
            let g = pos / self.grain;
            let within = pos % self.grain;
            let n = ((self.grain - within) as usize).min(out.len() - done);
            let o = &mut out[done..done + n];
            let gt_idx = (g / self.gtes) as usize;
            let gte = (g % self.gtes) as usize;
            let gt_sec = self.gd.get(gt_idx).copied().unwrap_or(0);
            let sec = if gt_sec == 0 {
                0
            } else {
                if self.gt_cache.as_ref().is_none_or(|c| c.0 != gt_idx) {
                    let mut raw = vec![0u8; self.gtes as usize * 4];
                    read_exact_at(&mut self.f, gt_sec as u64 * 512, &mut raw)?;
                    self.gt_cache =
                        Some((gt_idx, raw.chunks_exact(4).map(|c| r32(c, 0)).collect()));
                }
                self.gt_cache.as_ref().unwrap().1[gte]
            };
            if sec <= 1 {
                o.fill(0);
            } else if self.compressed {
                if self.grain_cache.as_ref().is_none_or(|c| c.0 != g) {
                    let mut hdr = [0u8; 12];
                    read_exact_at(&mut self.f, sec as u64 * 512, &mut hdr)?;
                    let csize = r32(&hdr, 8) as usize;
                    let mut cdata = vec![0u8; csize];
                    read_exact_at(&mut self.f, sec as u64 * 512 + 12, &mut cdata)?;
                    let mut data = Vec::with_capacity(self.grain as usize);
                    flate2::read::ZlibDecoder::new(&cdata[..])
                        .read_to_end(&mut data)
                        .context("VMDK: corrupt compressed grain")?;
                    data.resize(self.grain as usize, 0);
                    self.grain_cache = Some((g, data));
                }
                let d = &self.grain_cache.as_ref().unwrap().1;
                o.copy_from_slice(&d[within as usize..within as usize + n]);
            } else {
                read_full_at(&mut self.f, sec as u64 * 512 + within, o)?;
            }
            done += n;
        }
        Ok(())
    }
}

impl Vmdk {
    pub fn open(path: &Path) -> Result<Self> {
        let mut f = File::open(path)?;
        let mut magic = [0u8; 4];
        f.read_exact(&mut magic)?;
        if &magic == b"KDMV" {
            // Single-file sparse (monolithicSparse / streamOptimized). Check the
            // embedded descriptor for a parent.
            let mut h = vec![0u8; 512];
            read_exact_at(&mut f, 0, &mut h)?;
            let desc_off = r64(&h, 28);
            let desc_size = r64(&h, 36);
            if desc_off > 0 && desc_size > 0 && desc_size < 4096 {
                let mut d = vec![0u8; (desc_size * 512) as usize];
                read_exact_at(&mut f, desc_off * 512, &mut d)?;
                let text = String::from_utf8_lossy(&d);
                check_parent(&text)?;
            }
            let (sp, cap) = Sparse::open(path)?;
            return Ok(Vmdk {
                extents: vec![(0, cap, Extent::Sparse(sp))],
                size: cap,
            });
        }
        let mut text = String::new();
        File::open(path)?
            .take(1 << 20)
            .read_to_string(&mut text)
            .context("VMDK descriptor is not text")?;
        check_parent(&text)?;
        let dir = path
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut extents = Vec::new();
        let mut pos = 0u64;
        for line in text.lines() {
            let l = line.trim();
            let mut parts = l.splitn(4, ' ');
            let access = parts.next().unwrap_or("");
            if !matches!(access, "RW" | "RDONLY" | "NOACCESS") {
                continue;
            }
            let sectors: u64 = parts
                .next()
                .unwrap_or("0")
                .parse()
                .context("bad extent size")?;
            let kind = parts.next().unwrap_or("");
            let rest = parts.next().unwrap_or("");
            let len = sectors * 512;
            let (fname, offset) = if let Some(s) = rest.find('"') {
                let e = rest[s + 1..]
                    .find('"')
                    .map(|e| s + 1 + e)
                    .unwrap_or(rest.len());
                let off: u64 = rest[e..]
                    .trim_matches(|c| c == '"' || c == ' ')
                    .parse()
                    .unwrap_or(0);
                (rest[s + 1..e].to_string(), off)
            } else {
                (String::new(), 0)
            };
            let ext = match kind {
                "FLAT" | "VMFS" => Extent::Flat {
                    f: File::open(dir.join(&fname))
                        .with_context(|| format!("opening extent {fname}"))?,
                    offset: offset * 512,
                },
                "SPARSE" | "VMFSSPARSE" => Extent::Sparse(Sparse::open(&dir.join(&fname))?.0),
                "ZERO" => Extent::Zero,
                k => bail!("unsupported VMDK extent type {k}"),
            };
            extents.push((pos, len, ext));
            pos += len;
        }
        if extents.is_empty() {
            bail!("VMDK descriptor lists no extents");
        }
        Ok(Vmdk { extents, size: pos })
    }
}

fn check_parent(text: &str) -> Result<()> {
    for l in text.lines() {
        let l = l.trim();
        if let Some(v) = l.strip_prefix("parentCID=") {
            if !v.trim().eq_ignore_ascii_case("ffffffff") {
                bail!("this VMDK is a snapshot/child disk; consolidate it into one disk first");
            }
        }
    }
    Ok(())
}

impl VirtualDisk for Vmdk {
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let Some(ix) = self
                .extents
                .iter()
                .position(|(s, l, _)| pos >= *s && pos < s + l)
            else {
                buf[done..].fill(0);
                break;
            };
            let (s, l, ext) = &mut self.extents[ix];
            let within = pos - *s;
            let n = ((*l - within) as usize).min(buf.len() - done);
            let o = &mut buf[done..done + n];
            match ext {
                Extent::Flat { f, offset } => read_full_at(f, *offset + within, o)?,
                Extent::Sparse(sp) => sp.read(within, o)?,
                Extent::Zero => o.fill(0),
            }
            done += n;
        }
        Ok(())
    }
}
