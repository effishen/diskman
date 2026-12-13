// SPDX-License-Identifier: GPL-3.0-or-later
//! Physical disk access (enumerate, lock/dismount volumes, raw read/write).

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
pub use windows::*;

use std::alloc::{Layout, alloc_zeroed, dealloc};

#[derive(Clone, Debug)]
pub struct DiskInfo {
    /// Path used to open it (\\.\PhysicalDriveN or /dev/sdX).
    pub path: String,
    pub number: u32,
    pub size: u64,
    pub sector: u32,
    pub model: String,
    pub bus: String,
    pub removable: bool,
    /// Holds the running operating system: never writable.
    pub system: bool,
    /// Drive letters / mount points of volumes on this disk.
    pub volumes: Vec<String>,
}

impl DiskInfo {
    pub fn label(&self) -> String {
        let vols = if self.volumes.is_empty() {
            String::new()
        } else {
            format!(" [{}]", self.volumes.join(", "))
        };
        format!(
            "Disk {}{} - {} - {} ({}){}",
            self.number,
            vols,
            crate::report::human(self.size),
            if self.model.is_empty() {
                "unknown device"
            } else {
                &self.model
            },
            self.bus,
            if self.system { " SYSTEM DISK" } else { "" }
        )
    }
    /// The kinds of disks shown by default: USB sticks, SD/MMC cards, removable media.
    pub fn is_safe_target(&self) -> bool {
        !self.system && (self.removable || matches!(self.bus.as_str(), "USB" | "SD" | "MMC"))
    }
}

/// Sector-aligned heap buffer (required for unbuffered device I/O on Windows).
pub struct AlignedBuf {
    ptr: *mut u8,
    len: usize,
    layout: Layout,
}
unsafe impl Send for AlignedBuf {}

impl AlignedBuf {
    pub fn new(len: usize) -> Self {
        let layout = Layout::from_size_align(len.max(4096), 4096).unwrap();
        let ptr = unsafe { alloc_zeroed(layout) };
        assert!(!ptr.is_null(), "out of memory");
        AlignedBuf { ptr, len, layout }
    }
    pub fn as_slice(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.ptr, self.len) }
    }
    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        unsafe { std::slice::from_raw_parts_mut(self.ptr, self.len) }
    }
}
impl Drop for AlignedBuf {
    fn drop(&mut self) {
        unsafe { dealloc(self.ptr, self.layout) }
    }
}
