// SPDX-License-Identifier: GPL-3.0-or-later
//! VirtualBox VDI (dynamic and fixed).

use super::{VirtualDisk, read_exact_at, read_full_at};
use crate::ext4::raw::{r32, r64};
use anyhow::{Result, bail};
use std::fs::File;
use std::path::Path;

pub struct Vdi {
    f: File,
    size: u64,
    block_size: u64,
    block_extra: u64,
    data_off: u64,
    map: Vec<u32>,
}

impl Vdi {
    pub fn open(path: &Path) -> Result<Self> {
        let mut f = File::open(path)?;
        let mut h = vec![0u8; 512];
        read_exact_at(&mut f, 0, &mut h)?;
        if r32(&h, 0x40) != 0xBEDA_107F {
            bail!("not a VDI file");
        }
        let version = r32(&h, 0x44);
        if version >> 16 != 1 {
            bail!("unsupported VDI version {:#x}", version);
        }
        let itype = r32(&h, 0x4C);
        if itype == 4 || itype == 3 {
            bail!(
                "differencing/undo VDI images need their parent; clone them into a normal disk first"
            );
        }
        let map_off = r32(&h, 0x154) as u64;
        let data_off = r32(&h, 0x158) as u64;
        let size = r64(&h, 0x170);
        let block_size = r32(&h, 0x178) as u64;
        let block_extra = r32(&h, 0x17C) as u64;
        let blocks = r32(&h, 0x180) as usize;
        if block_size == 0 {
            bail!("VDI has an invalid block size");
        }
        let mut raw = vec![0u8; blocks * 4];
        read_exact_at(&mut f, map_off, &mut raw)?;
        let map = raw.chunks_exact(4).map(|c| r32(c, 0)).collect();
        Ok(Vdi {
            f,
            size,
            block_size,
            block_extra,
            data_off,
            map,
        })
    }
}

impl VirtualDisk for Vdi {
    fn size(&self) -> u64 {
        self.size
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        let mut done = 0usize;
        while done < buf.len() {
            let pos = off + done as u64;
            let b = (pos / self.block_size) as usize;
            let within = pos % self.block_size;
            let n = ((self.block_size - within) as usize).min(buf.len() - done);
            let out = &mut buf[done..done + n];
            match self.map.get(b) {
                Some(&idx) if idx < 0xFFFF_FFFE && pos < self.size => {
                    let foff = self.data_off
                        + idx as u64 * (self.block_size + self.block_extra)
                        + self.block_extra
                        + within;
                    read_full_at(&mut self.f, foff, out)?;
                }
                _ => out.fill(0),
            }
            done += n;
        }
        Ok(())
    }
}
