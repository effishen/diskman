// SPDX-License-Identifier: GPL-3.0-or-later
//! Microsoft VHD (fixed and dynamic).

use super::{VirtualDisk, read_exact_at, read_full_at};
use crate::ext4::raw::{rbe32, rbe64};
use anyhow::{Result, bail};
use std::fs::File;
use std::path::Path;

pub struct Vhd {
    f: File,
    size: u64,
    /// None = fixed
    bat: Option<Vec<u32>>,
    block_size: u64,
    bitmap_bytes: u64,
}

impl Vhd {
    pub fn open(path: &Path) -> Result<Self> {
        let mut f = File::open(path)?;
        let len = f.metadata()?.len();
        let mut footer = [0u8; 512];
        read_exact_at(&mut f, len - 512, &mut footer)?;
        if &footer[..8] != b"conectix" {
            // dynamic disks keep a copy of the footer at offset 0
            read_exact_at(&mut f, 0, &mut footer)?;
            if &footer[..8] != b"conectix" {
                bail!("VHD footer not found");
            }
        }
        let size = rbe64(&footer, 48);
        let dtype = rbe32(&footer, 60);
        match dtype {
            2 => Ok(Vhd {
                f,
                size,
                bat: None,
                block_size: 0,
                bitmap_bytes: 0,
            }),
            3 => {
                let hdr_off = rbe64(&footer, 16);
                let mut h = [0u8; 1024];
                read_exact_at(&mut f, hdr_off, &mut h)?;
                if &h[..8] != b"cxsparse" {
                    bail!("VHD dynamic header not found");
                }
                let table = rbe64(&h, 16);
                let entries = rbe32(&h, 28) as usize;
                let block_size = rbe32(&h, 32) as u64;
                if block_size == 0 || block_size % 512 != 0 {
                    bail!("VHD has an invalid block size");
                }
                let mut raw = vec![0u8; entries * 4];
                read_exact_at(&mut f, table, &mut raw)?;
                let bat = (0..entries).map(|i| rbe32(&raw, i * 4)).collect();
                let bitmap_bytes = (block_size / 512).div_ceil(8).div_ceil(512) * 512;
                Ok(Vhd {
                    f,
                    size,
                    bat: Some(bat),
                    block_size,
                    bitmap_bytes,
                })
            }
            4 => bail!("differencing VHDs need their parent disk; merge them into one disk first"),
            t => bail!("unsupported VHD disk type {t}"),
        }
    }
}

impl VirtualDisk for Vhd {
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        let Some(bat) = &self.bat else {
            let n = (self.size.saturating_sub(off)).min(buf.len() as u64) as usize;
            read_full_at(&mut self.f, off, &mut buf[..n])?;
            buf[n..].fill(0);
            return Ok(());
        };
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let blk = (pos / self.block_size) as usize;
            let within = pos % self.block_size;
            let n = ((self.block_size - within) as usize).min(buf.len() - done);
            let out = &mut buf[done..done + n];
            match bat.get(blk) {
                Some(&s) if s != 0xFFFF_FFFF && pos < self.size => {
                    let foff = s as u64 * 512 + self.bitmap_bytes + within;
                    read_full_at(&mut self.f, foff, out)?;
                }
                _ => out.fill(0),
            }
            done += n;
        }
        Ok(())
    }
}
