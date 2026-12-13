// SPDX-License-Identifier: GPL-3.0-or-later
//! A small, self-contained ext2/3/4 engine: enough to check, repair the
//! common "unclean shutdown" cases, shrink, add a file and zero free space —
//! everything PiShrink needs from e2fsprogs, without e2fsprogs.

pub mod alloc;
pub mod dir;
pub mod fileops;
pub mod fs;
pub mod hash;
pub mod inode;
pub mod journal;
pub mod raw;
pub mod scan;
pub mod shrink;

use std::io;

/// Byte-addressed random access storage holding one filesystem
/// (offset 0 = start of the partition).
pub trait BlockDev {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()>;
    fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<()>;
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl BlockDev for std::fs::File {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        use std::io::{Read, Seek, SeekFrom};
        self.seek(SeekFrom::Start(off))?;
        self.read_exact(buf)
    }
    fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<()> {
        use std::io::{Seek, SeekFrom, Write};
        self.seek(SeekFrom::Start(off))?;
        self.write_all(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.sync_data()
    }
}

/// A window onto another device starting at `base`.
pub struct OffsetDev<'a, D: BlockDev + ?Sized> {
    pub inner: &'a mut D,
    pub base: u64,
}
impl<D: BlockDev + ?Sized> BlockDev for OffsetDev<'_, D> {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> io::Result<()> {
        self.inner.read_at(self.base + off, buf)
    }
    fn write_at(&mut self, off: u64, buf: &[u8]) -> io::Result<()> {
        self.inner.write_at(self.base + off, buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Progress / log sink used by the long-running filesystem operations.
pub trait Reporter {
    fn info(&self, msg: &str);
    /// Start a new named step of a long operation.
    fn stage(&self, msg: &str) {
        self.info(msg)
    }
    fn verbose(&self, msg: &str) {
        let _ = msg;
    }
    fn progress(&self, done: u64, total: u64) {
        let _ = (done, total);
    }
    fn cancelled(&self) -> bool {
        false
    }
}

pub struct NullReporter;
impl Reporter for NullReporter {
    fn info(&self, _msg: &str) {}
}

// Feature flags --------------------------------------------------------------
pub const COMPAT_HAS_JOURNAL: u32 = 0x4;
pub const COMPAT_RESIZE_INODE: u32 = 0x10;
pub const COMPAT_DIR_INDEX: u32 = 0x20;
pub const COMPAT_SPARSE_SUPER2: u32 = 0x200;
pub const COMPAT_ORPHAN_FILE: u32 = 0x1000;

pub const INCOMPAT_COMPRESSION: u32 = 0x1;
pub const INCOMPAT_FILETYPE: u32 = 0x2;
pub const INCOMPAT_RECOVER: u32 = 0x4;
pub const INCOMPAT_JOURNAL_DEV: u32 = 0x8;
pub const INCOMPAT_META_BG: u32 = 0x10;
pub const INCOMPAT_EXTENTS: u32 = 0x40;
pub const INCOMPAT_64BIT: u32 = 0x80;
pub const INCOMPAT_MMP: u32 = 0x100;
pub const INCOMPAT_FLEX_BG: u32 = 0x200;
pub const INCOMPAT_EA_INODE: u32 = 0x400;
pub const INCOMPAT_DIRDATA: u32 = 0x1000;
pub const INCOMPAT_CSUM_SEED: u32 = 0x2000;
pub const INCOMPAT_LARGEDIR: u32 = 0x4000;
pub const INCOMPAT_INLINE_DATA: u32 = 0x8000;
pub const INCOMPAT_ENCRYPT: u32 = 0x10000;
pub const INCOMPAT_CASEFOLD: u32 = 0x20000;

pub const RO_COMPAT_SPARSE_SUPER: u32 = 0x1;
pub const RO_COMPAT_LARGE_FILE: u32 = 0x2;
pub const RO_COMPAT_HUGE_FILE: u32 = 0x8;
pub const RO_COMPAT_GDT_CSUM: u32 = 0x10;
pub const RO_COMPAT_DIR_NLINK: u32 = 0x20;
pub const RO_COMPAT_EXTRA_ISIZE: u32 = 0x40;
pub const RO_COMPAT_HAS_SNAPSHOT: u32 = 0x80;
pub const RO_COMPAT_QUOTA: u32 = 0x100;
pub const RO_COMPAT_BIGALLOC: u32 = 0x200;
pub const RO_COMPAT_METADATA_CSUM: u32 = 0x400;
pub const RO_COMPAT_SHARED_BLOCKS: u32 = 0x4000;
pub const RO_COMPAT_ORPHAN_PRESENT: u32 = 0x10000;

// Group descriptor flags
pub const BG_INODE_UNINIT: u16 = 0x1;
pub const BG_BLOCK_UNINIT: u16 = 0x2;
pub const BG_INODE_ZEROED: u16 = 0x4;

// Inode flags
pub const IFL_INDEX: u32 = 0x1000;
pub const IFL_HUGE_FILE: u32 = 0x40000;
pub const IFL_EXTENTS: u32 = 0x80000;
pub const IFL_EA_INODE: u32 = 0x200000;
pub const IFL_INLINE_DATA: u32 = 0x1000_0000;

// Special inodes
pub const BAD_INO: u32 = 1;
pub const ROOT_INO: u32 = 2;
pub const RESIZE_INO: u32 = 7;
pub const JOURNAL_INO: u32 = 8;

// Mode bits
pub const S_IFMT: u16 = 0xF000;
pub const S_IFREG: u16 = 0x8000;
pub const S_IFDIR: u16 = 0x4000;
pub const S_IFLNK: u16 = 0xA000;
