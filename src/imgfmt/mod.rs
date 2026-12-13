// SPDX-License-Identifier: GPL-3.0-or-later
//! Disk image formats that can be written to a disk: raw, VHD, VHDX, VDI,
//! VMDK, E01 (EnCase), and raw images inside .gz / .xz / .zst / .zip.

pub mod e01;
pub mod stream;
pub mod vdi;
pub mod vhd;
pub mod vhdx;
pub mod vmdk;

use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// A random-access virtual disk.
pub trait VirtualDisk: Send {
    fn size(&self) -> u64;
    /// Read `buf.len()` bytes at `off`; reads past the end return zeros.
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<()>;
}

/// An opened image ready to be streamed to a disk.
pub struct OpenedImage {
    pub reader: Box<dyn Read + Send>,
    /// Size of the disk content, if known up front.
    pub size: Option<u64>,
    pub format: String,
    /// Bytes of the underlying file(s) consumed so far (for progress of
    /// compressed streams) and their total.
    pub consumed: Arc<AtomicU64>,
    pub file_len: u64,
}

/// Wraps a random-access disk as a sequential reader.
pub struct DiskReader {
    disk: Box<dyn VirtualDisk>,
    pos: u64,
    consumed: Arc<AtomicU64>,
}

impl Read for DiskReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let size = self.disk.size();
        if self.pos >= size {
            return Ok(0);
        }
        let n = (buf.len() as u64).min(size - self.pos) as usize;
        self.disk
            .read_at(self.pos, &mut buf[..n])
            .map_err(|e| io::Error::other(format!("{e:#}")))?;
        self.pos += n as u64;
        self.consumed.store(self.pos, Ordering::Relaxed);
        Ok(n)
    }
}

pub struct RawFile {
    f: File,
    len: u64,
}
impl RawFile {
    pub fn open(p: &Path) -> Result<Self> {
        let f = File::open(p)?;
        let len = f.metadata()?.len();
        Ok(RawFile { f, len })
    }
}
impl VirtualDisk for RawFile {
    fn size(&self) -> u64 {
        self.len
    }
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        read_full_at(&mut self.f, off, buf)
    }
}

/// Read at an offset; bytes past EOF are zero-filled.
pub fn read_full_at(f: &mut File, off: u64, buf: &mut [u8]) -> Result<()> {
    f.seek(SeekFrom::Start(off))?;
    let mut done = 0;
    while done < buf.len() {
        let n = f.read(&mut buf[done..])?;
        if n == 0 {
            buf[done..].fill(0);
            break;
        }
        done += n;
    }
    Ok(())
}

pub fn read_exact_at(f: &mut File, off: u64, buf: &mut [u8]) -> Result<()> {
    f.seek(SeekFrom::Start(off))?;
    f.read_exact(buf)
        .with_context(|| format!("reading {} bytes at offset {off}", buf.len()))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Raw,
    Gzip,
    Xz,
    Zstd,
    Zip,
    Bzip2,
    Vhd,
    Vhdx,
    Vdi,
    Vmdk,
    E01,
}

pub fn detect(path: &Path) -> Result<Kind> {
    let mut f = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let len = f.metadata()?.len();
    let mut head = vec![0u8; 512];
    let n = f.read(&mut head)?;
    head.truncate(n);
    let starts = |m: &[u8]| head.len() >= m.len() && &head[..m.len()] == m;
    if starts(&[0x1f, 0x8b]) {
        return Ok(Kind::Gzip);
    }
    if starts(&[0xFD, b'7', b'z', b'X', b'Z', 0]) {
        return Ok(Kind::Xz);
    }
    if starts(&[0x28, 0xB5, 0x2F, 0xFD]) {
        return Ok(Kind::Zstd);
    }
    if starts(b"PK\x03\x04") {
        return Ok(Kind::Zip);
    }
    if starts(b"BZh") && head.len() > 4 && head[3].is_ascii_digit() {
        return Ok(Kind::Bzip2);
    }
    if starts(b"vhdxfile") {
        return Ok(Kind::Vhdx);
    }
    if starts(b"EVF\x09\x0d\x0a\xff\x00") {
        return Ok(Kind::E01);
    }
    if starts(b"KDMV") || starts(b"# Disk DescriptorFile") {
        return Ok(Kind::Vmdk);
    }
    if head.len() >= 0x44
        && u32::from_le_bytes([head[0x40], head[0x41], head[0x42], head[0x43]]) == 0xBEDA_107F
    {
        return Ok(Kind::Vdi);
    }
    if starts(b"conectix") {
        return Ok(Kind::Vhd);
    }
    if len >= 512 {
        let mut tail = [0u8; 512];
        read_exact_at(&mut f, len - 512, &mut tail)?;
        if &tail[..8] == b"conectix" {
            return Ok(Kind::Vhd);
        }
    }
    Ok(Kind::Raw)
}

pub fn kind_name(k: Kind) -> &'static str {
    match k {
        Kind::Raw => "raw image",
        Kind::Gzip => "gzip-compressed raw image",
        Kind::Xz => "xz-compressed raw image",
        Kind::Zstd => "zstd-compressed raw image",
        Kind::Zip => "zip archive",
        Kind::Bzip2 => "bzip2-compressed image",
        Kind::Vhd => "VHD (Virtual PC / Hyper-V)",
        Kind::Vhdx => "VHDX (Hyper-V)",
        Kind::Vdi => "VDI (VirtualBox)",
        Kind::Vmdk => "VMDK (VMware)",
        Kind::E01 => "E01 (EnCase / EWF)",
    }
}

/// Open a random-access disk for formats that support it.
pub fn open_disk(path: &Path) -> Result<Box<dyn VirtualDisk>> {
    Ok(match detect(path)? {
        Kind::Raw => Box::new(RawFile::open(path)?),
        Kind::Vhd => Box::new(vhd::Vhd::open(path)?),
        Kind::Vhdx => Box::new(vhdx::Vhdx::open(path)?),
        Kind::Vdi => Box::new(vdi::Vdi::open(path)?),
        Kind::Vmdk => Box::new(vmdk::Vmdk::open(path)?),
        Kind::E01 => Box::new(e01::E01::open(path)?),
        k => bail!("{} images can only be read sequentially", kind_name(k)),
    })
}

/// Open any supported image for sequential reading.
pub fn open_image(path: &Path) -> Result<OpenedImage> {
    let kind = detect(path)?;
    let file_len = std::fs::metadata(path)?.len();
    let consumed = Arc::new(AtomicU64::new(0));
    match kind {
        Kind::Gzip | Kind::Xz | Kind::Zstd | Kind::Zip | Kind::Bzip2 => {
            let (reader, size) = stream::open(path, kind, consumed.clone())?;
            Ok(OpenedImage {
                reader,
                size,
                format: kind_name(kind).into(),
                consumed,
                file_len,
            })
        }
        _ => {
            let disk = open_disk(path)?;
            let size = disk.size();
            Ok(OpenedImage {
                reader: Box::new(DiskReader {
                    disk,
                    pos: 0,
                    consumed: consumed.clone(),
                }),
                size: Some(size),
                format: kind_name(kind).into(),
                consumed,
                // progress for random-access formats is in virtual bytes
                file_len: size,
            })
        }
    }
}

/// Mixed-endian GUID (as used by VHDX/GPT) from its string form.
pub fn guid(s: &str) -> [u8; 16] {
    let h: Vec<u8> = s
        .chars()
        .filter(|c| *c != '-')
        .collect::<Vec<_>>()
        .chunks(2)
        .map(|c| u8::from_str_radix(&c.iter().collect::<String>(), 16).unwrap())
        .collect();
    let mut g = [0u8; 16];
    g[0..4].copy_from_slice(&[h[3], h[2], h[1], h[0]]);
    g[4..6].copy_from_slice(&[h[5], h[4]]);
    g[6..8].copy_from_slice(&[h[7], h[6]]);
    g[8..16].copy_from_slice(&h[8..16]);
    g
}
