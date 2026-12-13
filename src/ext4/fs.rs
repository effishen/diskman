// SPDX-License-Identifier: GPL-3.0-or-later
//! Superblock, group descriptors, inode and block I/O.

use super::raw::*;
use super::*;
use anyhow::{Context, Result, anyhow, bail};

pub const SB_MAGIC: u16 = 0xEF53;

pub struct Fs<'a> {
    pub dev: &'a mut dyn BlockDev,
    /// Raw primary superblock (1024 bytes).
    pub sb: Vec<u8>,
    pub bs: u64,
    pub fdb: u64,
    pub bpg: u64,
    pub ipg: u64,
    pub isize: usize,
    pub desc_size: usize,
    pub ngroups: u64,
    /// Raw group descriptors, `desc_size` bytes each.
    pub gd: Vec<Vec<u8>>,
    pub csum_seed: u32,
    pub warnings: Vec<String>,
}

/// Parsed inode (raw on-disk bytes, `isize` long).
#[derive(Clone)]
pub struct Inode {
    pub raw: Vec<u8>,
}

impl Inode {
    pub fn mode(&self) -> u16 {
        r16(&self.raw, 0)
    }
    pub fn set_mode(&mut self, v: u16) {
        w16(&mut self.raw, 0, v)
    }
    pub fn ftype(&self) -> u16 {
        self.mode() & S_IFMT
    }
    pub fn is_dir(&self) -> bool {
        self.ftype() == S_IFDIR
    }
    pub fn is_reg(&self) -> bool {
        self.ftype() == S_IFREG
    }
    pub fn size(&self) -> u64 {
        r32(&self.raw, 0x4) as u64 | ((r32(&self.raw, 0x6C) as u64) << 32)
    }
    pub fn set_size(&mut self, v: u64) {
        w32(&mut self.raw, 0x4, v as u32);
        w32(&mut self.raw, 0x6C, (v >> 32) as u32);
    }
    pub fn links(&self) -> u16 {
        r16(&self.raw, 0x1A)
    }
    pub fn set_links(&mut self, v: u16) {
        w16(&mut self.raw, 0x1A, v)
    }
    pub fn dtime(&self) -> u32 {
        r32(&self.raw, 0x14)
    }
    pub fn set_dtime(&mut self, v: u32) {
        w32(&mut self.raw, 0x14, v)
    }
    pub fn flags(&self) -> u32 {
        r32(&self.raw, 0x20)
    }
    pub fn set_flags(&mut self, v: u32) {
        w32(&mut self.raw, 0x20, v)
    }
    pub fn generation(&self) -> u32 {
        r32(&self.raw, 0x64)
    }
    /// Raw i_blocks value (48 bit).
    pub fn iblocks_raw(&self) -> u64 {
        r32(&self.raw, 0x1C) as u64 | ((r16(&self.raw, 0x74) as u64) << 32)
    }
    pub fn set_iblocks_raw(&mut self, v: u64) {
        w32(&mut self.raw, 0x1C, v as u32);
        w16(&mut self.raw, 0x74, (v >> 32) as u16);
    }
    pub fn file_acl(&self) -> u64 {
        r32(&self.raw, 0x68) as u64 | ((r16(&self.raw, 0x76) as u64) << 32)
    }
    pub fn set_file_acl(&mut self, v: u64) {
        w32(&mut self.raw, 0x68, v as u32);
        w16(&mut self.raw, 0x76, (v >> 32) as u16);
    }
    pub fn i_block(&self) -> &[u8] {
        &self.raw[0x28..0x28 + 60]
    }
    pub fn i_block_mut(&mut self) -> &mut [u8] {
        &mut self.raw[0x28..0x28 + 60]
    }
    pub fn extra_isize(&self) -> u16 {
        if self.raw.len() > 128 {
            r16(&self.raw, 0x80)
        } else {
            0
        }
    }
    /// Does this inode own data blocks through i_block at all?
    /// (Device nodes, FIFOs, sockets, fast symlinks and inline-data inodes don't.)
    pub fn has_block_map(&self) -> bool {
        if self.flags() & IFL_INLINE_DATA != 0 {
            return false;
        }
        match self.ftype() {
            S_IFREG | S_IFDIR => true,
            S_IFLNK => self.flags() & IFL_EXTENTS != 0 || self.size() >= 60,
            0 => false,
            _ => false,
        }
    }
}

impl<'a> Fs<'a> {
    /// Open the filesystem using the primary superblock.
    pub fn open(dev: &'a mut dyn BlockDev) -> Result<Fs<'a>> {
        let mut sb = vec![0u8; 1024];
        dev.read_at(1024, &mut sb).context("reading superblock")?;
        Self::from_sb(dev, sb, None)
    }

    /// Open using the first backup superblock (group 1), like `e2fsck -b`.
    pub fn open_backup(dev: &'a mut dyn BlockDev) -> Result<Fs<'a>> {
        for log in 0..7u32 {
            let bs = 1024u64 << log;
            let fdb = if bs == 1024 { 1 } else { 0 };
            let blk = fdb + 8 * bs; // standard blocks-per-group = 8 * blocksize
            let mut sb = vec![0u8; 1024];
            if dev.read_at(blk * bs, &mut sb).is_err() {
                continue;
            }
            if r16(&sb, 0x38) == SB_MAGIC && r32(&sb, 0x18) == log {
                return Self::from_sb(dev, sb, Some(blk));
            }
        }
        bail!("no usable backup superblock found")
    }

    fn from_sb(dev: &'a mut dyn BlockDev, sb: Vec<u8>, backup_blk: Option<u64>) -> Result<Fs<'a>> {
        if r16(&sb, 0x38) != SB_MAGIC {
            bail!("not an ext2/3/4 filesystem (bad superblock magic)");
        }
        let log = r32(&sb, 0x18);
        if log > 6 {
            bail!("unsupported block size");
        }
        let bs = 1024u64 << log;
        let rev = r32(&sb, 0x4C);
        let isize = if rev == 0 {
            128
        } else {
            r16(&sb, 0x58) as usize
        };
        let incompat = r32(&sb, 0x60);
        let desc_size = if incompat & INCOMPAT_64BIT != 0 {
            let d = r16(&sb, 0xFE) as usize;
            if d < 32 { 32 } else { d }
        } else {
            32
        };
        let bpg = r32(&sb, 0x20) as u64;
        let ipg = r32(&sb, 0x28) as u64;
        let fdb = r32(&sb, 0x14) as u64;
        if bpg == 0 || ipg == 0 || !(128..=bs as usize).contains(&isize) || !isize.is_power_of_two()
        {
            bail!("corrupt superblock geometry");
        }
        let mut fs = Fs {
            dev,
            sb,
            bs,
            fdb,
            bpg,
            ipg,
            isize,
            desc_size,
            ngroups: 0,
            gd: Vec::new(),
            csum_seed: 0,
            warnings: Vec::new(),
        };
        let blocks = fs.blocks_count();
        if blocks <= fdb {
            bail!("corrupt superblock: block count");
        }
        fs.ngroups = (blocks - fdb).div_ceil(bpg);
        if fs.ngroups * ipg != fs.sb_u32(0x0) as u64 {
            bail!("corrupt superblock: inode count does not match group count");
        }
        fs.csum_seed = if fs.has_incompat(INCOMPAT_CSUM_SEED) {
            fs.sb_u32(0x270)
        } else {
            crc32c(!0, &fs.sb[0x68..0x78])
        };
        if fs.has_ro(RO_COMPAT_METADATA_CSUM) && backup_blk.is_none() {
            let want = crc32c(!0, &fs.sb[..0x3FC]);
            if want != fs.sb_u32(0x3FC) {
                bail!("superblock checksum mismatch");
            }
        }
        if fs.has_incompat(INCOMPAT_META_BG) {
            bail!("the meta_bg feature is not supported");
        }
        // Group descriptor table: right after the superblock of the group it lives in.
        let gdt_start = match backup_blk {
            Some(b) => b + 1,
            None => fs.fdb + 1,
        };
        let total = fs.ngroups as usize * desc_size;
        let nblk = total.div_ceil(bs as usize);
        let mut buf = vec![0u8; nblk * bs as usize];
        fs.dev
            .read_at(gdt_start * bs, &mut buf)
            .context("reading group descriptors")?;
        for g in 0..fs.ngroups as usize {
            fs.gd.push(buf[g * desc_size..(g + 1) * desc_size].to_vec());
        }
        if backup_blk.is_some() {
            // Backups don't carry live free counts; they'll be recomputed.
            let g0 = fs.gd_block_bitmap(0);
            if g0 == 0 {
                bail!("backup group descriptors are unusable");
            }
        }
        Ok(fs)
    }

    // ----------------------------------------------------------- superblock
    pub fn sb_u16(&self, o: usize) -> u16 {
        r16(&self.sb, o)
    }
    pub fn sb_u32(&self, o: usize) -> u32 {
        r32(&self.sb, o)
    }
    pub fn set_sb_u16(&mut self, o: usize, v: u16) {
        w16(&mut self.sb, o, v)
    }
    pub fn set_sb_u32(&mut self, o: usize, v: u32) {
        w32(&mut self.sb, o, v)
    }
    pub fn compat(&self) -> u32 {
        self.sb_u32(0x5C)
    }
    pub fn incompat(&self) -> u32 {
        self.sb_u32(0x60)
    }
    pub fn ro_compat(&self) -> u32 {
        self.sb_u32(0x64)
    }
    pub fn has_compat(&self, f: u32) -> bool {
        self.compat() & f != 0
    }
    pub fn has_incompat(&self, f: u32) -> bool {
        self.incompat() & f != 0
    }
    pub fn has_ro(&self, f: u32) -> bool {
        self.ro_compat() & f != 0
    }
    pub fn is64(&self) -> bool {
        self.has_incompat(INCOMPAT_64BIT)
    }
    pub fn metadata_csum(&self) -> bool {
        self.has_ro(RO_COMPAT_METADATA_CSUM)
    }
    pub fn gdt_csum(&self) -> bool {
        self.has_ro(RO_COMPAT_GDT_CSUM) || self.metadata_csum()
    }
    pub fn blocks_count(&self) -> u64 {
        let lo = self.sb_u32(0x4) as u64;
        if self.is64() {
            lo | ((self.sb_u32(0x150) as u64) << 32)
        } else {
            lo
        }
    }
    pub fn set_blocks_count(&mut self, v: u64) {
        self.set_sb_u32(0x4, v as u32);
        if self.is64() {
            self.set_sb_u32(0x150, (v >> 32) as u32);
        }
    }
    pub fn r_blocks_count(&self) -> u64 {
        let lo = self.sb_u32(0x8) as u64;
        if self.is64() {
            lo | ((self.sb_u32(0x154) as u64) << 32)
        } else {
            lo
        }
    }
    pub fn set_r_blocks_count(&mut self, v: u64) {
        self.set_sb_u32(0x8, v as u32);
        if self.is64() {
            self.set_sb_u32(0x154, (v >> 32) as u32);
        }
    }
    pub fn free_blocks_count(&self) -> u64 {
        let lo = self.sb_u32(0xC) as u64;
        if self.is64() {
            lo | ((self.sb_u32(0x158) as u64) << 32)
        } else {
            lo
        }
    }
    pub fn set_free_blocks_count(&mut self, v: u64) {
        self.set_sb_u32(0xC, v as u32);
        if self.is64() {
            self.set_sb_u32(0x158, (v >> 32) as u32);
        }
    }
    pub fn first_ino(&self) -> u32 {
        if self.sb_u32(0x4C) == 0 {
            11
        } else {
            self.sb_u32(0x54)
        }
    }
    pub fn inodes_count(&self) -> u32 {
        self.sb_u32(0x0)
    }
    pub fn reserved_gdt(&self) -> u64 {
        if self.has_compat(COMPAT_RESIZE_INODE) {
            self.sb_u16(0xCE) as u64
        } else {
            0
        }
    }
    pub fn desc_per_block(&self) -> u64 {
        self.bs / self.desc_size as u64
    }
    pub fn desc_blocks_for(&self, groups: u64) -> u64 {
        groups.div_ceil(self.desc_per_block())
    }
    pub fn desc_blocks(&self) -> u64 {
        self.desc_blocks_for(self.ngroups)
    }
    /// Inode table blocks per group.
    pub fn itable_blocks(&self) -> u64 {
        (self.ipg * self.isize as u64).div_ceil(self.bs)
    }
    pub fn hash_seed(&self) -> [u32; 4] {
        [
            self.sb_u32(0xEC),
            self.sb_u32(0xF0),
            self.sb_u32(0xF4),
            self.sb_u32(0xF8),
        ]
    }

    // ---------------------------------------------------------------- groups
    pub fn group_first_block(&self, g: u64) -> u64 {
        self.fdb + g * self.bpg
    }
    pub fn group_of_block(&self, b: u64) -> u64 {
        (b - self.fdb) / self.bpg
    }
    /// Number of blocks in group `g` given total block count `blocks`.
    pub fn group_len(&self, g: u64, blocks: u64) -> u64 {
        let s = self.group_first_block(g);
        (blocks - s).min(self.bpg)
    }
    pub fn has_super(&self, g: u64) -> bool {
        if g == 0 {
            return true;
        }
        if self.has_compat(COMPAT_SPARSE_SUPER2) {
            return g == self.sb_u32(0x24C) as u64 || g == self.sb_u32(0x250) as u64;
        }
        if !self.has_ro(RO_COMPAT_SPARSE_SUPER) {
            return true;
        }
        if g == 1 {
            return true;
        }
        for base in [3u64, 5, 7] {
            let mut p = base;
            while p < g {
                p *= base;
            }
            if p == g {
                return true;
            }
        }
        false
    }
    /// Blocks taken at the start of group `g` by superblock + GDT + reserved GDT,
    /// for a filesystem with `groups` groups and `reserved` reserved GDT blocks.
    pub fn backup_region(&self, g: u64, groups: u64, reserved: u64) -> u64 {
        if !self.has_super(g) {
            return 0;
        }
        // For 1k blocks with fdb=1 the superblock occupies block 1 (group start).
        // For larger blocks group 0's superblock lives inside block 0.
        1 + self.desc_blocks_for(groups) + reserved
    }

    pub fn gd_u16(&self, g: u64, o: usize) -> u16 {
        r16(&self.gd[g as usize], o)
    }
    pub fn gd_u32(&self, g: u64, o: usize) -> u32 {
        r32(&self.gd[g as usize], o)
    }
    fn gd_lohi32(&self, g: u64, lo: usize, hi: usize) -> u64 {
        let l = self.gd_u32(g, lo) as u64;
        if self.desc_size >= 64 {
            l | ((self.gd_u32(g, hi) as u64) << 32)
        } else {
            l
        }
    }
    fn set_gd_lohi32(&mut self, g: u64, lo: usize, hi: usize, v: u64) {
        let ds = self.desc_size;
        let d = &mut self.gd[g as usize];
        w32(d, lo, v as u32);
        if ds >= 64 {
            w32(d, hi, (v >> 32) as u32);
        }
    }
    fn gd_lohi16(&self, g: u64, lo: usize, hi: usize) -> u64 {
        let l = self.gd_u16(g, lo) as u64;
        if self.desc_size >= 64 {
            l | ((self.gd_u16(g, hi) as u64) << 16)
        } else {
            l
        }
    }
    fn set_gd_lohi16(&mut self, g: u64, lo: usize, hi: usize, v: u64) {
        let ds = self.desc_size;
        let d = &mut self.gd[g as usize];
        w16(d, lo, v as u16);
        if ds >= 64 {
            w16(d, hi, (v >> 16) as u16);
        }
    }
    pub fn gd_block_bitmap(&self, g: u64) -> u64 {
        self.gd_lohi32(g, 0x0, 0x20)
    }
    pub fn set_gd_block_bitmap(&mut self, g: u64, v: u64) {
        self.set_gd_lohi32(g, 0x0, 0x20, v)
    }
    pub fn gd_inode_bitmap(&self, g: u64) -> u64 {
        self.gd_lohi32(g, 0x4, 0x24)
    }
    pub fn set_gd_inode_bitmap(&mut self, g: u64, v: u64) {
        self.set_gd_lohi32(g, 0x4, 0x24, v)
    }
    pub fn gd_inode_table(&self, g: u64) -> u64 {
        self.gd_lohi32(g, 0x8, 0x28)
    }
    pub fn set_gd_inode_table(&mut self, g: u64, v: u64) {
        self.set_gd_lohi32(g, 0x8, 0x28, v)
    }
    pub fn gd_free_blocks(&self, g: u64) -> u64 {
        self.gd_lohi16(g, 0xC, 0x2C)
    }
    pub fn set_gd_free_blocks(&mut self, g: u64, v: u64) {
        self.set_gd_lohi16(g, 0xC, 0x2C, v)
    }
    pub fn gd_free_inodes(&self, g: u64) -> u64 {
        self.gd_lohi16(g, 0xE, 0x2E)
    }
    pub fn set_gd_free_inodes(&mut self, g: u64, v: u64) {
        self.set_gd_lohi16(g, 0xE, 0x2E, v)
    }
    pub fn gd_used_dirs(&self, g: u64) -> u64 {
        self.gd_lohi16(g, 0x10, 0x30)
    }
    pub fn set_gd_used_dirs(&mut self, g: u64, v: u64) {
        self.set_gd_lohi16(g, 0x10, 0x30, v)
    }
    pub fn gd_flags(&self, g: u64) -> u16 {
        self.gd_u16(g, 0x12)
    }
    pub fn set_gd_flags(&mut self, g: u64, v: u16) {
        w16(&mut self.gd[g as usize], 0x12, v)
    }
    pub fn gd_itable_unused(&self, g: u64) -> u64 {
        if !self.gdt_csum() {
            return 0;
        }
        self.gd_lohi16(g, 0x1C, 0x32)
    }
    pub fn set_gd_itable_unused(&mut self, g: u64, v: u64) {
        if self.gdt_csum() {
            self.set_gd_lohi16(g, 0x1C, 0x32, v)
        }
    }

    pub fn gd_checksum(&self, g: u64, d: &[u8]) -> u16 {
        if self.metadata_csum() {
            let mut tmp = d.to_vec();
            w16(&mut tmp, 0x1E, 0);
            let c = crc32c(self.csum_seed, &(g as u32).to_le_bytes());
            let c = crc32c(c, &tmp);
            (c & 0xFFFF) as u16
        } else if self.has_ro(RO_COMPAT_GDT_CSUM) {
            let mut c = crc16(0xFFFF, &self.sb[0x68..0x78]);
            c = crc16(c, &(g as u32).to_le_bytes());
            c = crc16(c, &d[..0x1E]);
            if d.len() > 0x20 {
                c = crc16(c, &d[0x20..]);
            }
            c
        } else {
            0
        }
    }
    pub fn gd_csum_ok(&self, g: u64) -> bool {
        if !self.gdt_csum() {
            return true;
        }
        let d = &self.gd[g as usize];
        self.gd_checksum(g, d) == r16(d, 0x1E)
    }
    pub fn update_gd_csum(&mut self, g: u64) {
        if self.gdt_csum() {
            let c = self.gd_checksum(g, &self.gd[g as usize].clone());
            w16(&mut self.gd[g as usize], 0x1E, c);
        }
    }

    pub fn set_bitmap_csums(&mut self, g: u64, bbitmap: Option<&[u8]>, ibitmap: Option<&[u8]>) {
        if !self.metadata_csum() {
            return;
        }
        let ds = self.desc_size;
        if let Some(b) = bbitmap {
            let c = crc32c(self.csum_seed, &b[..(self.bpg / 8) as usize]);
            let d = &mut self.gd[g as usize];
            w16(d, 0x18, c as u16);
            if ds >= 0x3C {
                w16(d, 0x38, (c >> 16) as u16);
            }
        }
        if let Some(b) = ibitmap {
            let c = crc32c(self.csum_seed, &b[..(self.ipg / 8) as usize]);
            let d = &mut self.gd[g as usize];
            w16(d, 0x1A, c as u16);
            if ds >= 0x3C {
                w16(d, 0x3A, (c >> 16) as u16);
            }
        }
    }

    // ---------------------------------------------------------------- blocks
    pub fn read_block(&mut self, b: u64) -> Result<Vec<u8>> {
        let mut v = vec![0u8; self.bs as usize];
        self.dev
            .read_at(b * self.bs, &mut v)
            .with_context(|| format!("reading block {b}"))?;
        Ok(v)
    }
    pub fn read_blocks(&mut self, b: u64, n: u64) -> Result<Vec<u8>> {
        let mut v = vec![0u8; (n * self.bs) as usize];
        self.dev
            .read_at(b * self.bs, &mut v)
            .with_context(|| format!("reading blocks {b}+{n}"))?;
        Ok(v)
    }
    pub fn write_block(&mut self, b: u64, data: &[u8]) -> Result<()> {
        debug_assert_eq!(data.len() % self.bs as usize, 0);
        self.dev
            .write_at(b * self.bs, data)
            .with_context(|| format!("writing block {b}"))
    }
    pub fn zero_blocks(&mut self, b: u64, n: u64) -> Result<()> {
        let chunk = 256u64;
        let z = vec![0u8; (chunk.min(n) * self.bs) as usize];
        let mut done = 0;
        while done < n {
            let k = chunk.min(n - done);
            self.write_block(b + done, &z[..(k * self.bs) as usize])?;
            done += k;
        }
        Ok(())
    }
    /// Copy `n` blocks from `src` to `dst` (non-overlapping).
    pub fn copy_blocks(&mut self, src: u64, dst: u64, n: u64) -> Result<()> {
        let chunk = 1024u64.max(1);
        let mut done = 0;
        while done < n {
            let k = chunk.min(n - done);
            let buf = self.read_blocks(src + done, k)?;
            self.write_block(dst + done, &buf)?;
            done += k;
        }
        Ok(())
    }

    // ---------------------------------------------------------------- inodes
    pub fn inode_offset(&self, ino: u32) -> u64 {
        let g = (ino as u64 - 1) / self.ipg;
        let idx = (ino as u64 - 1) % self.ipg;
        self.gd_inode_table(g) * self.bs + idx * self.isize as u64
    }
    pub fn read_inode(&mut self, ino: u32) -> Result<Inode> {
        if ino == 0 || ino > self.inodes_count() {
            bail!("inode number {ino} out of range");
        }
        let mut raw = vec![0u8; self.isize];
        let off = self.inode_offset(ino);
        self.dev
            .read_at(off, &mut raw)
            .with_context(|| format!("reading inode {ino}"))?;
        Ok(Inode { raw })
    }
    pub fn inode_csum_ok(&self, ino: u32, inode: &Inode) -> bool {
        if !self.metadata_csum() {
            return true;
        }
        let (lo, hi) = self.inode_checksum(ino, inode);
        let has_hi = self.isize > 128 && inode.extra_isize() >= 4;
        r16(&inode.raw, 0x7C) == lo && (!has_hi || r16(&inode.raw, 0x82) == hi)
    }
    fn inode_checksum(&self, ino: u32, inode: &Inode) -> (u16, u16) {
        let mut tmp = inode.raw.clone();
        w16(&mut tmp, 0x7C, 0);
        let has_hi = self.isize > 128 && inode.extra_isize() >= 4;
        if has_hi {
            w16(&mut tmp, 0x82, 0);
        }
        let c = self.inode_seed(ino, inode.generation());
        let c = crc32c(c, &tmp);
        if has_hi {
            (c as u16, (c >> 16) as u16)
        } else {
            (c as u16, 0)
        }
    }
    /// Per-inode checksum seed (used by extent, directory, xattr-in-inode checksums).
    pub fn inode_seed(&self, ino: u32, generation: u32) -> u32 {
        let c = crc32c(self.csum_seed, &ino.to_le_bytes());
        crc32c(c, &generation.to_le_bytes())
    }
    pub fn write_inode(&mut self, ino: u32, inode: &mut Inode) -> Result<()> {
        if self.metadata_csum() {
            let (lo, hi) = self.inode_checksum(ino, inode);
            w16(&mut inode.raw, 0x7C, lo);
            if self.isize > 128 && inode.extra_isize() >= 4 {
                w16(&mut inode.raw, 0x82, hi);
            }
        }
        let off = self.inode_offset(ino);
        self.dev
            .write_at(off, &inode.raw)
            .with_context(|| format!("writing inode {ino}"))
    }

    /// i_blocks unit for this inode: 512-byte sectors, or fs blocks for HUGE_FILE inodes.
    pub fn iblocks_per_block(&self, inode: &Inode) -> u64 {
        if self.has_ro(RO_COMPAT_HUGE_FILE) && inode.flags() & IFL_HUGE_FILE != 0 {
            1
        } else {
            self.bs / 512
        }
    }
    pub fn add_iblocks(&self, inode: &mut Inode, delta_blocks: i64) {
        let per = self.iblocks_per_block(inode) as i64;
        let v = inode.iblocks_raw() as i64 + delta_blocks * per;
        inode.set_iblocks_raw(v.max(0) as u64);
    }

    // ---------------------------------------------------------------- write-out
    pub fn update_sb_csum(&mut self) {
        if self.metadata_csum() {
            let c = crc32c(!0, &self.sb[..0x3FC]);
            self.set_sb_u32(0x3FC, c);
        }
    }

    /// Write primary superblock + group descriptor table, and the backups in
    /// every group that carries one.
    pub fn write_all_meta(&mut self) -> Result<()> {
        for g in 0..self.ngroups {
            self.update_gd_csum(g);
        }
        let mut gdt = vec![0u8; (self.desc_blocks() * self.bs) as usize];
        for (g, d) in self.gd.iter().enumerate() {
            gdt[g * self.desc_size..(g + 1) * self.desc_size].copy_from_slice(d);
        }
        for g in 0..self.ngroups {
            if !self.has_super(g) {
                continue;
            }
            let mut sb = self.sb.clone();
            w16(&mut sb, 0x5A, g as u16);
            if self.metadata_csum() {
                let c = crc32c(!0, &sb[..0x3FC]);
                w32(&mut sb, 0x3FC, c);
            }
            let start = self.group_first_block(g);
            if g == 0 {
                self.dev.write_at(1024, &sb)?;
            } else {
                let mut blk = vec![0u8; self.bs as usize];
                blk[..1024].copy_from_slice(&sb);
                // For 1k blocks the backup superblock fills the whole block anyway.
                self.dev.write_at(start * self.bs, &blk[..1024.max(0)])?;
            }
            self.dev.write_at((start + 1) * self.bs, &gdt)?;
        }
        self.dev.flush()?;
        Ok(())
    }

    pub fn now() -> u32 {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as u32)
            .unwrap_or(0)
    }

    pub fn check_supported(&self, for_write: bool) -> Result<()> {
        let bad_inc = INCOMPAT_COMPRESSION | INCOMPAT_JOURNAL_DEV | INCOMPAT_DIRDATA | INCOMPAT_MMP;
        if self.incompat() & bad_inc != 0 {
            return Err(anyhow!(
                "unsupported filesystem features (incompat {:#x})",
                self.incompat() & bad_inc
            ));
        }
        if for_write {
            if self.has_ro(RO_COMPAT_BIGALLOC) {
                bail!("bigalloc filesystems are not supported");
            }
            if self.has_ro(RO_COMPAT_HAS_SNAPSHOT) || self.has_ro(RO_COMPAT_SHARED_BLOCKS) {
                bail!("snapshot / shared-block filesystems are not supported");
            }
            if self.has_incompat(INCOMPAT_INLINE_DATA) {
                bail!("the inline_data feature is not supported");
            }
            if self.has_incompat(INCOMPAT_EA_INODE) {
                bail!("the ea_inode feature is not supported");
            }
            if self.has_compat(COMPAT_SPARSE_SUPER2) {
                bail!("the sparse_super2 feature is not supported");
            }
        }
        Ok(())
    }
}
