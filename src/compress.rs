// SPDX-License-Identifier: GPL-3.0-or-later
//! gzip / xz compression of a finished image, sequential or multi-threaded
//! (the equivalents of PiShrink's gzip, pigz, xz and xz -T0).

use crate::ext4::Reporter;
use anyhow::{Context, Result, bail};
use flate2::{Compress, Compression as Level, FlushCompress, Status};
use std::fs::File;
use std::io::{BufWriter, Read, Write};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Compression {
    #[default]
    None,
    Gzip,
    Xz,
}

impl Compression {
    pub fn ext(self) -> &'static str {
        match self {
            Compression::None => "",
            Compression::Gzip => "gz",
            Compression::Xz => "xz",
        }
    }
}

fn threads() -> usize {
    std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(2)
}

/// Compress `path` into `path.<ext>`, removing the original afterwards
/// (like the gzip/xz command line tools). Returns the new path.
pub fn compress_file(
    path: &Path,
    kind: Compression,
    parallel: bool,
    level: Option<u32>,
    log: &dyn Reporter,
) -> Result<PathBuf> {
    if kind == Compression::None {
        return Ok(path.to_path_buf());
    }
    let mut dst = path.as_os_str().to_owned();
    dst.push(".");
    dst.push(kind.ext());
    let dst = PathBuf::from(dst);
    let total = std::fs::metadata(path)?.len();
    let input = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let output = File::create(&dst).with_context(|| format!("creating {}", dst.display()))?;
    let res = match kind {
        Compression::Gzip if parallel => {
            gzip_parallel(input, output, total, level.unwrap_or(9), log)
        }
        Compression::Gzip => gzip(input, output, total, level.unwrap_or(6), log),
        Compression::Xz => xz(
            input,
            output,
            total,
            level.unwrap_or(6),
            if parallel { threads() } else { 1 },
            log,
        ),
        Compression::None => unreachable!(),
    };
    if let Err(e) = res {
        let _ = std::fs::remove_file(&dst);
        return Err(e);
    }
    std::fs::remove_file(path)?;
    Ok(dst)
}

fn pump(mut input: File, out: &mut dyn Write, total: u64, log: &dyn Reporter) -> Result<()> {
    let mut buf = vec![0u8; 1 << 20];
    let mut done = 0;
    loop {
        if log.cancelled() {
            bail!("cancelled");
        }
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        done += n as u64;
        log.progress(done, total.max(1));
    }
    Ok(())
}

fn gzip(input: File, output: File, total: u64, level: u32, log: &dyn Reporter) -> Result<()> {
    let mut enc = flate2::write::GzEncoder::new(BufWriter::new(output), Level::new(level));
    pump(input, &mut enc, total, log)?;
    enc.finish()?.flush()?;
    Ok(())
}

fn xz(
    input: File,
    output: File,
    total: u64,
    level: u32,
    threads: usize,
    log: &dyn Reporter,
) -> Result<()> {
    let stream = if threads > 1 {
        liblzma::stream::MtStreamBuilder::new()
            .threads(threads as u32)
            .preset(level)
            .check(liblzma::stream::Check::Crc64)
            .encoder()?
    } else {
        liblzma::stream::Stream::new_easy_encoder(level, liblzma::stream::Check::Crc64)?
    };
    let mut enc = liblzma::write::XzEncoder::new_stream(BufWriter::new(output), stream);
    pump(input, &mut enc, total, log)?;
    enc.finish()?.flush()?;
    Ok(())
}

/// pigz-style parallel gzip: independent deflate blocks, each ended with a
/// sync flush, concatenated into one valid gzip member.
fn gzip_parallel(
    mut input: File,
    output: File,
    total: u64,
    level: u32,
    log: &dyn Reporter,
) -> Result<()> {
    let mut out = BufWriter::new(output);
    out.write_all(&[
        0x1f,
        0x8b,
        8,
        0,
        0,
        0,
        0,
        0,
        if level >= 9 { 2 } else { 0 },
        255,
    ])?;
    let nthreads = threads();
    let chunk = 4usize << 20;
    let mut crc = crc32fast::Hasher::new();
    let mut done = 0u64;
    let mut eof = false;
    while !eof {
        if log.cancelled() {
            bail!("cancelled");
        }
        // read up to nthreads chunks
        let mut chunks: Vec<Vec<u8>> = Vec::new();
        for _ in 0..nthreads {
            let mut b = vec![0u8; chunk];
            let mut filled = 0;
            while filled < chunk {
                let n = input.read(&mut b[filled..])?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            b.truncate(filled);
            if filled < chunk {
                eof = true;
            }
            if filled > 0 {
                crc.update(&b);
                chunks.push(b);
            }
            if eof {
                break;
            }
        }
        let n = chunks.len();
        let results: Vec<Result<Vec<u8>>> = std::thread::scope(|sc| {
            let hs: Vec<_> = chunks
                .iter()
                .enumerate()
                .map(|(i, c)| {
                    let last = eof && i + 1 == n;
                    sc.spawn(move || deflate_chunk(c, level, last))
                })
                .collect();
            hs.into_iter().map(|h| h.join().unwrap()).collect()
        });
        for r in results {
            out.write_all(&r?)?;
        }
        if n == 0 && eof {
            out.write_all(&deflate_chunk(&[], level, true)?)?;
        }
        done += chunks.iter().map(|c| c.len() as u64).sum::<u64>();
        log.progress(done, total.max(1));
    }
    out.write_all(&crc.finalize().to_le_bytes())?;
    out.write_all(&((total & 0xFFFF_FFFF) as u32).to_le_bytes())?;
    out.flush()?;
    Ok(())
}

fn deflate_chunk(data: &[u8], level: u32, last: bool) -> Result<Vec<u8>> {
    let mut c = Compress::new(Level::new(level), false);
    let mut out = Vec::with_capacity(data.len() / 2 + 1024);
    let flush = if last {
        FlushCompress::Finish
    } else {
        FlushCompress::Sync
    };
    loop {
        let before_in = c.total_in() as usize;
        if out.capacity() - out.len() < 64 * 1024 {
            out.reserve(256 * 1024);
        }
        let st = c.compress_vec(&data[before_in..], &mut out, flush)?;
        let all_in = c.total_in() as usize == data.len();
        match st {
            Status::StreamEnd => break,
            _ if all_in && !last && out.capacity() > out.len() => break,
            _ => {}
        }
    }
    Ok(out)
}
