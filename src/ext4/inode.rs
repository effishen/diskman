// SPDX-License-Identifier: GPL-3.0-or-later
//! Reading and (re)building inode block maps: extent trees and the classic
//! direct/indirect/double/triple map.

use super::alloc::Allocator;
use super::fs::{Fs, Inode};
use super::raw::*;
use super::*;
use anyhow::{Result, anyhow, bail};
use std::collections::BTreeMap;

pub const EXT_MAGIC: u16 = 0xF30A;
const MAX_INIT_LEN: u64 = 32768;
const MAX_UNINIT_LEN: u64 = 32767;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Run {
    pub lblk: u64,
    pub pblk: u64,
    pub len: u64,
    pub uninit: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapKind {
    None,
    Extent,
    Indirect,
}

#[derive(Clone, Debug)]
pub struct BlockMap {
    pub kind: MapKind,
    pub runs: Vec<Run>,
    /// Tree / indirect blocks (not data).
    pub meta: Vec<u64>,
}

impl BlockMap {
    pub fn data_blocks(&self) -> u64 {
        self.runs.iter().map(|r| r.len).sum()
    }
    /// Map a logical block to its physical block (if mapped).
    pub fn lookup(&self, lblk: u64) -> Option<u64> {
        // runs are sorted by lblk
        let idx = self.runs.partition_point(|r| r.lblk + r.len <= lblk);
        let r = self.runs.get(idx)?;
        if lblk >= r.lblk && lblk < r.lblk + r.len {
            Some(r.pblk + (lblk - r.lblk))
        } else {
            None
        }
    }
}

/// Merge adjacent runs that are physically and logically contiguous.
pub fn merge_runs(runs: &mut Vec<Run>) {
    runs.sort_by_key(|r| r.lblk);
    let mut out: Vec<Run> = Vec::with_capacity(runs.len());
    for r in runs.drain(..) {
        if r.len == 0 {
            continue;
        }
        if let Some(l) = out.last_mut() {
            if l.lblk + l.len == r.lblk && l.pblk + l.len == r.pblk && l.uninit == r.uninit {
                l.len += r.len;
                continue;
            }
        }
        out.push(r);
    }
    *runs = out;
}

pub fn read_map(fs: &mut Fs, ino: u32, inode: &Inode) -> Result<BlockMap> {
    if !inode.has_block_map() && !(ino == RESIZE_INO) {
        return Ok(BlockMap {
            kind: MapKind::None,
            runs: vec![],
            meta: vec![],
        });
    }
    let total = fs.blocks_count();
    if inode.flags() & IFL_EXTENTS != 0 {
        let mut m = BlockMap {
            kind: MapKind::Extent,
            runs: vec![],
            meta: vec![],
        };
        let root = inode.i_block().to_vec();
        let seed = fs.inode_seed(ino, inode.generation());
        walk_extent_node(fs, &root, None, 4, &mut m, total, seed, 0)?;
        // Runs come out in tree order; verify monotonic.
        for w in m.runs.windows(2) {
            if w[0].lblk + w[0].len > w[1].lblk {
                bail!("inode {ino}: overlapping extents");
            }
        }
        Ok(m)
    } else {
        let mut m = BlockMap {
            kind: MapKind::Indirect,
            runs: vec![],
            meta: vec![],
        };
        let ib = inode.i_block().to_vec();
        let apb = fs.bs / 4;
        for i in 0..12 {
            let p = r32(&ib, i * 4) as u64;
            if p != 0 {
                check_blk(p, total, ino)?;
                push_block(&mut m.runs, i as u64, p);
            }
        }
        let mut base = 12u64;
        for level in 1..=3u32 {
            let p = r32(&ib, (11 + level as usize) * 4) as u64;
            let span = apb.pow(level);
            if p != 0 {
                walk_indirect(fs, p, level, base, &mut m, total, ino)?;
            }
            base += span;
        }
        Ok(m)
    }
}

fn check_blk(p: u64, total: u64, ino: u32) -> Result<()> {
    if p >= total || p == 0 {
        bail!("inode {ino}: block pointer {p} out of range");
    }
    Ok(())
}

fn push_block(runs: &mut Vec<Run>, l: u64, p: u64) {
    if let Some(r) = runs.last_mut() {
        if r.lblk + r.len == l && r.pblk + r.len == p {
            r.len += 1;
            return;
        }
    }
    runs.push(Run {
        lblk: l,
        pblk: p,
        len: 1,
        uninit: false,
    });
}

fn walk_indirect(
    fs: &mut Fs,
    blk: u64,
    level: u32,
    base: u64,
    m: &mut BlockMap,
    total: u64,
    ino: u32,
) -> Result<()> {
    check_blk(blk, total, ino)?;
    m.meta.push(blk);
    let buf = fs.read_block(blk)?;
    let apb = fs.bs / 4;
    let child_span = apb.pow(level - 1);
    for i in 0..apb {
        let p = r32(&buf, (i * 4) as usize) as u64;
        if p == 0 {
            continue;
        }
        let l = base + i * child_span;
        if level == 1 {
            check_blk(p, total, ino)?;
            push_block(&mut m.runs, l, p);
        } else {
            walk_indirect(fs, p, level - 1, l, m, total, ino)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn walk_extent_node(
    fs: &mut Fs,
    node: &[u8],
    expect_depth: Option<u16>,
    root_max: u16,
    m: &mut BlockMap,
    total: u64,
    seed: u32,
    nest: u32,
) -> Result<()> {
    if nest > 6 {
        bail!("extent tree too deep");
    }
    if r16(node, 0) != EXT_MAGIC {
        bail!("bad extent header magic");
    }
    let entries = r16(node, 2) as usize;
    let max = r16(node, 4) as usize;
    let depth = r16(node, 6);
    if let Some(d) = expect_depth {
        if d != depth {
            bail!("extent tree depth mismatch");
        }
    }
    let cap = if expect_depth.is_none() {
        root_max as usize
    } else {
        (node.len() - 12) / 12
    };
    if entries > max || max > cap {
        bail!("bad extent header counts");
    }
    for i in 0..entries {
        let e = &node[12 + i * 12..24 + i * 12];
        if depth == 0 {
            let lblk = r32(e, 0) as u64;
            let mut len = r16(e, 4) as u64;
            let uninit = len > MAX_INIT_LEN;
            if uninit {
                len -= MAX_INIT_LEN;
            }
            let pblk = r32(e, 8) as u64 | ((r16(e, 6) as u64) << 32);
            if len == 0 || pblk == 0 || pblk + len > total {
                bail!("extent ({lblk},{pblk},{len}) out of range");
            }
            m.runs.push(Run {
                lblk,
                pblk,
                len,
                uninit,
            });
        } else {
            let child = r32(e, 4) as u64 | ((r16(e, 8) as u64) << 32);
            if child == 0 || child >= total {
                bail!("extent index points outside filesystem");
            }
            m.meta.push(child);
            let buf = fs.read_block(child)?;
            if fs.metadata_csum() {
                let cmax = r16(&buf, 4) as usize;
                let toff = 12 + cmax * 12;
                if toff + 4 <= buf.len() && r32(&buf, toff) != crc32c(seed, &buf[..toff]) {
                    fs.warnings.push(format!(
                        "extent block {child} has a bad checksum (will be rewritten)"
                    ));
                }
            }
            walk_extent_node(
                fs,
                &buf,
                Some(depth - 1),
                root_max,
                m,
                total,
                seed,
                nest + 1,
            )?;
        }
    }
    Ok(())
}

/// Recompute the checksum tails of all extent tree blocks of an inode
/// (needed when the inode number or generation changes).
pub fn rechecksum_extent_tree(fs: &mut Fs, ino: u32, inode: &Inode, meta: &[u64]) -> Result<()> {
    if !fs.metadata_csum() || inode.flags() & IFL_EXTENTS == 0 {
        return Ok(());
    }
    let seed = fs.inode_seed(ino, inode.generation());
    for &b in meta {
        let mut buf = fs.read_block(b)?;
        let max = r16(&buf, 4) as usize;
        let toff = 12 + max * 12;
        let c = crc32c(seed, &buf[..toff]);
        w32(&mut buf, toff, c);
        fs.write_block(b, &buf)?;
    }
    Ok(())
}

/// Write a new block map for `inode` (in memory; caller writes the inode).
/// Allocates new tree/indirect blocks from `al` and returns them. The caller
/// is responsible for releasing the old meta blocks and fixing i_blocks.
pub fn write_map(
    fs: &mut Fs,
    ino: u32,
    inode: &mut Inode,
    runs: &[Run],
    al: &mut Allocator,
) -> Result<Vec<u64>> {
    let mut runs = runs.to_vec();
    merge_runs(&mut runs);
    if inode.flags() & IFL_EXTENTS != 0 {
        build_extents(fs, ino, inode, &runs, al)
    } else {
        build_indirect(fs, inode, &runs, al)
    }
}

fn build_extents(
    fs: &mut Fs,
    ino: u32,
    inode: &mut Inode,
    runs: &[Run],
    al: &mut Allocator,
) -> Result<Vec<u64>> {
    // Split into legal extents.
    let mut ext: Vec<Run> = Vec::new();
    for r in runs {
        let maxl = if r.uninit {
            MAX_UNINIT_LEN
        } else {
            MAX_INIT_LEN
        };
        let mut off = 0;
        while off < r.len {
            let n = (r.len - off).min(maxl);
            ext.push(Run {
                lblk: r.lblk + off,
                pblk: r.pblk + off,
                len: n,
                uninit: r.uninit,
            });
            off += n;
        }
    }
    if let Some(l) = ext.last() {
        if l.lblk + l.len > (1u64 << 32) {
            bail!("logical block beyond 2^32");
        }
    }
    let per = ((fs.bs - 12) / 12) as usize;
    let seed = fs.inode_seed(ino, inode.generation());
    let mut new_meta = Vec::new();

    fn leaf_entry(r: &Run) -> [u8; 12] {
        let mut e = [0u8; 12];
        w32(&mut e, 0, r.lblk as u32);
        w16(
            &mut e,
            4,
            if r.uninit {
                (r.len + MAX_INIT_LEN) as u16
            } else {
                r.len as u16
            },
        );
        w16(&mut e, 6, (r.pblk >> 32) as u16);
        w32(&mut e, 8, r.pblk as u32);
        e
    }
    fn index_entry(lblk: u64, blk: u64) -> [u8; 12] {
        let mut e = [0u8; 12];
        w32(&mut e, 0, lblk as u32);
        w32(&mut e, 4, blk as u32);
        w16(&mut e, 8, (blk >> 32) as u16);
        e
    }
    fn header(buf: &mut [u8], entries: usize, max: usize, depth: u16) {
        w16(buf, 0, EXT_MAGIC);
        w16(buf, 2, entries as u16);
        w16(buf, 4, max as u16);
        w16(buf, 6, depth);
        w32(buf, 8, 0);
    }

    // level: Vec<(first lblk, entry bytes)>
    let mut level: Vec<(u64, [u8; 12])> = ext.iter().map(|r| (r.lblk, leaf_entry(r))).collect();
    let mut depth: u16 = 0;
    while level.len() > 4 {
        let mut next = Vec::new();
        for chunk in level.chunks(per) {
            let b = al
                .alloc_one()
                .ok_or_else(|| anyhow!("out of space while building extent tree"))?;
            new_meta.push(b);
            let mut buf = vec![0u8; fs.bs as usize];
            header(&mut buf, chunk.len(), per, depth);
            for (i, (_, e)) in chunk.iter().enumerate() {
                buf[12 + i * 12..24 + i * 12].copy_from_slice(e);
            }
            if fs.metadata_csum() {
                let toff = 12 + per * 12;
                let c = crc32c(seed, &buf[..toff]);
                w32(&mut buf, toff, c);
            }
            fs.write_block(b, &buf)?;
            next.push((chunk[0].0, index_entry(chunk[0].0, b)));
        }
        level = next;
        depth += 1;
        if depth > 5 {
            bail!("extent tree would be too deep");
        }
    }
    // Index entries in a non-leaf level must start at the first logical block
    // covered; the root's first index conventionally starts at 0.
    let ib = inode.i_block_mut();
    ib.fill(0);
    header(ib, level.len(), 4, depth);
    for (i, (_, e)) in level.iter().enumerate() {
        ib[12 + i * 12..24 + i * 12].copy_from_slice(e);
    }
    Ok(new_meta)
}

fn build_indirect(
    fs: &mut Fs,
    inode: &mut Inode,
    runs: &[Run],
    al: &mut Allocator,
) -> Result<Vec<u64>> {
    let mut map: BTreeMap<u64, u64> = BTreeMap::new();
    for r in runs {
        if r.uninit {
            bail!("uninitialized extents cannot be stored in an indirect map");
        }
        for i in 0..r.len {
            map.insert(r.lblk + i, r.pblk + i);
        }
    }
    let apb = fs.bs / 4;
    let mut new_meta = Vec::new();
    let mut ib = vec![0u8; 60];
    for i in 0..12u64 {
        if let Some(&p) = map.get(&i) {
            if p >> 32 != 0 {
                bail!("block number too large for indirect map");
            }
            w32(&mut ib, (i * 4) as usize, p as u32);
        }
    }
    let mut base = 12u64;
    for level in 1..=3u32 {
        let span = apb.pow(level);
        if let Some(b) = build_ind_level(fs, &map, level, base, apb, al, &mut new_meta)? {
            w32(&mut ib, (11 + level as usize) * 4, b as u32);
        }
        base += span;
    }
    if let Some((&last, _)) = map.iter().next_back() {
        if last >= base {
            bail!("file too large for indirect map");
        }
    }
    inode.i_block_mut().copy_from_slice(&ib);
    Ok(new_meta)
}

fn build_ind_level(
    fs: &mut Fs,
    map: &BTreeMap<u64, u64>,
    level: u32,
    base: u64,
    apb: u64,
    al: &mut Allocator,
    new_meta: &mut Vec<u64>,
) -> Result<Option<u64>> {
    let span = apb.pow(level);
    if map.range(base..base + span).next().is_none() {
        return Ok(None);
    }
    let blk = al
        .alloc_one()
        .ok_or_else(|| anyhow!("out of space while building indirect map"))?;
    new_meta.push(blk);
    let mut buf = vec![0u8; fs.bs as usize];
    let child = apb.pow(level - 1);
    for i in 0..apb {
        let cb = base + i * child;
        let ptr = if level == 1 {
            map.get(&cb).copied()
        } else {
            build_ind_level(fs, map, level - 1, cb, apb, al, new_meta)?
        };
        if let Some(p) = ptr {
            w32(&mut buf, (i * 4) as usize, p as u32);
        }
    }
    fs.write_block(blk, &buf)?;
    Ok(Some(blk))
}
