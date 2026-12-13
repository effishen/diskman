// SPDX-License-Identifier: GPL-3.0-or-later
//! Full filesystem scan: which inodes are in use, which blocks they own, and
//! structural checks — the parts of e2fsck passes 1, 2, 4 and 5 that matter
//! for a safe shrink.

use super::alloc::Bitset;
use super::dir::{dx_node_lblks, is_indexed, parse_leaf};
use super::fs::{Fs, Inode};
use super::inode::{BlockMap, MapKind, read_map};
use super::raw::*;
use super::*;
use anyhow::{Result, bail};
use std::collections::{BTreeMap, HashMap};

pub struct Rec {
    pub inode: Inode,
    pub map: BlockMap,
}

pub struct Scan {
    pub recs: BTreeMap<u32, Rec>,
    /// Every block in use: group metadata + blocks owned by inodes.
    pub used: Bitset,
    /// External xattr blocks → referencing inodes.
    pub xattr: BTreeMap<u64, Vec<u32>>,
    /// Inode reference counts from directory entries.
    pub refs: HashMap<u32, u32>,
    pub subdirs: HashMap<u32, u32>,
    pub problems: Vec<String>,
}

impl Scan {
    pub fn inode_count(&self) -> u64 {
        self.recs.len() as u64
    }
}

/// Block ranges of group metadata for group `g` under the *current* layout.
pub fn group_meta(fs: &Fs, g: u64) -> Vec<(u64, u64)> {
    let mut v = Vec::new();
    let br = fs.backup_region(g, fs.ngroups, fs.reserved_gdt());
    if br > 0 {
        let s = fs.group_first_block(g);
        // group 0 with 4k blocks: block 0 holds boot sector + superblock
        v.push((s, br));
    }
    v.push((fs.gd_block_bitmap(g), 1));
    v.push((fs.gd_inode_bitmap(g), 1));
    v.push((fs.gd_inode_table(g), fs.itable_blocks()));
    v
}

pub fn inode_bitmap(fs: &mut Fs, g: u64) -> Result<Option<Vec<u8>>> {
    if fs.gdt_csum() && fs.gd_flags(g) & BG_INODE_UNINIT != 0 {
        return Ok(None);
    }
    let b = fs.gd_inode_bitmap(g);
    Ok(Some(fs.read_block(b)?))
}

pub fn scan(fs: &mut Fs, log: &dyn Reporter, check_dirs: bool) -> Result<Scan> {
    let total = fs.blocks_count();
    let mut used = Bitset::new(total);
    let mut problems = Vec::new();
    if fs.fdb > 0 {
        used.set_range(0, fs.fdb);
    }

    // Group descriptor sanity + metadata.
    for g in 0..fs.ngroups {
        if !fs.gd_csum_ok(g) {
            problems.push(format!(
                "group {g}: descriptor checksum mismatch (will be rewritten)"
            ));
        }
        for (s, n) in group_meta(fs, g) {
            if s < fs.fdb || s + n > total {
                bail!("group {g}: metadata at block {s} lies outside the filesystem");
            }
            for b in s..s + n {
                if used.get(b) {
                    bail!("group {g}: metadata block {b} is claimed twice");
                }
                used.set(b);
            }
        }
    }

    // Pass 1: inodes.
    let mut recs = BTreeMap::new();
    let mut xattr: BTreeMap<u64, Vec<u32>> = BTreeMap::new();
    let ib = fs.itable_blocks();
    let per_block = fs.bs as usize / fs.isize;
    for g in 0..fs.ngroups {
        log.progress(g, fs.ngroups * if check_dirs { 2 } else { 1 });
        if log.cancelled() {
            bail!("cancelled");
        }
        let Some(bm) = inode_bitmap(fs, g)? else {
            continue;
        };
        let limit = fs.ipg - fs.gd_itable_unused(g).min(fs.ipg);
        if limit == 0 {
            continue;
        }
        let tblocks = (limit as usize).div_ceil(per_block) as u64;
        let tbl = fs.read_blocks(fs.gd_inode_table(g), tblocks.min(ib))?;
        for idx in 0..limit as usize {
            if !bit_get(&bm, idx) {
                continue;
            }
            let ino = (g * fs.ipg) as u32 + idx as u32 + 1;
            let raw = tbl[idx * fs.isize..(idx + 1) * fs.isize].to_vec();
            let inode = Inode { raw };
            if !fs.inode_csum_ok(ino, &inode) {
                problems.push(format!(
                    "inode {ino}: checksum mismatch (will be rewritten)"
                ));
            }
            if ino < fs.first_ino() && inode.mode() == 0 && inode.iblocks_raw() == 0 {
                continue; // unused reserved inode
            }
            if ino == BAD_INO {
                if inode.iblocks_raw() != 0 {
                    bail!("the filesystem has a bad-blocks list; shrinking it is not supported");
                }
                continue;
            }
            let map = if ino == RESIZE_INO {
                let dind = r32(inode.i_block(), 13 * 4) as u64;
                BlockMap {
                    kind: MapKind::Indirect,
                    runs: vec![],
                    meta: if dind != 0 { vec![dind] } else { vec![] },
                }
            } else {
                match read_map(fs, ino, &inode) {
                    Ok(m) => m,
                    Err(e) => bail!("inode {ino}: {e}"),
                }
            };
            for r in &map.runs {
                for b in r.pblk..r.pblk + r.len {
                    if used.get(b) {
                        bail!(
                            "block {b} is used by inode {ino} and by something else (corrupt filesystem)"
                        );
                    }
                    used.set(b);
                }
            }
            for &b in &map.meta {
                if b >= total || used.get(b) {
                    bail!("inode {ino}: map block {b} is invalid or shared (corrupt filesystem)");
                }
                used.set(b);
            }
            let acl = inode.file_acl();
            if acl != 0 {
                if acl >= total {
                    bail!("inode {ino}: extended attribute block out of range");
                }
                let e = xattr.entry(acl).or_default();
                if e.is_empty() {
                    if used.get(acl) {
                        bail!("xattr block {acl} is also used by something else");
                    }
                    used.set(acl);
                }
                e.push(ino);
            }
            recs.insert(ino, Rec { inode, map });
        }
    }

    // Pass 2: directories.
    let mut refs: HashMap<u32, u32> = HashMap::new();
    let mut subdirs: HashMap<u32, u32> = HashMap::new();
    if check_dirs {
        let dirs: Vec<u32> = recs
            .iter()
            .filter(|(_, r)| r.inode.is_dir())
            .map(|(&i, _)| i)
            .collect();
        let nd = dirs.len().max(1) as u64;
        for (k, &d) in dirs.iter().enumerate() {
            if k % 256 == 0 {
                log.progress(fs.ngroups + (k as u64 * fs.ngroups / nd), fs.ngroups * 2);
                if log.cancelled() {
                    bail!("cancelled");
                }
            }
            let rec = &recs[&d];
            let inode = rec.inode.clone();
            let map = rec.map.clone();
            if inode.flags() & IFL_INLINE_DATA != 0 {
                bail!("inline-data directories are not supported");
            }
            let indexed = is_indexed(fs, &inode);
            let nodes = if indexed {
                match dx_node_lblks(fs, &map) {
                    Ok(n) => n,
                    Err(e) => bail!("directory {d}: bad htree: {e}"),
                }
            } else {
                Default::default()
            };
            let nblocks = inode.size().div_ceil(fs.bs);
            for r in &map.runs {
                for i in 0..r.len {
                    let l = r.lblk + i;
                    if l >= nblocks || nodes.contains(&l) {
                        continue;
                    }
                    let buf = fs.read_block(r.pblk + i)?;
                    let ents: Vec<(u32, Vec<u8>)> = if indexed && l == 0 {
                        [0usize, 12]
                            .iter()
                            .map(|&o| {
                                (
                                    r32(&buf, o),
                                    buf[o + 8..o + 8 + buf[o + 6] as usize].to_vec(),
                                )
                            })
                            .collect()
                    } else {
                        match parse_leaf(fs, &buf) {
                            Ok(v) => v.into_iter().map(|e| (e.inode, e.name)).collect(),
                            Err(e) => bail!("directory {d} block {l}: {e}"),
                        }
                    };
                    for (ino, name) in ents {
                        if ino == 0 {
                            continue;
                        }
                        if !recs.contains_key(&ino) {
                            bail!(
                                "directory {d} has entry '{}' pointing to unused inode {ino}",
                                String::from_utf8_lossy(&name)
                            );
                        }
                        if name == b"." || name == b".." {
                            continue;
                        }
                        *refs.entry(ino).or_default() += 1;
                        if recs[&ino].inode.is_dir() {
                            *subdirs.entry(d).or_default() += 1;
                        }
                    }
                }
            }
        }
    }
    log.progress(1, 1);
    Ok(Scan {
        recs,
        used,
        xattr,
        refs,
        subdirs,
        problems,
    })
}

/// Expected link count for an inode based on the directory scan.
pub fn expected_links(fs: &Fs, s: &Scan, ino: u32) -> Option<u16> {
    let rec = s.recs.get(&ino)?;
    if ino < fs.first_ino() && ino != ROOT_INO {
        return None;
    }
    let refs = s.refs.get(&ino).copied().unwrap_or(0);
    if rec.inode.is_dir() {
        let n = 2 + s.subdirs.get(&ino).copied().unwrap_or(0) - if ino == ROOT_INO { 0 } else { 0 };
        if n >= 65000 && fs.has_ro(RO_COMPAT_DIR_NLINK) {
            return Some(1);
        }
        // root has no parent entry referencing it besides its own ".."
        Some(n as u16)
    } else {
        if refs == 0 {
            return None;
        }
        Some(refs.min(65000) as u16)
    }
}
