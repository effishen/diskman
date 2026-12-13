// SPDX-License-Identifier: GPL-3.0-or-later
//! Microsoft VHDX (fixed and dynamic, no differencing).

use super::{VirtualDisk, guid, read_exact_at, read_full_at};
use crate::ext4::raw::{r16, r32, r64};
use anyhow::{Result, bail};
use std::fs::File;
use std::path::Path;

const BAT_GUID: &str = "2DC27766-F623-4200-9D64-115E9BFD4A08";
const META_GUID: &str = "8B7CA206-4790-4B9A-B8FE-575F050F886E";
const FILE_PARAMS: &str = "CAA16737-FA36-4D43-B3B6-33F0AA44E76B";
const DISK_SIZE: &str = "2FA54224-CD1B-4876-B211-5DBED83BF4B8";
const LOGICAL_SECTOR: &str = "8141BF1D-A96F-4709-BA47-F233A8FAAB5F";

pub struct Vhdx {
    f: File,
    size: u64,
    block_size: u64,
    chunk_ratio: u64,
    bat: Vec<u64>,
}

fn std_crc32c(data: &[u8]) -> u32 {
    !crate::ext4::raw::crc32c(!0, data)
}

impl Vhdx {
    pub fn open(path: &Path) -> Result<Self> {
        let mut f = File::open(path)?;
        let mut ident = [0u8; 8];
        read_exact_at(&mut f, 0, &mut ident)?;
        if &ident != b"vhdxfile" {
            bail!("not a VHDX file");
        }
        // Pick the valid header with the highest sequence number.
        let mut best: Option<Vec<u8>> = None;
        for off in [64 * 1024u64, 128 * 1024] {
            let mut h = vec![0u8; 4096];
            read_exact_at(&mut f, off, &mut h)?;
            if &h[..4] != b"head" {
                continue;
            }
            let want = r32(&h, 4);
            let mut z = h.clone();
            z[4..8].fill(0);
            if std_crc32c(&z) != want {
                continue;
            }
            if best.as_ref().is_none_or(|b| r64(&h, 8) > r64(b, 8)) {
                best = Some(h);
            }
        }
        let hdr = best.ok_or_else(|| anyhow::anyhow!("VHDX has no valid header"))?;
        if hdr[48..64].iter().any(|&b| b != 0) {
            bail!(
                "this VHDX has unfinished log entries (it was not closed cleanly); attach and detach it once in Windows Disk Management first"
            );
        }
        // Region table
        let mut rt = vec![0u8; 64 * 1024];
        read_exact_at(&mut f, 192 * 1024, &mut rt)?;
        if &rt[..4] != b"regi" {
            bail!("VHDX region table missing");
        }
        let n = r32(&rt, 8) as usize;
        let (mut bat_off, mut bat_len, mut meta_off) = (0u64, 0u64, 0u64);
        for i in 0..n.min(2047) {
            let e = &rt[16 + i * 32..48 + i * 32];
            if e[..16] == guid(BAT_GUID) {
                bat_off = r64(e, 16);
                bat_len = r32(e, 24) as u64;
            } else if e[..16] == guid(META_GUID) {
                meta_off = r64(e, 16);
            } else if r32(e, 28) & 1 != 0 {
                bail!("VHDX uses an unknown required region");
            }
        }
        if bat_off == 0 || meta_off == 0 {
            bail!("VHDX is missing its BAT or metadata region");
        }
        let mut mt = vec![0u8; 64 * 1024];
        read_exact_at(&mut f, meta_off, &mut mt)?;
        if &mt[..8] != b"metadata" {
            bail!("VHDX metadata table missing");
        }
        let cnt = r16(&mt, 10) as usize;
        let (mut block_size, mut size, mut lss, mut has_parent) = (0u64, 0u64, 512u64, false);
        for i in 0..cnt.min(2047) {
            let e = &mt[32 + i * 32..64 + i * 32];
            let off = meta_off + r32(e, 16) as u64;
            let id = &e[..16];
            let mut v = [0u8; 8];
            if id == guid(FILE_PARAMS) {
                read_exact_at(&mut f, off, &mut v)?;
                block_size = r32(&v, 0) as u64;
                has_parent = r32(&v, 4) & 2 != 0;
            } else if id == guid(DISK_SIZE) {
                read_exact_at(&mut f, off, &mut v)?;
                size = r64(&v, 0);
            } else if id == guid(LOGICAL_SECTOR) {
                read_exact_at(&mut f, off, &mut v[..4])?;
                lss = r32(&v, 0) as u64;
            }
        }
        if has_parent {
            bail!("differencing VHDX files need their parent disk; merge them first");
        }
        if block_size == 0 || size == 0 {
            bail!("VHDX metadata is incomplete");
        }
        let chunk_ratio = ((1u64 << 23) * lss) / block_size;
        let mut raw = vec![0u8; bat_len as usize];
        read_exact_at(&mut f, bat_off, &mut raw)?;
        let bat = raw.chunks_exact(8).map(|c| r64(c, 0)).collect();
        Ok(Vhdx {
            f,
            size,
            block_size,
            chunk_ratio,
            bat,
        })
    }
}

impl VirtualDisk for Vhdx {
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let b = pos / self.block_size;
            let within = pos % self.block_size;
            let n = ((self.block_size - within) as usize).min(buf.len() - done);
            let out = &mut buf[done..done + n];
            let idx = (b + b / self.chunk_ratio) as usize;
            let e = if pos < self.size {
                self.bat.get(idx).copied().unwrap_or(0)
            } else {
                0
            };
            match e & 7 {
                6 => {
                    let foff = (e >> 20) << 20;
                    read_full_at(&mut self.f, foff + within, out)?;
                }
                7 => bail!("partially present VHDX blocks (differencing disk) are not supported"),
                _ => out.fill(0),
            }
            done += n;
        }
        Ok(())
    }
}
