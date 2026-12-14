// SPDX-License-Identifier: GPL-3.0-or-later
//! The PiShrink pipeline: check → autoexpand hook → shrink filesystem →
//! zero free space → shrink partition → truncate image → compress.

use crate::compress::{Compression, compress_file};
#[allow(unused_imports)]
use crate::ext4::Reporter as _;
use crate::ext4::fileops::{
    finalize, fix_link_counts, full_scan, process_orphans, set_autoexpand, whole_fs_allocator,
    zero_free,
};
use crate::ext4::fs::Fs;
use crate::ext4::scan::scan;
use crate::ext4::shrink::{min_size, shrink};
use crate::ext4::{BlockDev, INCOMPAT_RECOVER, OffsetDev, Reporter, journal};
use crate::overlay::OverlayDev;
use crate::part::{Kind, read_table};
use crate::report::{JobReporter, human};
use anyhow::{Context, Result, anyhow, bail};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::time::Instant;

#[derive(Clone, Debug)]
pub struct ShrinkOptions {
    pub input: PathBuf,
    /// None = shrink in place (like `pishrink.sh image.img`).
    pub output: Option<PathBuf>,
    /// -s inverted: install the first-boot expand script.
    pub autoexpand: bool,
    /// -r: use the backup superblock if the primary one is unusable.
    pub repair: bool,
    /// -z / -Z
    pub compression: Compression,
    /// -a
    pub parallel: bool,
    /// compression level override (PISHRINK_GZIP / PISHRINK_XZ equivalents)
    pub level: Option<u32>,
    /// -v
    pub verbose: bool,
    /// -d: debug log file
    pub debug_log: bool,
    /// Overwrite an existing output file.
    pub overwrite: bool,
}

impl Default for ShrinkOptions {
    fn default() -> Self {
        ShrinkOptions {
            input: PathBuf::new(),
            output: None,
            autoexpand: true,
            repair: false,
            compression: Compression::None,
            parallel: false,
            level: None,
            verbose: false,
            debug_log: false,
            overwrite: false,
        }
    }
}

pub struct ShrinkResult {
    pub path: PathBuf,
    pub before: u64,
    pub after: u64,
}

fn open_fs<'a>(dev: &'a mut dyn BlockDev, repair: bool, log: &dyn Reporter) -> Result<Fs<'a>> {
    // Probe first with a throwaway borrow so we can fall back to the backup.
    let primary_ok = {
        let r = Fs::open(&mut *dev);
        match r {
            Ok(_) => Ok(()),
            Err(e) => Err(e),
        }
    };
    match primary_ok {
        Ok(()) => Fs::open(dev),
        Err(e) if repair => {
            log.info(&format!(
                "Primary superblock unusable ({e}); trying backup superblock"
            ));
            Fs::open_backup(dev)
        }
        Err(e) => {
            Err(e.context("unable to read the filesystem (tune2fs failed); try the repair option"))
        }
    }
}

pub fn run(opts: &ShrinkOptions, log: &JobReporter) -> Result<ShrinkResult> {
    let t0 = Instant::now();
    let src_path = &opts.input;
    if !src_path.is_file() {
        bail!("{} is not a file...", src_path.display());
    }
    let before = std::fs::metadata(src_path)?.len();

    // Output path handling (strip .gz/.xz if compression requested).
    let out_path: Option<PathBuf> = opts.output.as_ref().map(|p| {
        let ext = opts.compression.ext();
        if !ext.is_empty() && p.extension().and_then(|e| e.to_str()) == Some(ext) {
            p.with_extension("")
        } else {
            p.clone()
        }
    });
    if let Some(o) = &out_path {
        if same_file(o, src_path) {
            bail!(
                "the output file must be different from the input file (leave it empty to shrink in place)"
            );
        }
        let final_name = if opts.compression == Compression::None {
            o.clone()
        } else {
            PathBuf::from(format!("{}.{}", o.display(), opts.compression.ext()))
        };
        if (o.exists() || final_name.exists()) && !opts.overwrite {
            bail!("{} already exists", final_name.display());
        }
    }

    let inplace = out_path.is_none();
    let src = OpenOptions::new()
        .read(true)
        .write(inplace)
        .open(src_path)
        .with_context(|| format!("opening {}", src_path.display()))?;
    let mut dev = OverlayDev::new(src, inplace)?;

    log.stage("Reading the image");
    let table =
        read_table(&mut dev, before).map_err(|e| anyhow!("{e}. Possibly invalid image."))?;
    for p in &table.parts {
        log.verbose(&format!(
            "  partition {}: start {} size {} ({:?}, {})",
            p.number,
            p.start,
            human(p.size),
            p.kind,
            p.type_desc
        ));
    }
    let part = table
        .last_partition()
        .cloned()
        .ok_or_else(|| anyhow!("the image has no partitions"))?;
    let logical = part.kind == Kind::Logical;
    log.info(&format!(
        "Last partition: #{} at offset {} ({}, {})",
        part.number,
        part.start,
        human(part.size),
        if logical {
            "logical"
        } else if table.gpt {
            "GPT"
        } else {
            "primary"
        }
    ));
    if part.end() > before {
        bail!("the last partition extends past the end of the image (image is truncated?)");
    }

    // --- filesystem work in the overlay ---------------------------------
    let (blocksize, current_blocks, new_blocks) = {
        let mut pdev = OffsetDev {
            inner: &mut dev,
            base: part.start,
        };
        let mut fs = open_fs(&mut pdev, opts.repair, log).map_err(|e| {
            anyhow!("{e:#}\nUnable to shrink this type of image (last partition is not ext2/3/4?)")
        })?;
        fs.check_supported(true)?;
        log.info(&format!(
            "Filesystem: {} blocks of {} bytes ({}), {} groups",
            fs.blocks_count(),
            fs.bs,
            human(fs.blocks_count() * fs.bs),
            fs.ngroups
        ));
        if fs.blocks_count() * fs.bs > part.size {
            log.info("WARNING: the filesystem is larger than its partition");
        }

        // checkFilesystem
        log.stage("Checking the filesystem");
        if fs.has_incompat(INCOMPAT_RECOVER) {
            if journal::replay(&mut fs, log)? {
                drop(fs);
                fs = open_fs(&mut pdev, opts.repair, log)?;
            }
            let inc = fs.incompat() & !INCOMPAT_RECOVER;
            fs.set_sb_u32(0x60, inc);
        }
        let mut s = scan(&mut fs, log, false).map_err(|e| check_failed(e, opts.repair))?;
        let mut al = whole_fs_allocator(&fs, &s);
        process_orphans(&mut fs, &mut s, &mut al, log)?;
        let mut s = full_scan(&mut fs, log).map_err(|e| check_failed(e, opts.repair))?;
        for p in &s.problems {
            log.verbose(&format!("  fixed: {p}"));
        }
        if !s.problems.is_empty() {
            log.info(&format!(
                "Corrected {} checksum/descriptor problem(s)",
                s.problems.len()
            ));
        }
        let fixed = fix_link_counts(&mut fs, &mut s, log)?;
        if fixed > 0 {
            log.info(&format!("Fixed {fixed} inode link count(s)"));
        }
        for w in fs.warnings.drain(..) {
            log.verbose(&w);
        }

        // set_autoexpand
        if logical && opts.autoexpand {
            log.info("WARNING: PiShrink does not yet support autoexpanding of this type of image");
        } else if opts.autoexpand {
            log.stage("Adding the first-boot expand script");
            let mut al = whole_fs_allocator(&fs, &s);
            if set_autoexpand(&mut fs, &mut s, &mut al, log)? {
                s = full_scan(&mut fs, log)?;
            }
        } else {
            log.info("Skipping autoexpanding process...");
        }

        // Persist bitmaps/counters (e2fsck pass 5 equivalent) before re-opening.
        finalize(&mut fs, &s)?;
        let current = fs.blocks_count();
        let mut minsize = min_size(&fs, &s);
        log.verbose(&format!(
            "current size {current} blocks, minimum {minsize} blocks"
        ));
        let target = if minsize >= current {
            log.info("Filesystem already shrunk to smallest size. Skipping filesystem shrinking");
            current
        } else {
            let extra = current - minsize;
            for space in [5000u64, 1000, 100] {
                if extra > space {
                    minsize += space;
                    break;
                }
            }
            minsize.min(current)
        };
        let bs = fs.bs;
        let fdb_unused = fs.fdb;
        let _ = fdb_unused;

        // Bring the surviving part of the source into the output file.
        drop(fs);
        let keep = part.start + target * bs;
        if !inplace {
            log.stage("Copying the image");
            log.info(&format!(
                "Copying {} to {}...",
                src_path.display(),
                out_path.as_ref().unwrap().display()
            ));
            let out = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(true)
                .open(out_path.as_ref().unwrap())
                .with_context(|| format!("creating {}", out_path.as_ref().unwrap().display()))?;
            // Everything before the partition, plus the kept filesystem region.
            let limit = keep.max(
                table
                    .parts
                    .iter()
                    .filter(|p| p.number != part.number && p.kind != Kind::Extended)
                    .map(|p| p.end())
                    .max()
                    .unwrap_or(0),
            );
            pdev.inner.attach_output(out, limit, log)?;
        }
        let mut fs = Fs::open(&mut pdev)?;

        if target < current {
            log.stage("Shrinking the filesystem");
            let s = full_scan(&mut fs, log)?;
            shrink(&mut fs, s, target, log)?;
            log.stage("Zeroing free space");
            let s = full_scan(&mut fs, log).context("post-shrink consistency check failed")?;
            let zeroed = zero_free(&mut fs, &s.used, log)?;
            log.info(&format!("Zeroed {}", human(zeroed)));
        } else {
            let s = full_scan(&mut fs, log)?;
            finalize(&mut fs, &s)?;
        }
        fs.dev.flush()?;
        (bs, current, target)
    };

    // --- partition table + truncate ---------------------------------------
    let mut table = table;
    if new_blocks < current_blocks {
        log.stage("Shrinking the partition");
        let newsize = (new_blocks * blocksize).div_ceil(512) * 512;
        table.resize(&mut dev, part.number, newsize)?;
    }
    log.stage("Trimming the image file");
    let final_len = table.required_len();
    {
        let f = dev.output().ok_or_else(|| anyhow!("no output"))?;
        let cur = f.metadata()?.len();
        if final_len < cur || !inplace {
            log.info("Truncating image");
            f.set_len(final_len)?;
        }
    }
    if table.gpt {
        table.write_gpt_backup(&mut dev, final_len)?;
    }
    dev.flush()?;
    drop(dev);

    let mut path = out_path.clone().unwrap_or_else(|| src_path.clone());
    if opts.compression != Compression::None {
        log.stage(&format!(
            "Compressing with {}{}",
            match opts.compression {
                Compression::Gzip if opts.parallel => "pigz-style parallel gzip",
                Compression::Gzip => "gzip",
                _ => "xz",
            },
            if opts.parallel && opts.compression == Compression::Xz {
                " (multi-threaded)"
            } else {
                ""
            }
        ));
        path = compress_file(&path, opts.compression, opts.parallel, opts.level, log)?;
    }
    let after = std::fs::metadata(&path)?.len();
    let el = t0.elapsed().as_secs();
    log.info(&format!(
        "Shrunk {} from {} to {} in {}m {}s",
        path.display(),
        human(before),
        human(after),
        el / 60,
        el % 60
    ));
    Ok(ShrinkResult {
        path,
        before,
        after,
    })
}

fn check_failed(e: anyhow::Error, repair: bool) -> anyhow::Error {
    anyhow!(
        "Filesystem error detected: {e:#}\nFilesystem recoveries failed. Giving up...{}",
        if repair {
            ""
        } else {
            " (you can try the advanced repair option)"
        }
    )
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
        (Ok(x), Ok(y)) => x == y,
        _ => false,
    }
}

#[allow(dead_code)]
fn _assert_send(_: File) {}

/// Read a disk and shrink the image in one job.
///
/// The disk (up to the end of its last partition) is read into a temporary
/// file next to `out`, which is then shrunk *in place* — no second copy, so
/// it needs about half the disk space of read-then-shrink — and finally
/// renamed to `out` (with `.gz` / `.xz` added when compressing).
/// `sopts.input` and `sopts.output` are ignored.
pub fn read_and_shrink(
    disk: &crate::disk::DiskInfo,
    out: &Path,
    sopts: &ShrinkOptions,
    log: &JobReporter,
) -> Result<ShrinkResult> {
    let ext = sopts.compression.ext();
    let base = if !ext.is_empty() && out.extension().and_then(|e| e.to_str()) == Some(ext) {
        out.with_extension("")
    } else {
        out.to_path_buf()
    };
    let final_path = if ext.is_empty() {
        base.clone()
    } else {
        PathBuf::from(format!("{}.{ext}", base.display()))
    };
    if final_path.exists() && !sopts.overwrite {
        bail!("{} already exists", final_path.display());
    }
    let name = base
        .file_name()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "image.img".into());
    let tmp = base.with_file_name(format!("{name}.diskman-tmp"));
    let ropts = crate::imager::ReadOptions {
        allocated_only: true,
        ..Default::default()
    };
    let cleanup = |t: &Path| {
        let _ = std::fs::remove_file(t);
        for e in ["gz", "xz"] {
            let _ = std::fs::remove_file(format!("{}.{e}", t.display()));
        }
    };
    if let Err(e) = crate::imager::read_disk(disk, &tmp, &ropts, log) {
        cleanup(&tmp);
        return Err(e);
    }
    let mut o = sopts.clone();
    o.input = tmp.clone();
    o.output = None; // in place
    let r = match run(&o, log) {
        Ok(r) => r,
        Err(e) => {
            cleanup(&tmp);
            return Err(e);
        }
    };
    if final_path.exists() {
        std::fs::remove_file(&final_path)
            .with_context(|| format!("replacing {}", final_path.display()))?;
    }
    std::fs::rename(&r.path, &final_path)
        .with_context(|| format!("saving {}", final_path.display()))?;
    log.info(&format!("Saved {}", final_path.display()));
    Ok(ShrinkResult {
        path: final_path,
        before: r.before,
        after: r.after,
    })
}
