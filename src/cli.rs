// SPDX-License-Identifier: GPL-3.0-or-later
//! Command line interface (also used for scripting and automated tests).

use crate::compress::Compression;
use crate::ext4::Reporter;
use crate::pishrink::{ShrinkOptions, run};
use crate::report::{Job, JobReporter};
use anyhow::{Result, bail};
use std::path::PathBuf;
use std::sync::Mutex;

pub const SHRINK_HELP: &str = "Usage: diskman shrink [-adhnrsvzZf] imagefile.img [newimagefile.img]

  -s         Don't expand filesystem when image is booted the first time
  -v         Be verbose
  -n         Disable automatic update checking
  -r         Use advanced filesystem repair option if the normal one fails
  -z         Compress image after shrinking with gzip
  -Z         Compress image after shrinking with xz
  -a         Compress image in parallel using multiple cores
  -d         Write debug messages in a debug log file
  -f         Overwrite the output file if it exists
  -L <n>     Compression level (default: gzip 6 / pigz 9 / xz 6)";

pub fn usage() -> String {
    format!(
        r#"diskman {} - disk imaging and PiShrink for Windows

Run without arguments to open the window.

Commands:
  shrink   Shrink a Raspberry Pi / ext4 image (PiShrink compatible flags)
  list     List disks that can be read or written
  read     Save a disk to an image file
  write    Write an image (raw, img.gz/xz/zst/zip, VHD, VHDX, VDI, VMDK, E01) to a disk
  verify   Compare an image with a disk
  hash     MD5 / SHA-1 / SHA-256 of an image or disk
  convert  Convert any supported image format to a raw .img
  info     Show the partitions of an image or disk
  update   Update diskman to the latest release (--check: only check)

Use `diskman <command> -h` for details.

{SHRINK_HELP}
"#,
        env!("CARGO_PKG_VERSION")
    )
}

pub fn console_reporter(verbose: bool) -> JobReporter {
    let mut r = JobReporter::new(Job::new());
    r.echo = true;
    r.verbose = verbose;
    r.prefix = "diskman: ".into();
    r
}

pub fn shrink_main(args: &[String]) -> Result<i32> {
    let mut o = ShrinkOptions::default();
    let mut pos = Vec::new();
    let mut update_check = true;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a.starts_with('-') && a.len() > 1 && !pos.is_empty() && false {
            unreachable!()
        }
        if let Some(fl) = a
            .strip_prefix('-')
            .filter(|s| !s.is_empty() && !s.starts_with('-'))
        {
            let chars: Vec<char> = fl.chars().collect();
            let mut i = 0;
            while i < chars.len() {
                match chars[i] {
                    'a' => o.parallel = true,
                    'd' => o.debug_log = true,
                    'n' => update_check = false,
                    'h' => {
                        println!("{SHRINK_HELP}");
                        return Ok(1);
                    }
                    'r' => o.repair = true,
                    's' => o.autoexpand = false,
                    'v' => o.verbose = true,
                    'z' => o.compression = Compression::Gzip,
                    'Z' => o.compression = Compression::Xz,
                    'f' => o.overwrite = true,
                    'L' => {
                        let v = it
                            .next()
                            .ok_or_else(|| anyhow::anyhow!("-L needs a value"))?;
                        o.level = Some(v.parse()?);
                    }
                    c => {
                        eprintln!("unknown option -{c}\n{SHRINK_HELP}");
                        return Ok(1);
                    }
                }
                i += 1;
            }
        } else {
            pos.push(a.clone());
        }
    }
    if pos.is_empty() || pos.len() > 2 {
        println!("{SHRINK_HELP}");
        return Ok(1);
    }
    o.input = PathBuf::from(&pos[0]);
    o.output = pos.get(1).map(PathBuf::from);
    println!(
        "diskman {} (PiShrink-compatible)\n",
        env!("CARGO_PKG_VERSION")
    );
    if update_check {
        if let Some(msg) = crate::update::check_message() {
            println!("{msg}\n");
        }
    }
    let mut rep = console_reporter(o.verbose);
    if o.debug_log {
        let p = std::env::current_dir()?.join("diskman.log");
        rep.info(&format!("Creating log file {}", p.display()));
        rep.logfile = Some(Mutex::new(std::fs::File::create(p)?));
    }
    match run(&o, &rep) {
        Ok(_) => Ok(0),
        Err(e) => {
            eprintln!("diskman: ERROR: {e:#}");
            Ok(2)
        }
    }
}

pub fn main(args: Vec<String>) -> Result<i32> {
    let cmd = args.get(1).map(|s| s.as_str()).unwrap_or("");
    let rest = if args.len() > 2 { &args[2..] } else { &[] };
    match cmd {
        "shrink" | "pishrink" => shrink_main(rest),
        "update" => update_main(rest),
        "-h" | "--help" | "help" => {
            print!("{}", usage());
            Ok(0)
        }
        "--version" | "-V" => {
            println!("diskman {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        _ => match crate::imagecli::main(cmd, rest) {
            Some(r) => r,
            None => {
                eprint!("{}", usage());
                bail!("unknown command '{cmd}'")
            }
        },
    }
}

pub fn update_main(args: &[String]) -> Result<i32> {
    let check_only = args.iter().any(|a| a == "--check" || a == "-c");
    println!("diskman {}", crate::update::current_version());
    let rel = match crate::update::check() {
        Ok(Some(r)) => r,
        Ok(None) => {
            println!("You have the latest version.");
            return Ok(0);
        }
        Err(e) => {
            eprintln!("diskman: could not check for updates: {e:#}");
            return Ok(2);
        }
    };
    println!("diskman {} is available: {}", rel.version(), rel.page_url);
    if check_only {
        return Ok(10);
    }
    let rep = console_reporter(true);
    match crate::update::install(&rel, &rep) {
        Ok(p) => {
            println!(
                "Updated. The next start of {} runs version {}.",
                p.display(),
                rel.version()
            );
            Ok(0)
        }
        Err(e) => {
            eprintln!("diskman: update failed: {e:#}");
            Ok(2)
        }
    }
}
