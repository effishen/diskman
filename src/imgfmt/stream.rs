// SPDX-License-Identifier: GPL-3.0-or-later
//! Compressed raw images: .gz, .xz, .zst, .bz2, .zip (stored / deflate, zip64).

use super::Kind;
use crate::ext4::raw::{r16, r32, r64};
use anyhow::{Context, Result, bail};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Counts bytes read from the underlying file.
pub struct Counting<R> {
    inner: R,
    n: Arc<AtomicU64>,
}
impl<R: Read> Read for Counting<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let k = self.inner.read(buf)?;
        self.n.fetch_add(k as u64, Ordering::Relaxed);
        Ok(k)
    }
}

pub fn open(
    path: &Path,
    kind: Kind,
    consumed: Arc<AtomicU64>,
) -> Result<(Box<dyn Read + Send>, Option<u64>)> {
    let f = File::open(path)?;
    match kind {
        Kind::Gzip => {
            let r = Counting {
                inner: io::BufReader::with_capacity(1 << 20, f),
                n: consumed,
            };
            Ok((Box::new(flate2::read::MultiGzDecoder::new(r)), None))
        }
        Kind::Xz => {
            let r = Counting {
                inner: io::BufReader::with_capacity(1 << 20, f),
                n: consumed,
            };
            Ok((
                Box::new(liblzma::read::XzDecoder::new_multi_decoder(r)),
                None,
            ))
        }
        Kind::Zstd => {
            let r = Counting {
                inner: io::BufReader::with_capacity(1 << 20, f),
                n: consumed,
            };
            let d = ruzstd::decoding::StreamingDecoder::new(r)
                .map_err(|e| anyhow::anyhow!("zstd: {e}"))?;
            Ok((Box::new(d), None))
        }
        Kind::Bzip2 => {
            bail!("bzip2 images are not supported; decompress it first (e.g. with 7-Zip)")
        }
        Kind::Zip => {
            let (r, size) = open_zip(f, consumed)?;
            Ok((r, Some(size)))
        }
        _ => bail!("not a compressed stream"),
    }
}

struct ZipEntry {
    name: String,
    method: u16,
    csize: u64,
    usize: u64,
    local_off: u64,
}

fn open_zip(mut f: File, consumed: Arc<AtomicU64>) -> Result<(Box<dyn Read + Send>, u64)> {
    let len = f.metadata()?.len();
    let tail_len = len.min(65536 + 22);
    let mut tail = vec![0u8; tail_len as usize];
    f.seek(SeekFrom::Start(len - tail_len))?;
    f.read_exact(&mut tail)?;
    let eocd = (0..=tail.len().saturating_sub(22))
        .rev()
        .find(|&i| &tail[i..i + 4] == b"PK\x05\x06")
        .context("zip: end of central directory not found")?;
    let mut cd_off = r32(&tail, eocd + 16) as u64;
    let mut cd_count = r16(&tail, eocd + 10) as u64;
    // zip64 locator just before the EOCD
    if eocd >= 20 && &tail[eocd - 20..eocd - 16] == b"PK\x06\x07" {
        let z64 = r64(&tail, eocd - 20 + 8);
        let mut rec = [0u8; 56];
        f.seek(SeekFrom::Start(z64))?;
        f.read_exact(&mut rec)?;
        if &rec[..4] == b"PK\x06\x06" {
            cd_count = r64(&rec, 32);
            cd_off = r64(&rec, 48);
        }
    }
    f.seek(SeekFrom::Start(cd_off))?;
    let mut entries = Vec::new();
    for _ in 0..cd_count.min(100_000) {
        let mut h = [0u8; 46];
        f.read_exact(&mut h)?;
        if &h[..4] != b"PK\x01\x02" {
            break;
        }
        let method = r16(&h, 10);
        let mut csize = r32(&h, 20) as u64;
        let mut usize = r32(&h, 24) as u64;
        let nlen = r16(&h, 28) as usize;
        let elen = r16(&h, 30) as usize;
        let clen = r16(&h, 32) as usize;
        let mut local_off = r32(&h, 42) as u64;
        let mut name = vec![0u8; nlen];
        f.read_exact(&mut name)?;
        let mut extra = vec![0u8; elen];
        f.read_exact(&mut extra)?;
        f.seek(SeekFrom::Current(clen as i64))?;
        // zip64 extra field
        let mut p = 0;
        while p + 4 <= extra.len() {
            let id = r16(&extra, p);
            let sz = r16(&extra, p + 2) as usize;
            if id == 1 {
                let mut q = p + 4;
                if usize == 0xFFFF_FFFF && q + 8 <= extra.len() {
                    usize = r64(&extra, q);
                    q += 8;
                }
                if csize == 0xFFFF_FFFF && q + 8 <= extra.len() {
                    csize = r64(&extra, q);
                    q += 8;
                }
                if local_off == 0xFFFF_FFFF && q + 8 <= extra.len() {
                    local_off = r64(&extra, q);
                }
            }
            p += 4 + sz;
        }
        let name = String::from_utf8_lossy(&name).to_string();
        if !name.ends_with('/') {
            entries.push(ZipEntry {
                name,
                method,
                csize,
                usize,
                local_off,
            });
        }
    }
    // Prefer a disk image by extension, otherwise the largest file.
    let pick = entries
        .iter()
        .filter(|e| {
            let n = e.name.to_ascii_lowercase();
            n.ends_with(".img") || n.ends_with(".iso") || n.ends_with(".bin") || n.ends_with(".raw")
        })
        .max_by_key(|e| e.usize)
        .or_else(|| entries.iter().max_by_key(|e| e.usize))
        .context("zip archive is empty")?;
    let mut lh = [0u8; 30];
    f.seek(SeekFrom::Start(pick.local_off))?;
    f.read_exact(&mut lh)?;
    if &lh[..4] != b"PK\x03\x04" {
        bail!("zip: bad local header");
    }
    let data = pick.local_off + 30 + r16(&lh, 26) as u64 + r16(&lh, 28) as u64;
    f.seek(SeekFrom::Start(data))?;
    let body = Counting {
        inner: io::BufReader::with_capacity(1 << 20, f).take(pick.csize),
        n: consumed,
    };
    let r: Box<dyn Read + Send> = match pick.method {
        0 => Box::new(body),
        8 => Box::new(flate2::read::DeflateDecoder::new(body)),
        9 => {
            bail!("this zip uses Deflate64 (made by Windows Explorer); extract it with 7-Zip first")
        }
        m => bail!("unsupported zip compression method {m}"),
    };
    Ok((r, pick.usize))
}
