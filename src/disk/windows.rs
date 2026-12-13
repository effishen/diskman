// SPDX-License-Identifier: GPL-3.0-or-later
//! Windows physical disk access via \\.\PhysicalDriveN and volume locking.

use super::DiskInfo;
use anyhow::{Context, Result, bail};
use std::ffi::OsString;
use std::fs::File;
use std::io::{Read, Seek, SeekFrom, Write};
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_NO_BUFFERING, FILE_FLAG_WRITE_THROUGH, FILE_SHARE_READ,
    FILE_SHARE_WRITE, FindFirstVolumeW, FindNextVolumeW, FindVolumeClose,
    GetVolumePathNamesForVolumeNameW, IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, OPEN_EXISTING,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::{
    FSCTL_DISMOUNT_VOLUME, FSCTL_LOCK_VOLUME, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX,
    IOCTL_DISK_GET_LENGTH_INFO, IOCTL_DISK_UPDATE_PROPERTIES, IOCTL_STORAGE_EJECT_MEDIA,
    IOCTL_STORAGE_QUERY_PROPERTY,
};
use windows_sys::Win32::System::SystemInformation::GetSystemWindowsDirectoryW;

fn wide(s: &str) -> Vec<u16> {
    std::ffi::OsStr::new(s)
        .encode_wide()
        .chain(Some(0))
        .collect()
}

fn open_raw(path: &str, access: u32, flags: u32) -> Result<OwnedHandle> {
    let w = wide(path);
    let h = unsafe {
        CreateFileW(
            w.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            null_mut(),
            OPEN_EXISTING,
            flags,
            null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        let e = std::io::Error::last_os_error();
        bail!("cannot open {path}: {e}");
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(h as RawHandle) })
}

fn ioctl(h: HANDLE, code: u32, input: &[u8], out: &mut [u8]) -> std::io::Result<usize> {
    let mut ret = 0u32;
    let ok = unsafe {
        DeviceIoControl(
            h,
            code,
            if input.is_empty() {
                null_mut()
            } else {
                input.as_ptr() as *const _
            },
            input.len() as u32,
            if out.is_empty() {
                null_mut()
            } else {
                out.as_mut_ptr() as *mut _
            },
            out.len() as u32,
            &mut ret,
            null_mut(),
        )
    };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(ret as usize)
    }
}

fn r32(b: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(b[o..o + 4].try_into().unwrap())
}
fn r64(b: &[u8], o: usize) -> u64 {
    u64::from_le_bytes(b[o..o + 8].try_into().unwrap())
}

fn bus_name(t: u32) -> &'static str {
    match t {
        1 => "SCSI",
        2 => "ATAPI",
        3 => "ATA",
        4 => "1394",
        5 => "SSA",
        6 => "Fibre",
        7 => "USB",
        8 => "RAID",
        9 => "iSCSI",
        10 => "SAS",
        11 => "SATA",
        12 => "SD",
        13 => "MMC",
        14 => "Virtual",
        15 => "File-backed",
        17 => "NVMe",
        18 => "SCM",
        19 => "UFS",
        _ => "Unknown",
    }
}

fn cstr_at(b: &[u8], off: usize) -> String {
    if off == 0 || off >= b.len() {
        return String::new();
    }
    let end = b[off..]
        .iter()
        .position(|&c| c == 0)
        .map(|p| off + p)
        .unwrap_or(b.len());
    String::from_utf8_lossy(&b[off..end]).trim().to_string()
}

struct Volume {
    name: String, // \\?\Volume{...} (no trailing backslash)
    disks: Vec<u32>,
    paths: Vec<String>,
}

fn volumes() -> Vec<Volume> {
    let mut out = Vec::new();
    let mut buf = [0u16; 512];
    let h = unsafe { FindFirstVolumeW(buf.as_mut_ptr(), buf.len() as u32) };
    if h == INVALID_HANDLE_VALUE {
        return out;
    }
    loop {
        let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
        let name = OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .to_string();
        let mut paths = Vec::new();
        let mut pb = vec![0u16; 1024];
        let mut needed = 0u32;
        let wname = wide(&name);
        if unsafe {
            GetVolumePathNamesForVolumeNameW(
                wname.as_ptr(),
                pb.as_mut_ptr(),
                pb.len() as u32,
                &mut needed,
            )
        } != 0
        {
            for p in pb.split(|&c| c == 0).take_while(|s| !s.is_empty()) {
                paths.push(
                    OsString::from_wide(p)
                        .to_string_lossy()
                        .trim_end_matches('\\')
                        .to_string(),
                );
            }
        }
        let dev = name.trim_end_matches('\\').to_string();
        let mut disks = Vec::new();
        if let Ok(vh) = open_raw(&dev, 0, 0) {
            let mut ob = vec![0u8; 8 + 24 * 32];
            if ioctl(
                vh.as_raw_handle() as HANDLE,
                IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS,
                &[],
                &mut ob,
            )
            .is_ok()
            {
                let n = r32(&ob, 0) as usize;
                for i in 0..n.min(32) {
                    disks.push(r32(&ob, 8 + i * 24));
                }
            }
        }
        out.push(Volume {
            name: dev,
            disks,
            paths,
        });
        if unsafe { FindNextVolumeW(h, buf.as_mut_ptr(), buf.len() as u32) } == 0 {
            break;
        }
    }
    unsafe { FindVolumeClose(h) };
    out
}

fn system_disks(vols: &[Volume]) -> Vec<u32> {
    let mut buf = [0u16; 260];
    let n = unsafe { GetSystemWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32) } as usize;
    let windir = OsString::from_wide(&buf[..n])
        .to_string_lossy()
        .to_uppercase();
    let drive = windir.chars().take(2).collect::<String>(); // "C:"
    vols.iter()
        .filter(|v| v.paths.iter().any(|p| p.to_uppercase() == drive))
        .flat_map(|v| v.disks.clone())
        .collect()
}

pub fn list_disks() -> Result<Vec<DiskInfo>> {
    let vols = volumes();
    let sys = system_disks(&vols);
    let mut out = Vec::new();
    for n in 0..64u32 {
        let path = format!(r"\\.\PhysicalDrive{n}");
        let Ok(h) = open_raw(&path, 0, 0) else {
            continue;
        };
        let hh = h.as_raw_handle() as HANDLE;
        let mut lb = [0u8; 8];
        let size = match ioctl(hh, IOCTL_DISK_GET_LENGTH_INFO, &[], &mut lb) {
            Ok(_) => r64(&lb, 0),
            Err(_) => 0,
        };
        let mut gb = [0u8; 256];
        let sector = match ioctl(hh, IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], &mut gb) {
            Ok(_) => r32(&gb, 20),
            Err(_) => 512,
        };
        let q = [0u8; 12]; // StorageDeviceProperty, PropertyStandardQuery
        let mut db = vec![0u8; 1024];
        let (model, bus, removable) = match ioctl(hh, IOCTL_STORAGE_QUERY_PROPERTY, &q, &mut db) {
            Ok(_) => {
                let vendor = cstr_at(&db, r32(&db, 12) as usize);
                let product = cstr_at(&db, r32(&db, 16) as usize);
                let m = format!("{vendor} {product}").trim().to_string();
                (m, bus_name(r32(&db, 28)).to_string(), db[10] != 0)
            }
            Err(_) => (String::new(), "Unknown".into(), false),
        };
        if size == 0 {
            continue; // empty card reader slot
        }
        let mut volumes: Vec<String> = Vec::new();
        for v in &vols {
            if v.disks.contains(&n) {
                if v.paths.is_empty() {
                    volumes.push("(no letter)".into());
                } else {
                    volumes.extend(v.paths.iter().cloned());
                }
            }
        }
        out.push(DiskInfo {
            path,
            number: n,
            size,
            sector: if sector == 0 { 512 } else { sector },
            model,
            bus,
            removable,
            system: sys.contains(&n),
            volumes,
        });
    }
    Ok(out)
}

/// An open physical disk. Volumes on it stay locked and dismounted for the
/// lifetime of this object when opened for writing.
pub struct Disk {
    pub info: DiskInfo,
    file: File,
    _locks: Vec<OwnedHandle>,
}

impl Disk {
    pub fn open(info: &DiskInfo, write: bool, log: &dyn crate::ext4::Reporter) -> Result<Disk> {
        if write && info.system {
            bail!("refusing to write to the system disk");
        }
        let mut locks = Vec::new();
        if write {
            for v in volumes()
                .into_iter()
                .filter(|v| v.disks.contains(&info.number))
            {
                let label = v.paths.first().cloned().unwrap_or_else(|| v.name.clone());
                let Ok(h) = open_raw(&v.name, GENERIC_READ | GENERIC_WRITE, 0) else {
                    log.info(&format!("Warning: cannot open volume {label} to lock it"));
                    continue;
                };
                let hh = h.as_raw_handle() as HANDLE;
                let mut locked = false;
                for _ in 0..20 {
                    if ioctl(hh, FSCTL_LOCK_VOLUME, &[], &mut []).is_ok() {
                        locked = true;
                        break;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(100));
                }
                if ioctl(hh, FSCTL_DISMOUNT_VOLUME, &[], &mut []).is_err() {
                    log.info(&format!("Warning: could not dismount {label}"));
                }
                if !locked {
                    // A forced dismount invalidates open handles; try once more.
                    if ioctl(hh, FSCTL_LOCK_VOLUME, &[], &mut []).is_err() {
                        bail!(
                            "volume {label} is in use and cannot be locked; close any programs or Explorer windows using it"
                        );
                    }
                }
                log.verbose(&format!("locked and dismounted {label}"));
                locks.push(h);
            }
        }
        let access = if write {
            GENERIC_READ | GENERIC_WRITE
        } else {
            GENERIC_READ
        };
        let h = open_raw(
            &info.path,
            access,
            FILE_FLAG_NO_BUFFERING | if write { FILE_FLAG_WRITE_THROUGH } else { 0 },
        )
        .context("opening the disk (run diskman as administrator)")?;
        let file = File::from(h);
        Ok(Disk {
            info: info.clone(),
            file,
            _locks: locks,
        })
    }

    pub fn size(&self) -> u64 {
        self.info.size
    }
    pub fn sector(&self) -> u64 {
        self.info.sector as u64
    }
    /// `buf` must be sector-aligned in memory and length; `off` sector-aligned.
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
        let _ = ioctl(
            self.file.as_raw_handle() as HANDLE,
            IOCTL_DISK_UPDATE_PROPERTIES,
            &[],
            &mut [],
        );
        Ok(())
    }
    pub fn eject(self) -> Result<()> {
        let h = self.file.as_raw_handle() as HANDLE;
        ioctl(h, IOCTL_STORAGE_EJECT_MEDIA, &[], &mut []).context("eject failed")?;
        Ok(())
    }
}

pub fn is_admin() -> bool {
    // Opening a physical drive with read access needs elevation.
    open_raw(r"\\.\PhysicalDrive0", GENERIC_READ, 0).is_ok()
}
