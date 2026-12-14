// SPDX-License-Identifier: GPL-3.0-or-later
//! CLI commands for the disk-imager side.

use crate::cli::console_reporter;
use crate::compress::Compression;
use crate::disk::{DiskInfo, list_disks};
use crate::ext4::Reporter;
use crate::imager::*;
use crate::report::human;
use anyhow::{Result, anyhow, bail};
use std::io::Write;
use std::path::{Path, PathBuf};

fn find_disk(spec: &str) -> Result<DiskInfo> {
    let disks = list_disks()?;
    let s = spec.trim().to_ascii_lowercase();
    let num = s
        .trim_start_matches("\\\\.\\")
        .trim_start_matches("physicaldrive")
        .trim_start_matches("disk")
        .parse::<u32>()
        .ok();
    disks
        .into_iter()
        .find(|d| Some(d.number) == num || d.path.to_ascii_lowercase() == s)
        .ok_or_else(|| anyhow!("disk '{spec}' not found (use `diskman list -a`)"))
}

fn flags(args: &[String]) -> (Vec<String>, Vec<String>) {
    let mut f = Vec::new();
    let mut p = Vec::new();
    let mut it = args.iter().peekable();
    while let Some(a) = it.next() {
        if a.starts_with("--hash") || a == "-t" {
            let v = if let Some(v) = a.strip_prefix("--hash=") {
                v.to_string()
            } else {
                it.next().cloned().unwrap_or_default()
            };
            f.push(format!("--hash={v}"));
        } else if a.starts_with('-') && a.len() > 1 {
            f.push(a.clone());
        } else {
            p.push(a.clone());
        }
    }
    (f, p)
}

fn hash_kinds(f: &[String], default_all: bool) -> Vec<HashKind> {
    let mut v: Vec<HashKind> = f
        .iter()
        .filter_map(|x| x.strip_prefix("--hash="))
        .flat_map(|s| s.split(',').filter_map(HashKind::parse).collect::<Vec<_>>())
        .collect();
    for (fl, k) in [
        ("--md5", HashKind::Md5),
        ("--sha1", HashKind::Sha1),
        ("--sha256", HashKind::Sha256),
    ] {
        if f.iter().any(|x| x == fl) {
            v.push(k);
        }
    }
    if v.is_empty() && default_all {
        v = vec![HashKind::Md5, HashKind::Sha1, HashKind::Sha256];
    }
    v.dedup();
    v
}

fn confirm(msg: &str) -> bool {
    print!("{msg}\nType YES to continue: ");
    let _ = std::io::stdout().flush();
    let mut s = String::new();
    std::io::stdin().read_line(&mut s).is_ok() && s.trim() == "YES"
}

const HELP: &str = "diskman disk commands:
  list [-a]                                  list removable disks (-a: all disks)
  read [-a] [-z|-Z] [--hash md5,sha1,sha256] [--verify] <disk> <out.img>
                                             save a disk (-a: only allocated partitions)
  read --shrink [-e] [-r] [-z|-Z] [-f] <disk> <out.img>
                                             save a disk and shrink it in one go
                                             (-e: grow back to fill the card on first boot)
  write [--verify] [--hash ...] [--eject] [--yes] [--allow-fixed] <image> <disk>
                                             write raw/.gz/.xz/.zst/.zip/VHD/VHDX/VDI/VMDK/E01
  verify <image> <disk>                      compare an image with a disk
  hash [--hash md5,sha1,sha256] <image|disk> checksum of image content or a disk
  convert <image> <out.img>                  convert any supported format to raw
  info <image|disk>                          show format and partitions
<disk> is a disk number from `list` (e.g. 2), `disk2`, or \\\\.\\PhysicalDrive2 / /dev/sdb";

pub fn main(cmd: &str, args: &[String]) -> Option<Result<i32>> {
    let known = ["list", "read", "write", "verify", "hash", "convert", "info"];
    if !known.contains(&cmd) {
        return None;
    }
    let (f, p) = flags(args);
    if f.iter().any(|x| x == "-h" || x == "--help") {
        println!("{HELP}");
        return Some(Ok(0));
    }
    let res = (|| -> Result<i32> {
        let rep = console_reporter(f.iter().any(|x| x == "-v"));
        match cmd {
            "list" => {
                let all = f.iter().any(|x| x == "-a" || x == "--all");
                let disks = list_disks()?;
                for d in disks.iter().filter(|d| all || d.is_safe_target()) {
                    println!("{:>3}  {:<28} {}", d.number, d.path, d.label());
                }
                if !all {
                    println!("(only removable / USB / SD disks are shown; use -a for all)");
                }
                Ok(0)
            }
            "read" => {
                if p.len() != 2 {
                    bail!("usage: diskman read [-a] [-z|-Z] [--shrink [-e] [-r]] <disk> <out.img>");
                }
                let d = find_disk(&p[0])?;
                if f.iter().any(|x| x == "--shrink" || x == "-S") {
                    let so = crate::pishrink::ShrinkOptions {
                        autoexpand: f.iter().any(|x| x == "-e" || x == "--expand"),
                        repair: f.iter().any(|x| x == "-r"),
                        compression: if f.iter().any(|x| x == "-Z") {
                            Compression::Xz
                        } else if f.iter().any(|x| x == "-z") {
                            Compression::Gzip
                        } else {
                            Compression::None
                        },
                        parallel: true,
                        verbose: f.iter().any(|x| x == "-v"),
                        overwrite: f.iter().any(|x| x == "-f"),
                        ..Default::default()
                    };
                    crate::pishrink::read_and_shrink(&d, Path::new(&p[1]), &so, &rep)?;
                    return Ok(0);
                }
                let opts = ReadOptions {
                    allocated_only: f.iter().any(|x| x == "-a" || x == "--allocated"),
                    compression: if f.iter().any(|x| x == "-Z") {
                        Compression::Xz
                    } else if f.iter().any(|x| x == "-z") {
                        Compression::Gzip
                    } else {
                        Compression::None
                    },
                    hashes: hash_kinds(&f, false),
                    verify: f.iter().any(|x| x == "--verify"),
                };
                read_disk(&d, Path::new(&p[1]), &opts, &rep)?;
                Ok(0)
            }
            "write" => {
                if p.len() != 2 {
                    bail!("usage: diskman write [--verify] <image> <disk>");
                }
                let d = find_disk(&p[1])?;
                if !d.is_safe_target() && !f.iter().any(|x| x == "--allow-fixed") {
                    bail!(
                        "{} is not a removable/USB/SD disk; add --allow-fixed if you are sure",
                        d.label()
                    );
                }
                if !f.iter().any(|x| x == "--yes" || x == "-y")
                    && !confirm(&format!("ALL DATA on {} will be overwritten.", d.label()))
                {
                    bail!("aborted");
                }
                let opts = WriteOptions {
                    verify: f.iter().any(|x| x == "--verify"),
                    hashes: hash_kinds(&f, false),
                    eject: f.iter().any(|x| x == "--eject"),
                };
                write_image(Path::new(&p[0]), &d, &opts, &rep)?;
                Ok(0)
            }
            "verify" => {
                if p.len() != 2 {
                    bail!("usage: diskman verify <image> <disk>");
                }
                let d = find_disk(&p[1])?;
                match verify_disk(Path::new(&p[0]), &d, &rep) {
                    Ok(()) => Ok(0),
                    Err(e) => {
                        rep.info(&format!("{e:#}"));
                        Ok(3)
                    }
                }
            }
            "hash" => {
                if p.len() != 1 {
                    bail!("usage: diskman hash <image|disk>");
                }
                let kinds = hash_kinds(&f, true);
                let path = PathBuf::from(&p[0]);
                let res = if path.is_file() {
                    hash_image(&path, &kinds, &rep)?
                } else {
                    hash_disk(&find_disk(&p[0])?, &kinds, &rep)?
                };
                for (k, v) in res {
                    println!("{k:<8} {v}");
                }
                Ok(0)
            }
            "convert" => {
                if p.len() != 2 {
                    bail!("usage: diskman convert <image> <out.img>");
                }
                convert_to_raw(Path::new(&p[0]), Path::new(&p[1]), &rep)?;
                Ok(0)
            }
            "info" => {
                if p.len() != 1 {
                    bail!("usage: diskman info <image|disk>");
                }
                let path = PathBuf::from(&p[0]);
                if path.is_file() {
                    let k = crate::imgfmt::detect(&path)?;
                    println!("{}: {}", path.display(), crate::imgfmt::kind_name(k));
                    match crate::imgfmt::open_disk(&path) {
                        Ok(mut d) => {
                            println!("virtual size: {} ({} bytes)", human(d.size()), d.size());
                            let len = d.size();
                            let mut adapter = VdAdapter(&mut *d);
                            print!("{}", describe_table(&mut adapter, len));
                        }
                        Err(e) => println!("({e:#})"),
                    }
                } else {
                    let d = find_disk(&p[0])?;
                    println!("{}", d.label());
                    print!("{}", describe_disk(&d, &rep)?);
                }
                Ok(0)
            }
            _ => unreachable!(),
        }
    })();
    Some(res)
}

struct VdAdapter<'a>(&'a mut dyn crate::imgfmt::VirtualDisk);
impl crate::ext4::BlockDev for VdAdapter<'_> {
    fn read_at(&mut self, off: u64, buf: &mut [u8]) -> std::io::Result<()> {
        self.0
            .read_at(off, buf)
            .map_err(|e| std::io::Error::other(format!("{e:#}")))
    }
    fn write_at(&mut self, _: u64, _: &[u8]) -> std::io::Result<()> {
        Err(std::io::Error::other("read-only"))
    }
}

#[allow(dead_code)]
fn _unused(r: &dyn Reporter) {
    r.info("");
}
