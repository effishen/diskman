// SPDX-License-Identifier: GPL-3.0-or-later
//! Copy-on-write view of a disk image.
//!
//! PiShrink copies the whole image and then works on the copy. We instead
//! open the source read-only, keep early writes in memory, decide how big the
//! result will be, and only then copy the part of the source that survives
//! into the output file. Blocks that must move are read from the source.
//! This keeps the original untouched and avoids copying gigabytes that are
//! about to be cut off anyway.

use crate::ext4::{BlockDev, Reporter};
use anyhow::{Result, bail};
use std::collections::BTreeMap;
use std::fs::File;
use std::io;

const SEC: u64 = 512;

pub struct OverlayDev {
    src: File,
    src_len: u64,
    out: Option<File>,
    /// bytes [0, limit) of the output are valid
    limit: u64,
    mem: BTreeMap<u64, Vec<u8>>,
    inplace: bool,
}

impl OverlayDev {
    pub fn new(src: File, inplace: bool) -> io::Result<Self> {
        let src_len = src.metadata()?.len();
        Ok(OverlayDev {
            src,
            src_len,
            out: None,
            limit: 0,
            mem: BTreeMap::new(),
            inplace,
        })
    }
    pub fn src_len(&self) -> u64 {
        self.src_len
    }
    pub fn is_inplace(&self) -> bool {
        self.inplace
    }
    pub fn pending_bytes(&self) -> u64 {
        self.mem.len() as u64 * SEC
    }

    fn base_read(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        let end = off + buf.len() as u64;
        if end > self.src_len && (self.out.is_none() || end > self.limit) {
            // reads past the end of the source read as zeros
            let valid = self.src_len.saturating_sub(off).min(buf.len() as u64) as usize;
            buf[valid..].fill(0);
            if valid > 0 {
                return self.base_read(off, &mut buf[..valid]);
            }
            return Ok(());
        }
        match &mut self.out {
            Some(o) if off < self.limit => {
                let n = ((self.limit - off) as usize).min(buf.len());
                BlockDev::read_at(o, off, &mut buf[..n])?;
                if n < buf.len() {
                    BlockDev::read_at(&mut self.src, off + n as u64, &mut buf[n..])?;
                }
                Ok(())
            }
            _ => BlockDev::read_at(&mut self.src, off, buf),
        }
    }

    /// Switch to "real output" mode: copy source bytes [0, limit) into `out`,
    /// then flush the in-memory writes that fall in that range.
    pub fn attach_output(&mut self, mut out: File, limit: u64, log: &dyn Reporter) -> Result<()> {
        if self.inplace {
            bail!("attach_output in in-place mode");
        }
        out.set_len(0)?;
        let chunk = 8u64 << 20;
        let mut buf = vec![0u8; chunk as usize];
        let mut off = 0;
        let copy_end = limit.min(self.src_len);
        while off < copy_end {
            if log.cancelled() {
                bail!("cancelled");
            }
            let n = chunk.min(copy_end - off) as usize;
            BlockDev::read_at(&mut self.src, off, &mut buf[..n])?;
            BlockDev::write_at(&mut out, off, &buf[..n])?;
            off += n as u64;
            log.progress(off, copy_end);
        }
        if limit > copy_end {
            out.set_len(limit)?;
        }
        let keys: Vec<u64> = self
            .mem
            .range(..limit.div_ceil(SEC))
            .map(|(k, _)| *k)
            .collect();
        for k in keys {
            let data = self.mem.remove(&k).unwrap();
            BlockDev::write_at(&mut out, k * SEC, &data)?;
        }
        self.out = Some(out);
        self.limit = limit;
        Ok(())
    }

    pub fn output(&mut self) -> Option<&mut File> {
        if self.inplace {
            Some(&mut self.src)
        } else {
            self.out.as_mut()
        }
    }
}

impl BlockDev for OverlayDev {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        if self.inplace {
            return BlockDev::read_at(&mut self.src, off, buf);
        }
        self.base_read(off, buf)?;
        if self.mem.is_empty() {
            return Ok(());
        }
        let end = off + buf.len() as u64;
        for (&sec, data) in self.mem.range(off / SEC..end.div_ceil(SEC)) {
            let s = sec * SEC;
            let a = s.max(off);
            let b = (s + SEC).min(end);
            if a < b {
                buf[(a - off) as usize..(b - off) as usize]
                    .copy_from_slice(&data[(a - s) as usize..(b - s) as usize]);
            }
        }
        Ok(())
    }

    fn write_at(&mut self, off: u64, data: &[u8]) -> io::Result<()> {
        if self.inplace {
            return BlockDev::write_at(&mut self.src, off, data);
        }
        let end = off + data.len() as u64;
        // Part that goes straight to the output file.
        let direct_end = if self.out.is_some() {
            self.limit.min(end)
        } else {
            off
        };
        if direct_end > off {
            let n = (direct_end - off) as usize;
            let o = self.out.as_mut().unwrap();
            BlockDev::write_at(o, off, &data[..n])?;
            // drop any stale overlay sectors
            let keys: Vec<u64> = self
                .mem
                .range(off / SEC..direct_end.div_ceil(SEC))
                .map(|(k, _)| *k)
                .collect();
            for k in keys {
                self.mem.remove(&k);
            }
        }
        // Remainder goes to the memory overlay, sector by sector.
        let mut pos = direct_end.max(off);
        while pos < end {
            let sec = pos / SEC;
            let s = sec * SEC;
            let a = pos;
            let b = (s + SEC).min(end);
            let mut sector = match self.mem.remove(&sec) {
                Some(v) => v,
                None => {
                    let mut v = vec![0u8; SEC as usize];
                    if a != s || b != s + SEC {
                        self.base_read(s, &mut v)?;
                    }
                    v
                }
            };
            sector[(a - s) as usize..(b - s) as usize]
                .copy_from_slice(&data[(a - off) as usize..(b - off) as usize]);
            self.mem.insert(sec, sector);
            pos = b;
        }
        Ok(())
    }

    fn flush(&mut self) -> io::Result<()> {
        if let Some(o) = self.output() {
            o.sync_data()?;
        }
        Ok(())
    }
}
