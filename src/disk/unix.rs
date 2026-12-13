// SPDX-License-Identifier: GPL-3.0-or-later
//! Linux block devices (used for testing with loop devices, and works for
//! Linux users too).

use super::DiskInfo;
use anyhow::{Context, Result, bail};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};

fn sysfs(dev: &str, attr: &str) -> String {
    std::fs::read_to_string(format!("/sys/block/{dev}/{attr}"))
        .unwrap_or_default()
        .trim()
        .to_string()
}

pub fn list_disks() -> Result<Vec<DiskInfo>> {
    let show_loop = std::env::var_os("DISKMAN_SHOW_LOOP").is_some();
    let mounts = std::fs::read_to_string("/proc/mounts").unwrap_or_default();
    let mut out = Vec::new();
    let mut names: Vec<String> = std::fs::read_dir("/sys/block")?
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().to_string())
        .collect();
    names.sort();
    for (i, n) in names.iter().enumerate() {
        let is_loop = n.starts_with("loop");
        if (is_loop && !show_loop)
            || n.starts_with("ram")
            || n.starts_with("zram")
            || n.starts_with("dm-")
        {
            continue;
        }
        let size = sysfs(n, "size").parse::<u64>().unwrap_or(0) * 512;
        if size == 0 {
            continue;
        }
        let removable = sysfs(n, "removable") == "1" || is_loop;
        let model = if is_loop {
            sysfs(n, "loop/backing_file")
        } else {
            format!("{} {}", sysfs(n, "device/vendor"), sysfs(n, "device/model"))
                .trim()
                .to_string()
        };
        let devpath = format!("/dev/{n}");
        let mut volumes = Vec::new();
        let mut system = false;
        for l in mounts.lines() {
            let mut it = l.split_whitespace();
            let (Some(src), Some(mp)) = (it.next(), it.next()) else {
                continue;
            };
            if src.starts_with(&devpath) {
                volumes.push(mp.to_string());
                if mp == "/" || mp == "/boot" {
                    system = true;
                }
            }
        }
        let bus = if is_loop {
            "Loop".to_string()
        } else if n.starts_with("mmcblk") {
            "SD".to_string()
        } else if std::fs::read_link(format!("/sys/block/{n}"))
            .map(|p| p.to_string_lossy().contains("usb"))
            .unwrap_or(false)
        {
            "USB".to_string()
        } else {
            "Fixed".to_string()
        };
        out.push(DiskInfo {
            path: devpath,
            number: i as u32,
            size,
            sector: sysfs(n, "queue/logical_block_size").parse().unwrap_or(512),
            model,
            bus,
            removable,
            system,
            volumes,
        });
    }
    Ok(out)
}

pub struct Disk {
    pub info: DiskInfo,
    file: File,
}

impl Disk {
    pub fn open(info: &DiskInfo, write: bool, _log: &dyn crate::ext4::Reporter) -> Result<Disk> {
        if write && info.system {
            bail!("refusing to write to the system disk");
        }
        if write && !info.volumes.is_empty() {
            bail!("unmount {} first", info.volumes.join(", "));
        }
        let file = OpenOptions::new()
            .read(true)
            .write(write)
            .open(&info.path)
            .with_context(|| format!("opening {}", info.path))?;
        Ok(Disk {
            info: info.clone(),
            file,
        })
    }
    pub fn size(&self) -> u64 {
        self.info.size
    }
    pub fn sector(&self) -> u64 {
        self.info.sector as u64
    }
    pub fn read_at(&mut self, off: u64, buf: &mut [u8]) -> Result<()> {
        self.file.seek(SeekFrom::Start(off))?;
        self.file
            .read_exact(buf)
            .with_context(|| format!("reading disk at offset {off}"))
    }
    pub fn write_at(&mut self, off: u64, buf: &[u8]) -> Result<()> {
        self.file.seek(SeekFrom::Start(off))?;
        self.file
            .write_all(buf)
            .with_context(|| format!("writing disk at offset {off}"))
    }
    pub fn finish(&mut self) -> Result<()> {
        self.file.flush()?;
        self.file.sync_all()?;
        Ok(())
    }
    pub fn eject(self) -> Result<()> {
        Ok(())
    }
}

pub fn is_admin() -> bool {
    unsafe extern "C" {
        fn geteuid() -> u32;
    }
    unsafe { geteuid() == 0 }
}
