// SPDX-License-Identifier: GPL-3.0-or-later
//! MBR (incl. extended/logical) and GPT partition tables: read, resize the
//! last partition, relocate the GPT backup.

use crate::ext4::BlockDev;
use crate::ext4::raw::*;
use anyhow::{Result, bail};

pub const SECTOR: u64 = 512;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Kind {
    Primary,
    Logical,
    Extended,
    Gpt,
}

#[derive(Clone, Debug)]
pub struct Part {
    /// Partition number as Linux/parted shows it (MBR logical from 5).
    pub number: u32,
    pub start: u64,
    pub size: u64,
    pub kind: Kind,
    pub type_desc: String,
    /// Location of the entry: MBR/EBR sector + slot, or GPT entry index.
    entry_sector: u64,
    entry_slot: usize,
}

impl Part {
    pub fn end(&self) -> u64 {
        self.start + self.size
    }
}

#[derive(Clone, Debug)]
pub struct Table {
    pub gpt: bool,
    pub parts: Vec<Part>,
    gpt_hdr: Option<GptHdr>,
}

#[derive(Clone, Debug)]
struct GptHdr {
    entries_lba: u64,
    num: u32,
    esize: u32,
}

fn mbr_type_name(t: u8) -> String {
    match t {
        0x0B | 0x0C => "FAT32".into(),
        0x0E | 0x06 | 0x04 | 0x01 => "FAT".into(),
        0x83 => "Linux".into(),
        0x82 => "Linux swap".into(),
        0x07 => "NTFS/exFAT".into(),
        0x05 | 0x0F | 0x85 => "Extended".into(),
        0xEE => "GPT protective".into(),
        _ => format!("type 0x{t:02x}"),
    }
}

pub fn read_table(dev: &mut dyn BlockDev, dev_len: u64) -> Result<Table> {
    let mut mbr = vec![0u8; 512];
    dev.read_at(0, &mut mbr)?;
    if mbr[510] != 0x55 || mbr[511] != 0xAA {
        bail!("no partition table found (missing MBR signature)");
    }
    let is_gpt = (0..4).any(|i| mbr[446 + i * 16 + 4] == 0xEE);
    if is_gpt {
        return read_gpt(dev, dev_len);
    }
    let mut parts = Vec::new();
    let mut ext: Option<(u64, u64)> = None;
    for i in 0..4 {
        let e = &mbr[446 + i * 16..446 + (i + 1) * 16];
        let t = e[4];
        let start = r32(e, 8) as u64;
        let len = r32(e, 12) as u64;
        if t == 0 || len == 0 {
            continue;
        }
        let kind = if matches!(t, 0x05 | 0x0F | 0x85) {
            Kind::Extended
        } else {
            Kind::Primary
        };
        if kind == Kind::Extended {
            ext = Some((start, len));
        }
        parts.push(Part {
            number: i as u32 + 1,
            start: start * SECTOR,
            size: len * SECTOR,
            kind,
            type_desc: mbr_type_name(t),
            entry_sector: 0,
            entry_slot: i,
        });
    }
    if let Some((estart, _)) = ext {
        let mut ebr_lba = estart;
        let mut num = 5;
        let mut guard = 0;
        loop {
            guard += 1;
            if guard > 128 {
                bail!("extended partition chain loops");
            }
            let mut ebr = vec![0u8; 512];
            dev.read_at(ebr_lba * SECTOR, &mut ebr)?;
            if ebr[510] != 0x55 || ebr[511] != 0xAA {
                break;
            }
            let e1 = &ebr[446..462];
            if e1[4] != 0 && r32(e1, 12) != 0 {
                parts.push(Part {
                    number: num,
                    start: (ebr_lba + r32(e1, 8) as u64) * SECTOR,
                    size: r32(e1, 12) as u64 * SECTOR,
                    kind: Kind::Logical,
                    type_desc: mbr_type_name(e1[4]),
                    entry_sector: ebr_lba,
                    entry_slot: 0,
                });
                num += 1;
            }
            let e2 = &ebr[462..478];
            if e2[4] == 0 || r32(e2, 8) == 0 {
                break;
            }
            ebr_lba = estart + r32(e2, 8) as u64;
        }
    }
    Ok(Table {
        gpt: false,
        parts,
        gpt_hdr: None,
    })
}

fn read_gpt(dev: &mut dyn BlockDev, dev_len: u64) -> Result<Table> {
    let mut h = vec![0u8; 512];
    dev.read_at(SECTOR, &mut h)?;
    if &h[0..8] != b"EFI PART" {
        // try backup
        dev.read_at(dev_len - SECTOR, &mut h)?;
        if &h[0..8] != b"EFI PART" {
            bail!("GPT header not found");
        }
    }
    let entries_lba = r64(&h, 72);
    let num = r32(&h, 80);
    let esize = r32(&h, 84);
    if esize < 128 || num > 1024 {
        bail!("unsupported GPT layout");
    }
    let mut ents = vec![0u8; (num as usize) * esize as usize];
    dev.read_at(entries_lba * SECTOR, &mut ents)?;
    let mut parts = Vec::new();
    for i in 0..num as usize {
        let e = &ents[i * esize as usize..(i + 1) * esize as usize];
        if e[0..16].iter().all(|&b| b == 0) {
            continue;
        }
        let first = r64(e, 32);
        let last = r64(e, 40);
        let name: String =
            char::decode_utf16((0..36).map(|k| r16(e, 56 + k * 2)).take_while(|&c| c != 0))
                .map(|r| r.unwrap_or('?'))
                .collect();
        parts.push(Part {
            number: i as u32 + 1,
            start: first * SECTOR,
            size: (last + 1 - first) * SECTOR,
            kind: Kind::Gpt,
            type_desc: if name.is_empty() {
                gpt_type_name(&e[0..16])
            } else {
                name
            },
            entry_sector: entries_lba,
            entry_slot: i,
        });
    }
    Ok(Table {
        gpt: true,
        parts,
        gpt_hdr: Some(GptHdr {
            entries_lba,
            num,
            esize,
        }),
    })
}

fn gpt_type_name(g: &[u8]) -> String {
    // Linux filesystem data 0FC63DAF-8483-4772-8E79-3D69D8477DE4
    const LINUX: [u8; 16] = [
        0xAF, 0x3D, 0xC6, 0x0F, 0x83, 0x84, 0x72, 0x47, 0x8E, 0x79, 0x3D, 0x69, 0xD8, 0x47, 0x7D,
        0xE4,
    ];
    const ESP: [u8; 16] = [
        0x28, 0x73, 0x2A, 0xC1, 0x1F, 0xF8, 0xD2, 0x11, 0xBA, 0x4B, 0x00, 0xA0, 0xC9, 0x3E, 0xC9,
        0x3B,
    ];
    if g == LINUX {
        "Linux".into()
    } else if g == ESP {
        "EFI System".into()
    } else {
        "GPT partition".into()
    }
}

impl Table {
    /// The data partition that ends last (extended containers excluded).
    pub fn last_partition(&self) -> Option<&Part> {
        self.parts
            .iter()
            .filter(|p| p.kind != Kind::Extended)
            .max_by_key(|p| p.end())
    }

    /// Smallest image length that still holds every partition (plus the GPT backup).
    pub fn required_len(&self) -> u64 {
        let end = self.parts.iter().map(|p| p.end()).max().unwrap_or(SECTOR);
        if let Some(h) = &self.gpt_hdr {
            end + (h.num as u64 * h.esize as u64).div_ceil(SECTOR) * SECTOR + SECTOR
        } else {
            end
        }
    }

    /// Change the size of partition `number` (bytes, multiple of 512).
    /// For logical partitions the extended container is shrunk to match when
    /// the partition is its last one. For GPT the caller must also call
    /// `write_gpt_backup` once the final image size is known.
    pub fn resize(&mut self, dev: &mut dyn BlockDev, number: u32, new_size: u64) -> Result<()> {
        if new_size % SECTOR != 0 {
            bail!("partition size must be a multiple of 512");
        }
        let idx = self
            .parts
            .iter()
            .position(|p| p.number == number)
            .ok_or_else(|| anyhow::anyhow!("no such partition"))?;
        let p = self.parts[idx].clone();
        let sectors = new_size / SECTOR;
        match p.kind {
            Kind::Primary | Kind::Logical => {
                if sectors > u32::MAX as u64 {
                    bail!("partition too large for MBR");
                }
                let mut s = vec![0u8; 512];
                dev.read_at(p.entry_sector * SECTOR, &mut s)?;
                w32(&mut s, 446 + p.entry_slot * 16 + 12, sectors as u32);
                dev.write_at(p.entry_sector * SECTOR, &s)?;
                if p.kind == Kind::Logical {
                    let new_end = p.start + new_size;
                    let is_last_logical = !self
                        .parts
                        .iter()
                        .any(|q| q.kind == Kind::Logical && q.start > p.start);
                    if is_last_logical {
                        if let Some(e) = self.parts.iter_mut().find(|q| q.kind == Kind::Extended) {
                            let mut m = vec![0u8; 512];
                            dev.read_at(0, &mut m)?;
                            let esz = (new_end - e.start) / SECTOR;
                            w32(&mut m, 446 + e.entry_slot * 16 + 12, esz as u32);
                            dev.write_at(0, &m)?;
                            e.size = esz * SECTOR;
                        }
                    }
                }
            }
            Kind::Gpt => {
                let h = self.gpt_hdr.clone().unwrap();
                let mut ents = vec![0u8; (h.num as usize) * h.esize as usize];
                dev.read_at(h.entries_lba * SECTOR, &mut ents)?;
                let o = p.entry_slot * h.esize as usize;
                let first = p.start / SECTOR;
                w64(&mut ents, o + 40, first + sectors - 1);
                dev.write_at(h.entries_lba * SECTOR, &ents)?;
            }
            Kind::Extended => bail!("cannot resize an extended container directly"),
        }
        self.parts[idx].size = new_size;
        Ok(())
    }

    /// Rewrite the primary GPT header and place the backup header+entries at
    /// the end of an image that is `disk_len` bytes long.
    pub fn write_gpt_backup(&self, dev: &mut dyn BlockDev, disk_len: u64) -> Result<()> {
        let Some(h) = &self.gpt_hdr else {
            return Ok(());
        };
        let total = disk_len / SECTOR;
        let esz = (h.num as u64 * h.esize as u64).div_ceil(SECTOR);
        let mut ents = vec![0u8; (esz * SECTOR) as usize];
        dev.read_at(h.entries_lba * SECTOR, &mut ents)?;
        let ecrc = crc32fast::hash(&ents[..(h.num as usize * h.esize as usize)]);
        let backup_lba = total - 1;
        let backup_entries = backup_lba - esz;
        let last_usable = backup_entries - 1;
        let mut ph = vec![0u8; 512];
        dev.read_at(SECTOR, &mut ph)?;
        let hsize = r32(&ph, 12) as usize;
        w64(&mut ph, 32, backup_lba);
        w64(&mut ph, 48, last_usable);
        w32(&mut ph, 88, ecrc);
        w32(&mut ph, 16, 0);
        let c = crc32fast::hash(&ph[..hsize]);
        w32(&mut ph, 16, c);
        dev.write_at(SECTOR, &ph)?;
        let mut bh = ph.clone();
        w64(&mut bh, 24, backup_lba);
        w64(&mut bh, 32, 1);
        w64(&mut bh, 72, backup_entries);
        w32(&mut bh, 16, 0);
        let c = crc32fast::hash(&bh[..hsize]);
        w32(&mut bh, 16, c);
        dev.write_at(backup_entries * SECTOR, &ents)?;
        dev.write_at(backup_lba * SECTOR, &bh)?;
        // protective MBR size
        let mut m = vec![0u8; 512];
        dev.read_at(0, &mut m)?;
        for i in 0..4 {
            if m[446 + i * 16 + 4] == 0xEE {
                let v = (total - 1).min(u32::MAX as u64) as u32;
                w32(&mut m, 446 + i * 16 + 12, v);
            }
        }
        dev.write_at(0, &m)?;
        Ok(())
    }
}
