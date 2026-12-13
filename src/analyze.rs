// SPDX-License-Identifier: GPL-3.0-or-later
//! Quick, read-only look at an image file for the UI: format, size,
//! partitions, and how much the root filesystem actually uses.

use crate::ext4::BlockDev;
use crate::ext4::fs::Fs;
use crate::imgfmt::{self, Kind};
use crate::part::{self, Kind as PKind};
use anyhow::Result;
use std::path::Path;

#[derive(Clone, Debug)]
pub struct FsSummary {
    pub label: String,
    pub size: u64,
    pub used: u64,
}

#[derive(Clone, Debug)]
pub struct ImageSummary {
    pub kind: Kind,
    pub format: String,
    pub file_size: u64,
    /// Size of the disk content, if known without decompressing.
    pub disk_size: Option<u64>,
    pub table: Option<String>,
    pub partitions: usize,
    pub fs: Option<FsSummary>,
    /// Expected size after shrinking (raw images with an ext root only).
    pub shrink_estimate: Option<u64>,
}

impl ImageSummary {
    pub fn is_raw(&self) -> bool {
        self.kind == Kind::Raw
    }
}

pub fn analyze(path: &Path) -> Result<ImageSummary> {
    let kind = imgfmt::detect(path)?;
    let file_size = std::fs::metadata(path)?.len();
    let mut s = ImageSummary {
        kind,
        format: imgfmt::kind_name(kind).to_string(),
        file_size,
        disk_size: None,
        table: None,
        partitions: 0,
        fs: None,
        shrink_estimate: None,
    };
    let Ok(mut disk) = imgfmt::open_disk(path) else {
        if kind == Kind::Zip {
            if let Ok(img) = imgfmt::open_image(path) {
                s.disk_size = img.size;
            }
        }
        return Ok(s);
    };
    let len = disk.size();
    s.disk_size = Some(len);
    struct Adapter<'a>(&'a mut dyn imgfmt::VirtualDisk);
    impl BlockDev for Adapter<'_> {
        fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
            self.0
                .read_at(off, buf)
                .map_err(|e| std::io::Error::other(format!("{e:#}")))
        }
        fn write_at(&mut self, _: u64, _: &[u8]) -> std::io::Result<()> {
            Err(std::io::Error::other("read-only"))
        }
    }
    let mut dev = Adapter(&mut *disk);
    let Ok(table) = part::read_table(&mut dev, len) else {
        return Ok(s);
    };
    let data_parts: Vec<_> = table
        .parts
        .iter()
        .filter(|p| p.kind != PKind::Extended)
        .collect();
    s.partitions = data_parts.len();
    s.table = Some(format!(
        "{} · {} partition{}",
        if table.gpt { "GPT" } else { "MBR" },
        data_parts.len(),
        if data_parts.len() == 1 { "" } else { "s" }
    ));
    if let Some(last) = table.last_partition().cloned() {
        let mut pdev = crate::ext4::OffsetDev {
            inner: &mut dev,
            base: last.start,
        };
        if let Ok(fs) = Fs::open(&mut pdev) {
            let bs = fs.bs;
            let total = fs.blocks_count();
            let free = fs.free_blocks_count().min(total);
            let label: String = fs.sb[0x78..0x88]
                .iter()
                .take_while(|&&b| b != 0)
                .map(|&b| b as char)
                .collect();
            let used_blocks = total - free;
            s.fs = Some(FsSummary {
                label,
                size: total * bs,
                used: used_blocks * bs,
            });
            // Rough estimate: used blocks + PiShrink's headroom.
            let est_blocks = (used_blocks + (free / 100).min(5000) + 2000).min(total);
            s.shrink_estimate = Some(last.start + est_blocks * bs);
        }
    }
    Ok(s)
}
