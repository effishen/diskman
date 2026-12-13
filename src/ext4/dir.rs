// SPDX-License-Identifier: GPL-3.0-or-later
//! Directory blocks: parsing, checksums, inode-number rewriting, lookup and
//! insertion (including htree-indexed directories).

use super::alloc::Allocator;
use super::fs::{Fs, Inode};
use super::hash::dirhash;
use super::inode::{BlockMap, Run, read_map, write_map};
use super::raw::*;
use super::*;
use anyhow::{Result, anyhow, bail};
use std::collections::{HashMap, HashSet};

pub const FT_REG: u8 = 1;
pub const FT_DIR: u8 = 2;

#[derive(Clone, Debug)]
pub struct Dirent {
    pub off: usize,
    pub inode: u32,
    pub rec_len: usize,
    pub name_len: usize,
    pub ftype: u8,
    pub name: Vec<u8>,
}

pub fn rec_len_of(buf: &[u8], off: usize, bs: usize) -> usize {
    let r = r16(buf, off + 4) as usize;
    // rec_len encoding for 64k blocks
    if r == 65535 || r == 0 {
        if bs == 65536 { 65536 } else { r }
    } else {
        r
    }
}

fn has_filetype(fs: &Fs) -> bool {
    fs.has_incompat(INCOMPAT_FILETYPE)
}

/// Is there a metadata_csum leaf tail at the end of this block?
pub fn has_leaf_tail(buf: &[u8]) -> bool {
    let n = buf.len();
    r32(buf, n - 12) == 0 && r16(buf, n - 8) == 12 && buf[n - 6] == 0 && buf[n - 5] == 0xDE
}

/// Parse the entries of a linear (leaf) directory block. Stops at the csum tail.
pub fn parse_leaf(fs: &Fs, buf: &[u8]) -> Result<Vec<Dirent>> {
    let bs = buf.len();
    let end = if fs.metadata_csum() && has_leaf_tail(buf) {
        bs - 12
    } else {
        bs
    };
    let mut out = Vec::new();
    let mut off = 0;
    let ft = has_filetype(fs);
    while off < end {
        if off + 8 > end {
            bail!("directory entry runs past block end");
        }
        let rec_len = rec_len_of(buf, off, bs);
        let name_len = if ft {
            buf[off + 6] as usize
        } else {
            r16(buf, off + 6) as usize
        };
        if rec_len < 8 || rec_len % 4 != 0 || off + rec_len > end || 8 + name_len > rec_len {
            bail!("corrupt directory entry at offset {off}");
        }
        out.push(Dirent {
            off,
            inode: r32(buf, off),
            rec_len,
            name_len,
            ftype: if ft { buf[off + 7] } else { 0 },
            name: buf[off + 8..off + 8 + name_len].to_vec(),
        });
        off += rec_len;
    }
    Ok(out)
}

pub fn set_leaf_csum(fs: &Fs, seed: u32, buf: &mut [u8]) {
    if !fs.metadata_csum() || !has_leaf_tail(buf) {
        return;
    }
    let n = buf.len();
    let c = crc32c(seed, &buf[..n - 12]);
    w32(buf, n - 4, c);
}

/// htree info: where the count/limit header sits in a dx block.
fn dx_count_offset(buf: &[u8], is_root: bool) -> usize {
    if is_root {
        0x18 + buf[0x1D] as usize
    } else {
        8
    }
}

pub fn set_dx_csum(fs: &Fs, seed: u32, buf: &mut [u8], is_root: bool) {
    if !fs.metadata_csum() {
        return;
    }
    let co = dx_count_offset(buf, is_root);
    let limit = r16(buf, co) as usize;
    let count = r16(buf, co + 2) as usize;
    let tail = co + limit * 8;
    if tail + 8 > buf.len() {
        return;
    }
    let c = crc32c(seed, &buf[..co + count * 8]);
    let c = crc32c(c, &buf[tail..tail + 4]);
    let c = crc32c(c, &[0u8; 4]); // dt_checksum itself, as zero
    w32(buf, tail + 4, c);
}

/// Logical block numbers of htree interior nodes (excluding the root, lblk 0).
pub fn dx_node_lblks(fs: &mut Fs, map: &BlockMap) -> Result<HashSet<u64>> {
    let mut nodes = HashSet::new();
    let Some(p0) = map.lookup(0) else {
        return Ok(nodes);
    };
    let root = fs.read_block(p0)?;
    let levels = root[0x1E] as u32;
    if levels == 0 {
        return Ok(nodes);
    }
    let co = dx_count_offset(&root, true);
    let mut frontier: Vec<u64> = dx_children(&root, co);
    for _ in 0..levels {
        let mut next = Vec::new();
        for l in frontier {
            if !nodes.insert(l) {
                continue;
            }
            let p = map
                .lookup(l)
                .ok_or_else(|| anyhow!("htree node is not mapped"))?;
            let b = fs.read_block(p)?;
            next.extend(dx_children(&b, 8));
        }
        frontier = next;
    }
    Ok(nodes)
}

fn dx_children(buf: &[u8], co: usize) -> Vec<u64> {
    let count = r16(buf, co + 2) as usize;
    let mut v = Vec::with_capacity(count);
    for i in 0..count {
        let e = co + i * 8;
        v.push((r32(buf, e + 4) & 0x0FFF_FFFF) as u64);
    }
    v
}

pub fn is_indexed(fs: &Fs, inode: &Inode) -> bool {
    fs.has_compat(COMPAT_DIR_INDEX) && inode.flags() & IFL_INDEX != 0
}

/// Rewrite inode numbers inside one directory, and/or re-checksum all of its
/// blocks for a new directory inode number. Returns number of entries changed.
pub fn rewrite_dir(
    fs: &mut Fs,
    dir_ino: u32,
    inode: &Inode,
    map: &BlockMap,
    remap: &HashMap<u32, u32>,
    reseed: bool,
) -> Result<u64> {
    let seed = fs.inode_seed(dir_ino, inode.generation());
    let indexed = is_indexed(fs, inode);
    let nodes = if indexed {
        dx_node_lblks(fs, map)?
    } else {
        HashSet::new()
    };
    let nblocks = inode.size().div_ceil(fs.bs);
    let mut changed = 0;
    for r in &map.runs {
        for i in 0..r.len {
            let l = r.lblk + i;
            if l >= nblocks {
                continue;
            }
            let p = r.pblk + i;
            let mut buf = fs.read_block(p)?;
            let mut dirty = reseed;
            if indexed && l == 0 {
                for off in [0usize, 12] {
                    let ino = r32(&buf, off);
                    if let Some(&n) = remap.get(&ino) {
                        w32(&mut buf, off, n);
                        dirty = true;
                        changed += 1;
                    }
                }
                if dirty {
                    set_dx_csum(fs, seed, &mut buf, true);
                }
            } else if indexed && nodes.contains(&l) {
                if dirty {
                    set_dx_csum(fs, seed, &mut buf, false);
                }
            } else {
                let ents = parse_leaf(fs, &buf)
                    .map_err(|e| anyhow!("directory inode {dir_ino}, block {l}: {e}"))?;
                for d in ents {
                    if let Some(&n) = remap.get(&d.inode) {
                        w32(&mut buf, d.off, n);
                        dirty = true;
                        changed += 1;
                    }
                }
                if dirty {
                    set_leaf_csum(fs, seed, &mut buf);
                }
            }
            if dirty {
                fs.write_block(p, &buf)?;
            }
        }
    }
    Ok(changed)
}

/// All (name, inode, ftype) entries of a directory (linear scan, ignores htree).
pub fn list_dir(fs: &mut Fs, dir_ino: u32) -> Result<Vec<(Vec<u8>, u32, u8, u64, usize)>> {
    let inode = fs.read_inode(dir_ino)?;
    if !inode.is_dir() {
        bail!("inode {dir_ino} is not a directory");
    }
    let map = read_map(fs, dir_ino, &inode)?;
    let indexed = is_indexed(fs, &inode);
    let nodes = if indexed {
        dx_node_lblks(fs, &map)?
    } else {
        HashSet::new()
    };
    let mut out = Vec::new();
    for r in &map.runs {
        for i in 0..r.len {
            let l = r.lblk + i;
            if indexed && nodes.contains(&l) {
                continue;
            }
            let buf = fs.read_block(r.pblk + i)?;
            let ents = if indexed && l == 0 {
                // "." and ".." only
                let mut v = Vec::new();
                for off in [0usize, 12] {
                    let nl = buf[off + 6] as usize;
                    v.push(Dirent {
                        off,
                        inode: r32(&buf, off),
                        rec_len: 12,
                        name_len: nl,
                        ftype: buf[off + 7],
                        name: buf[off + 8..off + 8 + nl].to_vec(),
                    });
                }
                v
            } else {
                parse_leaf(fs, &buf)?
            };
            for d in ents {
                if d.inode != 0 {
                    out.push((d.name, d.inode, d.ftype, l, d.off));
                }
            }
        }
    }
    Ok(out)
}

pub fn lookup(fs: &mut Fs, dir_ino: u32, name: &[u8]) -> Result<Option<(u32, u64, usize)>> {
    Ok(list_dir(fs, dir_ino)?
        .into_iter()
        .find(|e| e.0 == name)
        .map(|e| (e.1, e.3, e.4)))
}

pub fn resolve_path(fs: &mut Fs, path: &str) -> Result<Option<u32>> {
    let mut cur = ROOT_INO;
    for comp in path.split('/').filter(|c| !c.is_empty()) {
        match lookup(fs, cur, comp.as_bytes())? {
            Some((ino, _, _)) => cur = ino,
            None => return Ok(None),
        }
    }
    Ok(Some(cur))
}

/// Point an existing entry (found via `lookup`) at another inode.
pub fn set_entry_inode(
    fs: &mut Fs,
    dir_ino: u32,
    lblk: u64,
    off: usize,
    new_ino: u32,
) -> Result<()> {
    let inode = fs.read_inode(dir_ino)?;
    let map = read_map(fs, dir_ino, &inode)?;
    let p = map
        .lookup(lblk)
        .ok_or_else(|| anyhow!("directory block not mapped"))?;
    let mut buf = fs.read_block(p)?;
    w32(&mut buf, off, new_ino);
    let seed = fs.inode_seed(dir_ino, inode.generation());
    if is_indexed(fs, &inode) && lblk == 0 {
        set_dx_csum(fs, seed, &mut buf, true);
    } else {
        set_leaf_csum(fs, seed, &mut buf);
    }
    fs.write_block(p, &buf)
}

fn entry_size(name_len: usize) -> usize {
    (8 + name_len + 3) & !3
}

/// Try to place an entry inside a leaf block. Returns true on success.
fn insert_into_leaf(fs: &Fs, buf: &mut [u8], name: &[u8], ino: u32, ftype: u8) -> Result<bool> {
    let need = entry_size(name.len());
    let ents = parse_leaf(fs, buf)?;
    for d in ents {
        let used = if d.inode == 0 {
            0
        } else {
            entry_size(d.name_len)
        };
        if d.rec_len >= used + need {
            let (pos, len) = if d.inode == 0 {
                (d.off, d.rec_len)
            } else {
                w16(buf, d.off + 4, used as u16);
                (d.off + used, d.rec_len - used)
            };
            w32(buf, pos, ino);
            w16(buf, pos + 4, len as u16);
            if has_filetype(fs) {
                buf[pos + 6] = name.len() as u8;
                buf[pos + 7] = ftype;
            } else {
                w16(buf, pos + 6, name.len() as u16);
            }
            buf[pos + 8..pos + 8 + name.len()].copy_from_slice(name);
            for b in &mut buf[pos + 8 + name.len()..pos + need.min(len)] {
                *b = 0;
            }
            return Ok(true);
        }
    }
    Ok(false)
}

fn empty_leaf(fs: &Fs) -> Vec<u8> {
    let bs = fs.bs as usize;
    let mut b = vec![0u8; bs];
    let reclen = if fs.metadata_csum() { bs - 12 } else { bs };
    w16(&mut b, 4, reclen as u16);
    if fs.metadata_csum() {
        put_leaf_tail(&mut b);
    }
    b
}

fn put_leaf_tail(b: &mut [u8]) {
    let n = b.len();
    w32(b, n - 12, 0);
    w16(b, n - 8, 12);
    b[n - 6] = 0;
    b[n - 5] = 0xDE;
    w32(b, n - 4, 0);
}

/// Add a directory entry `name` → `ino`. Handles htree directories by
/// inserting into the right leaf, or by converting the directory to a plain
/// linear one when that leaf is full.
pub fn add_entry(
    fs: &mut Fs,
    dir_ino: u32,
    name: &[u8],
    ino: u32,
    ftype: u8,
    al: &mut Allocator,
) -> Result<()> {
    if name.is_empty() || name.len() > 255 {
        bail!("invalid file name");
    }
    let mut dinode = fs.read_inode(dir_ino)?;
    let mut map = read_map(fs, dir_ino, &dinode)?;
    let seed = fs.inode_seed(dir_ino, dinode.generation());

    if is_indexed(fs, &dinode) {
        let force_deindex = std::env::var_os("DISKMAN_TEST_DEINDEX").is_some();
        if let Some(leaf_l) = if force_deindex {
            None
        } else {
            htree_find_leaf(fs, &dinode, &map, name)?
        } {
            let p = map
                .lookup(leaf_l)
                .ok_or_else(|| anyhow!("htree leaf not mapped"))?;
            let mut buf = fs.read_block(p)?;
            if insert_into_leaf(fs, &mut buf, name, ino, ftype)? {
                set_leaf_csum(fs, seed, &mut buf);
                fs.write_block(p, &buf)?;
                touch_dir(fs, dir_ino, &mut dinode)?;
                return Ok(());
            }
        }
        // Leaf full (or htree unreadable): drop the index, keep all entries.
        deindex(fs, dir_ino, &mut dinode, &map)?;
    }

    // Linear directory: first block with room.
    for r in &map.runs {
        for i in 0..r.len {
            let p = r.pblk + i;
            let mut buf = fs.read_block(p)?;
            if insert_into_leaf(fs, &mut buf, name, ino, ftype)? {
                set_leaf_csum(fs, seed, &mut buf);
                fs.write_block(p, &buf)?;
                touch_dir(fs, dir_ino, &mut dinode)?;
                return Ok(());
            }
        }
    }
    // Append a block.
    let nb = dinode.size() / fs.bs;
    let newb = al
        .alloc_one()
        .ok_or_else(|| anyhow!("no free space for directory block"))?;
    let mut buf = empty_leaf(fs);
    if !insert_into_leaf(fs, &mut buf, name, ino, ftype)? {
        bail!("cannot insert directory entry");
    }
    set_leaf_csum(fs, seed, &mut buf);
    fs.write_block(newb, &buf)?;
    let old_meta = map.meta.clone();
    map.runs.push(Run {
        lblk: nb,
        pblk: newb,
        len: 1,
        uninit: false,
    });
    let new_meta = write_map(fs, dir_ino, &mut dinode, &map.runs, al)?;
    for b in &old_meta {
        al.release(*b, 1);
    }
    fs.add_iblocks(
        &mut dinode,
        1 + new_meta.len() as i64 - old_meta.len() as i64,
    );
    dinode.set_size((nb + 1) * fs.bs);
    touch_dir(fs, dir_ino, &mut dinode)
}

fn touch_dir(fs: &mut Fs, dir_ino: u32, dinode: &mut Inode) -> Result<()> {
    let now = Fs::now();
    w32(&mut dinode.raw, 0xC, now); // ctime
    w32(&mut dinode.raw, 0x10, now); // mtime
    fs.write_inode(dir_ino, dinode)
}

fn htree_find_leaf(
    fs: &mut Fs,
    dinode: &Inode,
    map: &BlockMap,
    name: &[u8],
) -> Result<Option<u64>> {
    let Some(p0) = map.lookup(0) else {
        return Ok(None);
    };
    let root = fs.read_block(p0)?;
    let mut ver = root[0x1C];
    if ver <= 2 && fs.sb_u32(0x160) & 0x2 != 0 {
        ver += 3;
    }
    if dinode.flags() & 0x4000_0000 != 0 {
        // casefolded directory: hashing needs Unicode tables we don't carry
        return Ok(None);
    }
    let (hash, _) = dirhash(ver, name, &fs.hash_seed());
    let levels = root[0x1E] as u32;
    let mut buf = root;
    let mut co = dx_count_offset(&buf, true);
    for level in 0..=levels {
        let count = r16(&buf, co + 2) as usize;
        if count == 0 {
            return Ok(None);
        }
        let mut pick = (r32(&buf, co + 4) & 0x0FFF_FFFF) as u64;
        for i in 1..count {
            let e = co + i * 8;
            if r32(&buf, e) <= hash {
                pick = (r32(&buf, e + 4) & 0x0FFF_FFFF) as u64;
            } else {
                break;
            }
        }
        if level == levels {
            return Ok(Some(pick));
        }
        let p = map
            .lookup(pick)
            .ok_or_else(|| anyhow!("htree node not mapped"))?;
        buf = fs.read_block(p)?;
        co = 8;
    }
    Ok(None)
}

/// Turn an htree directory into a plain linear one (all leaves are kept).
fn deindex(fs: &mut Fs, dir_ino: u32, dinode: &mut Inode, map: &BlockMap) -> Result<()> {
    let seed = fs.inode_seed(dir_ino, dinode.generation());
    let nodes = dx_node_lblks(fs, map)?;
    let bs = fs.bs as usize;
    let end = if fs.metadata_csum() { bs - 12 } else { bs };
    // Root block: keep "." and "..", make ".." span the rest.
    let p0 = map
        .lookup(0)
        .ok_or_else(|| anyhow!("directory has no first block"))?;
    let mut root = fs.read_block(p0)?;
    let dotdot_nl = root[12 + 6] as usize;
    w16(&mut root, 12 + 4, (end - 12) as u16);
    for b in &mut root[12 + 8 + dotdot_nl..] {
        *b = 0;
    }
    if fs.metadata_csum() {
        put_leaf_tail(&mut root);
        set_leaf_csum(fs, seed, &mut root);
    }
    fs.write_block(p0, &root)?;
    for l in nodes {
        let p = map
            .lookup(l)
            .ok_or_else(|| anyhow!("htree node not mapped"))?;
        let mut b = empty_leaf(fs);
        set_leaf_csum(fs, seed, &mut b);
        fs.write_block(p, &b)?;
    }
    dinode.set_flags(dinode.flags() & !IFL_INDEX);
    fs.write_inode(dir_ino, dinode)
}
