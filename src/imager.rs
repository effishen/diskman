// SPDX-License-Identifier: GPL-3.0-or-later
//! Disk imaging: read a disk to an image, write an image to a disk, verify,
//! and hash (Win32 Disk Imager / DiskImager feature set).

use crate::compress::Compression;
use crate::disk::{AlignedBuf, Disk, DiskInfo};
use crate::ext4::{BlockDev, Reporter};
use crate::imgfmt::{OpenedImage, open_image};
use crate::part;
use crate::report::human;
use anyhow::{Context, Result, bail};
use md5::Digest;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Read, Write};
use std::path::Path;
use std::sync::atomic::Ordering;

const CHUNK: usize = 4 << 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HashKind {
    Md5,
    Sha1,
    Sha256,
}

impl HashKind {
    pub fn name(self) -> &'static str {
        match self {
            HashKind::Md5 => "MD5",
            HashKind::Sha1 => "SHA-1",
            HashKind::Sha256 => "SHA-256",
        }
    }
    pub fn parse(s: &str) -> Option<HashKind> {
        match s.to_ascii_lowercase().replace('-', "").as_str() {
            "md5" => Some(HashKind::Md5),
            "sha1" => Some(HashKind::Sha1),
            "sha256" => Some(HashKind::Sha256),
            _ => None,
        }
    }
}

#[derive(Default)]
pub struct Hashers {
    md5: Option<md5::Md5>,
    sha1: Option<sha1::Sha1>,
    sha256: Option<sha2::Sha256>,
}

impl Hashers {
    pub fn new(kinds: &[HashKind]) -> Self {
        Hashers {
            md5: kinds.contains(&HashKind::Md5).then(md5::Md5::new),
            sha1: kinds.contains(&HashKind::Sha1).then(sha1::Sha1::new),
            sha256: kinds.contains(&HashKind::Sha256).then(sha2::Sha256::new),
        }
    }
    pub fn is_empty(&self) -> bool {
        self.md5.is_none() && self.sha1.is_none() && self.sha256.is_none()
    }
    pub fn update(&mut self, d: &[u8]) {
        if let Some(h) = &mut self.md5 {
            h.update(d);
        }
        if let Some(h) = &mut self.sha1 {
            h.update(d);
        }
        if let Some(h) = &mut self.sha256 {
            h.update(d);
        }
    }
    pub fn finish(self) -> Vec<(&'static str, String)> {
        let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02x}")).collect::<String>();
        let mut v = Vec::new();
        if let Some(h) = self.md5 {
            v.push(("MD5", hex(&h.finalize())));
        }
        if let Some(h) = self.sha1 {
            v.push(("SHA-1", hex(&h.finalize())));
        }
        if let Some(h) = self.sha256 {
            v.push(("SHA-256", hex(&h.finalize())));
        }
        v
    }
}

/// Lets the partition-table code read a disk through sector-aligned I/O.
struct DiskDev<'a>(&'a mut Disk);
impl BlockDev for DiskDev<'_> {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        let sec = self.0.sector().max(512);
        let start = off / sec * sec;
        let end = (off + buf.len() as u64).div_ceil(sec) * sec;
        let mut a = AlignedBuf::new((end - start) as usize);
        self.0
            .read_at(start, a.as_mut_slice())
            .map_err(|e| std::io::Error::other(format!("{e:#}")))?;
        let s = (off - start) as usize;
        buf.copy_from_slice(&a.as_slice()[s..s + buf.len()]);
        Ok(())
    }
    fn write_at(&mut self, _off: u64, _buf: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("read-only"))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ReadOptions {
    /// Read only up to the end of the last partition.
    pub allocated_only: bool,
    pub compression: Compression,
    pub hashes: Vec<HashKind>,
    /// Re-read the disk afterwards and compare with the image.
    pub verify: bool,
}

/// Save a disk as a raw image (optionally compressed on the fly).
pub fn read_disk(
    info: &DiskInfo,
    out_path: &Path,
    opts: &ReadOptions,
    log: &dyn Reporter,
) -> Result<Vec<(&'static str, String)>> {
    let mut disk = Disk::open(info, false, log)?;
    let mut len = disk.size();
    let mut gpt_table = None;
    if opts.allocated_only {
        match part::read_table(&mut DiskDev(&mut disk), len) {
            Ok(t) if !t.parts.is_empty() => {
                let want = t.required_len().div_ceil(disk.sector()) * disk.sector();
                if want < len {
                    log.info(&format!(
                        "Reading only the allocated partitions: {} of {}",
                        human(want),
                        human(len)
                    ));
                    len = want;
                    if t.gpt {
                        gpt_table = Some(t);
                    }
                }
            }
            _ => log.info("No partition table found; reading the whole disk"),
        }
    }
    log.info(&format!(
        "Reading {} from {} to {}",
        human(len),
        info.label(),
        out_path.display()
    ));
    let out = File::create(out_path).with_context(|| format!("creating {}", out_path.display()))?;
    let mut writer: Box<dyn Write> = match opts.compression {
        Compression::None => Box::new(BufWriter::with_capacity(CHUNK, out)),
        Compression::Gzip => Box::new(flate2::write::GzEncoder::new(
            BufWriter::new(out),
            flate2::Compression::new(6),
        )),
        Compression::Xz => {
            let threads = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(2) as u32;
            let st = liblzma::stream::MtStreamBuilder::new()
                .threads(threads)
                .preset(6)
                .check(liblzma::stream::Check::Crc64)
                .encoder()?;
            Box::new(liblzma::write::XzEncoder::new_stream(
                BufWriter::new(out),
                st,
            ))
        }
    };
    let mut hs = Hashers::new(&opts.hashes);
    let mut buf = AlignedBuf::new(CHUNK);
    let mut off = 0u64;
    while off < len {
        if log.cancelled() {
            bail!("cancelled");
        }
        let n = (CHUNK as u64).min(len - off) as usize;
        let b = &mut buf.as_mut_slice()[..n];
        disk.read_at(off, b)?;
        hs.update(b);
        writer.write_all(b)?;
        off += n as u64;
        log.progress(off, len);
    }
    writer.flush()?;
    drop(writer);
    if let Some(t) = gpt_table {
        if opts.compression == Compression::None {
            let mut f = OpenOptions::new().read(true).write(true).open(out_path)?;
            t.write_gpt_backup(&mut f, len)?;
            log.info("Wrote a GPT backup header at the end of the image");
        }
    }
    let hashes = hs.finish();
    for (k, v) in &hashes {
        log.info(&format!("{k}: {v}"));
    }
    if opts.verify && opts.compression == Compression::None {
        verify_against(out_path, &mut disk, log)?;
    }
    log.info(&format!(
        "Done: {} written to {}",
        human(len),
        out_path.display()
    ));
    Ok(hashes)
}

#[derive(Clone, Debug, Default)]
pub struct WriteOptions {
    pub verify: bool,
    pub hashes: Vec<HashKind>,
    pub eject: bool,
}

/// Fill `buf` as far as possible from a reader; returns bytes read.
fn fill(r: &mut dyn Read, buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        let k = r.read(&mut buf[n..])?;
        if k == 0 {
            break;
        }
        n += k;
    }
    Ok(n)
}

fn progress_of(img: &OpenedImage, written: u64) -> (u64, u64) {
    match img.size {
        Some(s) => (written, s.max(1)),
        None => (img.consumed.load(Ordering::Relaxed), img.file_len.max(1)),
    }
}

/// Write an image (any supported format) to a disk.
pub fn write_image(
    image: &Path,
    info: &DiskInfo,
    opts: &WriteOptions,
    log: &dyn Reporter,
) -> Result<Vec<(&'static str, String)>> {
    let mut img = open_image(image)?;
    log.info(&format!("Image: {} ({})", image.display(), img.format));
    if let Some(s) = img.size {
        log.info(&format!("Image size: {}", human(s)));
        if s > info.size {
            log.info(&format!(
                "WARNING: the image is {} larger than the disk; this only works if the extra part is empty",
                human(s - info.size)
            ));
        }
    }
    log.stage("Preparing the disk");
    log.info(&format!("Writing to {}", info.label()));
    let mut disk = Disk::open(info, true, log)?;
    log.stage("Writing");
    let sec = disk.sector().max(512) as usize;
    let mut hs = Hashers::new(&opts.hashes);
    let mut buf = AlignedBuf::new(CHUNK);
    let mut off = 0u64;
    let dsize = disk.size();
    loop {
        if log.cancelled() {
            bail!("cancelled - the disk now holds a partial image");
        }
        let n = fill(&mut *img.reader, buf.as_mut_slice())?;
        if n == 0 {
            break;
        }
        hs.update(&buf.as_slice()[..n]);
        let padded = n.div_ceil(sec) * sec;
        buf.as_mut_slice()[n..padded].fill(0);
        if off + padded as u64 > dsize {
            // Anything beyond the end of the disk must be zeros.
            let fit = dsize.saturating_sub(off) as usize;
            if buf.as_slice()[fit..n].iter().any(|&b| b != 0) {
                bail!(
                    "the image is larger than the disk and the part that does not fit contains data"
                );
            }
            if fit > 0 {
                disk.write_at(off, &buf.as_slice()[..fit])?;
            }
            off += n as u64;
            // keep consuming to make sure the rest is empty
            continue;
        }
        disk.write_at(off, &buf.as_slice()[..padded])?;
        off += n as u64;
        let (d, t) = progress_of(&img, off);
        log.progress(d, t);
    }
    disk.finish()?;
    log.info(&format!("Wrote {} to the disk", human(off.min(dsize))));
    let hashes = hs.finish();
    for (k, v) in &hashes {
        log.info(&format!("{k} of image data: {v}"));
    }
    if opts.verify {
        verify_against(image, &mut disk, log)?;
    }
    if opts.eject {
        log.stage("Ejecting");
        match disk.eject() {
            Ok(()) => log.info("Disk ejected - it is safe to remove it"),
            Err(e) => log.info(&format!("Could not eject: {e:#}")),
        }
    }
    Ok(hashes)
}

/// Compare an image with what is on a disk.
pub fn verify_against(image: &Path, disk: &mut Disk, log: &dyn Reporter) -> Result<()> {
    log.stage("Verifying");
    let mut img = open_image(image)?;
    let sec = disk.sector().max(512) as usize;
    let mut a = vec![0u8; CHUNK];
    let mut b = AlignedBuf::new(CHUNK);
    let mut off = 0u64;
    let dsize = disk.size();
    loop {
        if log.cancelled() {
            bail!("cancelled");
        }
        let n = fill(&mut *img.reader, &mut a)?;
        if n == 0 {
            break;
        }
        let avail = dsize.saturating_sub(off).min(n as u64) as usize;
        let rd = avail.div_ceil(sec) * sec;
        if rd > 0 {
            disk.read_at(off, &mut b.as_mut_slice()[..rd])?;
        }
        if let Some(p) = (0..avail).find(|&i| a[i] != b.as_slice()[i]) {
            bail!(
                "VERIFY FAILED: the disk differs from the image at byte offset {}",
                off + p as u64
            );
        }
        if a[avail..n].iter().any(|&x| x != 0) {
            bail!("VERIFY FAILED: the image extends past the end of the disk");
        }
        off += n as u64;
        let (d, t) = progress_of(&img, off);
        log.progress(d, t);
    }
    log.info(&format!(
        "Verify successful: {} match",
        human(off.min(dsize))
    ));
    Ok(())
}

pub fn verify_disk(image: &Path, info: &DiskInfo, log: &dyn Reporter) -> Result<()> {
    let mut disk = Disk::open(info, false, log)?;
    verify_against(image, &mut disk, log)
}

/// Hash an image file's *content* (decompressed / converted) or a disk.
pub fn hash_image(
    image: &Path,
    kinds: &[HashKind],
    log: &dyn Reporter,
) -> Result<Vec<(&'static str, String)>> {
    let mut img = open_image(image)?;
    let mut hs = Hashers::new(kinds);
    let mut buf = vec![0u8; CHUNK];
    let mut off = 0u64;
    loop {
        if log.cancelled() {
            bail!("cancelled");
        }
        let n = fill(&mut *img.reader, &mut buf)?;
        if n == 0 {
            break;
        }
        hs.update(&buf[..n]);
        off += n as u64;
        let (d, t) = progress_of(&img, off);
        log.progress(d, t);
    }
    Ok(hs.finish())
}

pub fn hash_disk(
    info: &DiskInfo,
    kinds: &[HashKind],
    log: &dyn Reporter,
) -> Result<Vec<(&'static str, String)>> {
    let mut disk = Disk::open(info, false, log)?;
    let mut hs = Hashers::new(kinds);
    let mut buf = AlignedBuf::new(CHUNK);
    let len = disk.size();
    let mut off = 0;
    while off < len {
        if log.cancelled() {
            bail!("cancelled");
        }
        let n = (CHUNK as u64).min(len - off) as usize;
        disk.read_at(off, &mut buf.as_mut_slice()[..n])?;
        hs.update(&buf.as_slice()[..n]);
        off += n as u64;
        log.progress(off, len);
    }
    Ok(hs.finish())
}

/// Convert any supported image to a raw .img (zero regions are left sparse).
pub fn convert_to_raw(image: &Path, out: &Path, log: &dyn Reporter) -> Result<u64> {
    let mut img = open_image(image)?;
    log.info(&format!(
        "Converting {} ({}) to raw",
        image.display(),
        img.format
    ));
    let mut f = File::create(out)?;
    let mut buf = vec![0u8; CHUNK];
    let mut off = 0u64;
    loop {
        if log.cancelled() {
            bail!("cancelled");
        }
        let n = fill(&mut *img.reader, &mut buf)?;
        if n == 0 {
            break;
        }
        if buf[..n].iter().any(|&b| b != 0) {
            BlockDev::write_at(&mut f, off, &buf[..n])?;
        }
        off += n as u64;
        let (d, t) = progress_of(&img, off);
        log.progress(d, t);
    }
    f.set_len(off)?;
    log.info(&format!("Wrote {} to {}", human(off), out.display()));
    Ok(off)
}

/// Partition summary of an image file or disk.
pub fn describe_table(dev: &mut dyn BlockDev, len: u64) -> String {
    match part::read_table(dev, len) {
        Ok(t) => {
            let mut s = format!("{} partition table\n", if t.gpt { "GPT" } else { "MBR" });
            for p in &t.parts {
                s += &format!(
                    "  #{:<2} {:>10} start {:>14}  {:?} {}\n",
                    p.number,
                    human(p.size),
                    p.start,
                    p.kind,
                    p.type_desc
                );
            }
            s
        }
        Err(e) => format!("no partition table ({e})\n"),
    }
}

pub fn describe_disk(info: &DiskInfo, log: &dyn Reporter) -> Result<String> {
    let mut d = Disk::open(info, false, log)?;
    let len = d.size();
    Ok(describe_table(&mut DiskDev(&mut d), len))
}
