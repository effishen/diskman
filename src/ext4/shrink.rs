// SPDX-License-Identifier: GPL-3.0-or-later
//! Offline filesystem shrinking (the resize2fs part of PiShrink).

use super::alloc::{Allocator, Bitset};
use super::dir::rewrite_dir;
use super::fs::{Fs, Inode};
use super::inode::{BlockMap, MapKind, Run, merge_runs, rechecksum_extent_tree, write_map};
use super::raw::*;
use super::scan::Scan;
use super::*;
use anyhow::{Result, anyhow, bail};
use std::collections::{BTreeSet, HashMap, HashSet};

const ORPHAN_BLOCK_MAGIC: u32 = 0x0B10_CA04;

/// Reserved-GDT count after shrinking to `groups` (resize2fs keeps the total
/// GDT+reserved region the same size, capped at blocksize/4).
pub fn new_reserved_gdt(fs: &Fs, groups: u64) -> u64 {
    if !fs.has_compat(COMPAT_RESIZE_INODE) {
        return 0;
    }
    let old_desc = fs.desc_blocks() as i64;
    let new_desc = fs.desc_blocks_for(groups) as i64;
    let v = fs.reserved_gdt() as i64 + (old_desc - new_desc);
    v.clamp(0, (fs.bs / 4) as i64) as u64
}

/// Blocks owned by inodes (data + map blocks + xattr blocks), i.e. everything
/// in use that isn't group metadata.
fn owned_blocks(s: &Scan) -> u64 {
    let mut n: u64 = s.xattr.len() as u64;
    for r in s.recs.values() {
        n += r.map.data_blocks() + r.map.meta.len() as u64;
    }
    n
}

fn needed_inode_groups(fs: &Fs, s: &Scan) -> u64 {
    let first = fs.first_ino() as u64;
    let nonres = s.recs.keys().filter(|&&i| i as u64 >= first).count() as u64;
    ((first - 1) + nonres).div_ceil(fs.ipg).max(1)
}

/// The smallest block count we can safely shrink to (like `resize2fs -P`).
pub fn min_size(fs: &Fs, s: &Scan) -> u64 {
    let owned = owned_blocks(s);
    let slack = (owned / 64).min(32768) + 256;
    let itb = fs.itable_blocks();
    let total = fs.blocks_count();
    let mut g = needed_inode_groups(fs, s);
    loop {
        let res = new_reserved_gdt(fs, g);
        let mut overhead = 0;
        for k in 0..g {
            overhead += fs.backup_region(k, g, res) + 2 + itb;
        }
        let need = fs.fdb + overhead + owned + slack;
        let last_start = fs.group_first_block(g - 1);
        let last_min = last_start + fs.backup_region(g - 1, g, res) + 2 + itb + 64;
        let n = need.max(if g > 1 { last_min } else { 0 });
        if n <= fs.fdb + g * fs.bpg || g >= fs.ngroups {
            return n.min(total);
        }
        g += 1;
    }
}

fn list_backups(fs: &Fs, groups: u64) -> Vec<u64> {
    (1..groups).filter(|&g| fs.has_super(g)).collect()
}

pub fn shrink(fs: &mut Fs, mut s: Scan, new_blocks: u64, log: &dyn Reporter) -> Result<()> {
    let old_total = fs.blocks_count();
    if new_blocks >= old_total {
        bail!("new size is not smaller than the current size");
    }
    let n = new_blocks;
    let groups = (n - fs.fdb).div_ceil(fs.bpg);
    let ipg = fs.ipg;
    let itb = fs.itable_blocks();
    let inode_limit = (groups * ipg) as u32;
    let new_res = new_reserved_gdt(fs, groups);
    let first_ino = fs.first_ino();
    log.verbose(&format!(
        "shrink: {old_total} -> {n} blocks, {} -> {groups} groups, reserved GDT {} -> {new_res}",
        fs.ngroups,
        fs.reserved_gdt()
    ));

    // --- usage of the new filesystem --------------------------------------
    let mut used = Bitset::new(old_total);
    if fs.fdb > 0 {
        used.set_range(0, fs.fdb);
    }
    for g in 0..groups {
        let br = fs.backup_region(g, groups, new_res);
        if br > 0 {
            used.set_range(fs.group_first_block(g), br);
        }
        let bb = fs.gd_block_bitmap(g);
        let ibm = fs.gd_inode_bitmap(g);
        let it = fs.gd_inode_table(g);
        used.set(bb);
        used.set(ibm);
        used.set_range(it, itb);
    }
    for r in s.recs.values() {
        for run in &r.map.runs {
            used.set_range(run.pblk, run.len);
        }
        for &b in &r.map.meta {
            used.set(b);
        }
    }
    for &b in s.xattr.keys() {
        used.set(b);
    }
    let mut al = Allocator::new(used, fs.fdb, n);

    // --- 1. group metadata that lies beyond the new end --------------------
    for g in 0..groups {
        let it = fs.gd_inode_table(g);
        if it + itb > n {
            let dst = al
                .alloc_contig(itb)
                .ok_or_else(|| anyhow!("no contiguous space for the inode table of group {g}"))?;
            fs.copy_blocks(it, dst, itb)?;
            al.release(it, itb);
            fs.set_gd_inode_table(g, dst);
            log.verbose(&format!("moved inode table of group {g}: {it} -> {dst}"));
        }
        let bb = fs.gd_block_bitmap(g);
        if bb >= n {
            let d = al.alloc_one().ok_or_else(|| anyhow!("out of space"))?;
            al.release(bb, 1);
            fs.set_gd_block_bitmap(g, d);
        }
        let ibm = fs.gd_inode_bitmap(g);
        if ibm >= n {
            let d = al.alloc_one().ok_or_else(|| anyhow!("out of space"))?;
            al.release(ibm, 1);
            fs.set_gd_inode_bitmap(g, d);
        }
    }

    // --- 2. inode renumbering plan -----------------------------------------
    let movers: Vec<u32> = s
        .recs
        .keys()
        .copied()
        .filter(|&i| i > inode_limit)
        .collect();
    let mut remap: HashMap<u32, u32> = HashMap::new();
    if !movers.is_empty() {
        if fs.has_compat(0x800) {
            bail!("the filesystem uses stable_inodes; inodes cannot be renumbered");
        }
        let mut cand = (first_ino..=inode_limit).filter(|i| !s.recs.contains_key(i));
        for &m in &movers {
            let t = cand
                .next()
                .ok_or_else(|| anyhow!("not enough free inodes in the shrunk filesystem"))?;
            remap.insert(m, t);
        }
        log.info(&format!("Renumbering {} inode(s)", movers.len()));
        // Zero never-initialised inode table slots we are about to start using.
        let mut new_hw: HashMap<u64, u64> = HashMap::new();
        for &t in remap.values() {
            let g = (t as u64 - 1) / ipg;
            let idx = (t as u64 - 1) % ipg + 1;
            let e = new_hw.entry(g).or_insert(0);
            *e = (*e).max(idx);
        }
        for (&g, &hw) in &new_hw {
            let flags = fs.gd_flags(g);
            let old_hw = if fs.gdt_csum() && flags & BG_INODE_UNINIT != 0 {
                0
            } else {
                ipg - fs.gd_itable_unused(g).min(ipg)
            };
            if hw > old_hw && (flags & BG_INODE_ZEROED == 0 || flags & BG_INODE_UNINIT != 0) {
                let zero = vec![0u8; fs.isize];
                for idx in old_hw..hw {
                    let ino = (g * ipg + idx + 1) as u32;
                    if !s.recs.contains_key(&ino) {
                        let off = fs.inode_offset(ino);
                        fs.dev.write_at(off, &zero)?;
                    }
                }
            }
        }
    }
    let newnum = |i: u32| -> u32 { *remap.get(&i).unwrap_or(&i) };

    // --- 3. move data ------------------------------------------------------
    let mut dirty: HashSet<u32> = HashSet::new();
    let to_move: u64 = s
        .recs
        .values()
        .map(|r| r.map.runs.iter().map(|x| run_beyond(x, n)).sum::<u64>())
        .sum();
    let mut moved: u64 = 0;
    let keys: Vec<u32> = s.recs.keys().copied().collect();
    for ino in keys {
        if log.cancelled() {
            bail!("cancelled");
        }
        let new_ino = newnum(ino);
        let rec = s.recs.get_mut(&ino).unwrap();
        if ino == RESIZE_INO {
            if let Some(&d) = rec.map.meta.first() {
                if d >= n {
                    let nd = al.alloc_one().ok_or_else(|| anyhow!("out of space"))?;
                    al.release(d, 1);
                    w32(rec.inode.i_block_mut(), 13 * 4, nd as u32);
                    rec.map.meta = vec![nd];
                    dirty.insert(ino);
                }
            }
            continue;
        }
        let needs =
            rec.map.runs.iter().any(|r| r.pblk + r.len > n) || rec.map.meta.iter().any(|&b| b >= n);
        if needs && rec.map.kind != MapKind::None {
            let mut new_runs: Vec<Run> = Vec::with_capacity(rec.map.runs.len());
            for r in &rec.map.runs {
                let keep = if r.pblk >= n {
                    0
                } else {
                    (n - r.pblk).min(r.len)
                };
                if keep > 0 {
                    new_runs.push(Run {
                        lblk: r.lblk,
                        pblk: r.pblk,
                        len: keep,
                        uninit: r.uninit,
                    });
                }
                let mut off = keep;
                while off < r.len {
                    let want = r.len - off;
                    let (dst, got) = al.alloc(want).ok_or_else(|| {
                        anyhow!("ran out of space while moving data (try a larger target size)")
                    })?;
                    if !r.uninit {
                        fs.copy_blocks(r.pblk + off, dst, got)?;
                    }
                    al.release(r.pblk + off, got);
                    new_runs.push(Run {
                        lblk: r.lblk + off,
                        pblk: dst,
                        len: got,
                        uninit: r.uninit,
                    });
                    off += got;
                    moved += got;
                    log.progress(moved, to_move.max(1));
                }
            }
            merge_runs(&mut new_runs);
            let old_meta = rec.map.meta.clone();
            for &b in &old_meta {
                al.release(b, 1);
            }
            let mut inode = rec.inode.clone();
            let new_meta = write_map(fs, new_ino, &mut inode, &new_runs, &mut al)?;
            fs.add_iblocks(&mut inode, new_meta.len() as i64 - old_meta.len() as i64);
            rec.inode = inode;
            rec.map = BlockMap {
                kind: rec.map.kind,
                runs: new_runs,
                meta: new_meta,
            };
            dirty.insert(ino);
        } else if new_ino != ino && !rec.map.meta.is_empty() && rec.map.kind == MapKind::Extent {
            rechecksum_extent_tree(fs, new_ino, &rec.inode, &rec.map.meta)?;
        }
        if new_ino != ino {
            dirty.insert(ino);
        }
    }

    // --- 4. external xattr blocks -----------------------------------------
    let xkeys: Vec<(u64, Vec<u32>)> = s.xattr.iter().map(|(k, v)| (*k, v.clone())).collect();
    for (blk, owners) in xkeys {
        let reseat = blk >= n;
        if !reseat {
            continue;
        }
        let nb = al
            .alloc_one()
            .ok_or_else(|| anyhow!("out of space for xattr block"))?;
        let mut buf = fs.read_block(blk)?;
        if fs.metadata_csum() {
            w32(&mut buf, 0x10, 0);
            let c = crc32c(fs.csum_seed, &nb.to_le_bytes());
            let c = crc32c(c, &buf);
            w32(&mut buf, 0x10, c);
        }
        fs.write_block(nb, &buf)?;
        al.release(blk, 1);
        for o in owners {
            if let Some(r) = s.recs.get_mut(&o) {
                r.inode.set_file_acl(nb);
                dirty.insert(o);
            }
        }
    }

    // --- 5. directory entries ---------------------------------------------
    if !remap.is_empty() {
        log.info("Updating directory entries");
        let dirs: Vec<u32> = s
            .recs
            .iter()
            .filter(|(_, r)| r.inode.is_dir())
            .map(|(&i, _)| i)
            .collect();
        for d in dirs {
            let rec = &s.recs[&d];
            let nd = newnum(d);
            let (inode, map) = (rec.inode.clone(), rec.map.clone());
            rewrite_dir(fs, nd, &inode, &map, &remap, nd != d)?;
        }
    }

    // --- 6. orphan file block tails ---------------------------------------
    if fs.has_compat(COMPAT_ORPHAN_FILE) && fs.metadata_csum() {
        let oino = fs.sb_u32(0x280);
        if oino != 0 && (dirty.contains(&oino) || remap.contains_key(&oino)) {
            if let Some(rec) = s.recs.get(&oino) {
                let nino = newnum(oino);
                let ipob = (fs.bs as usize - 8) / 4;
                let seed = fs.inode_seed(nino, rec.inode.generation());
                for r in rec.map.runs.clone() {
                    for i in 0..r.len {
                        let p = r.pblk + i;
                        let mut buf = fs.read_block(p)?;
                        let bsz = buf.len();
                        if r32(&buf, bsz - 8) != ORPHAN_BLOCK_MAGIC {
                            continue;
                        }
                        let c = crc32c(seed, &p.to_le_bytes());
                        let c = crc32c(c, &buf[..ipob * 4]);
                        w32(&mut buf, bsz - 4, c);
                        fs.write_block(p, &buf)?;
                    }
                }
            }
        }
    }

    // --- 7. superblock inode references -----------------------------------
    for off in [0xE0usize, 0xE8, 0x240, 0x244, 0x268, 0x26C, 0x280] {
        let v = fs.sb_u32(off);
        if v != 0 {
            if let Some(&t) = remap.get(&v) {
                fs.set_sb_u32(off, t);
            } else if v > inode_limit && off == 0x268 {
                fs.set_sb_u32(off, 0);
            }
        }
    }

    // --- 8. shrink the in-memory geometry ---------------------------------
    // Write moved/changed inodes after the descriptor table is final (inode
    // tables of kept groups may have moved above).
    let old_groups = fs.ngroups;
    let pct = fs.r_blocks_count() as f64 / old_total as f64;
    fs.gd.truncate(groups as usize);
    fs.ngroups = groups;
    fs.set_blocks_count(n);
    fs.set_r_blocks_count((pct * n as f64) as u64);
    fs.set_sb_u32(0x0, inode_limit);
    if fs.has_compat(COMPAT_RESIZE_INODE) {
        fs.set_sb_u16(0xCE, new_res as u16);
    }
    fs.set_sb_u32(0x248, 0); // s_overhead_clusters: let the kernel recompute

    // Re-key records under their new numbers.
    let mut recs = std::mem::take(&mut s.recs);
    let mut final_recs = std::collections::BTreeMap::new();
    for (ino, rec) in std::mem::take(&mut recs) {
        final_recs.insert(newnum(ino), (ino, rec));
    }
    for (&nino, (oino, rec)) in final_recs.iter_mut() {
        if dirty.contains(oino) {
            let mut i = rec.inode.clone();
            fs.write_inode(nino, &mut i)?;
            rec.inode = i;
        }
    }

    // Journal inode backup in the superblock.
    let jino = fs.sb_u32(0xE0);
    if jino != 0 && fs.sb.get(0xFD) == Some(&1) {
        if let Some((_, jr)) = final_recs.get(&jino) {
            let ib = jr.inode.i_block().to_vec();
            fs.sb[0x10C..0x10C + 60].copy_from_slice(&ib);
            let size = jr.inode.size();
            fs.set_sb_u32(0x10C + 15 * 4, (size >> 32) as u32);
            fs.set_sb_u32(0x10C + 16 * 4, size as u32);
        }
    }

    // --- 9. resize inode ---------------------------------------------------
    if fs.has_compat(COMPAT_RESIZE_INODE) {
        if let Some((_, rec)) = final_recs.get_mut(&RESIZE_INO) {
            rebuild_resize_inode(fs, &mut rec.inode, &mut al)?;
        }
    }

    // --- 10. bitmaps, counters, superblock ---------------------------------
    let inode_used: BTreeSet<u32> = final_recs.keys().copied().collect();
    let dirs: HashSet<u32> = final_recs
        .iter()
        .filter(|(_, (_, r))| r.inode.is_dir())
        .map(|(&i, _)| i)
        .collect();
    write_group_state(fs, &al.used, &inode_used, &dirs)?;
    log.verbose(&format!("shrink complete: {old_groups} -> {groups} groups"));
    Ok(())
}

fn run_beyond(r: &Run, n: u64) -> u64 {
    if r.pblk + r.len <= n {
        0
    } else if r.pblk >= n {
        r.len
    } else {
        r.pblk + r.len - n
    }
}

/// Rebuild the resize inode (inode 7) for the current geometry, exactly as
/// mke2fs/resize2fs lay it out.
fn rebuild_resize_inode(fs: &mut Fs, inode: &mut Inode, al: &mut Allocator) -> Result<()> {
    let res = fs.reserved_gdt();
    let apb = fs.bs / 4;
    let mut dind = r32(inode.i_block(), 13 * 4) as u64;
    if dind == 0 {
        dind = al.alloc_one().ok_or_else(|| anyhow!("out of space"))?;
        w32(inode.i_block_mut(), 13 * 4, dind as u32);
    }
    let sb_blk = if fs.bs == 1024 && fs.fdb == 0 {
        1
    } else {
        fs.fdb
    };
    let desc = fs.desc_blocks();
    let backups = list_backups(fs, fs.ngroups);
    let mut dbuf = vec![0u8; fs.bs as usize];
    let mut nblocks = 1u64;
    for r in 0..res {
        let gdt_off = (desc + r) % apb;
        let gdt_blk = sb_blk + 1 + desc + r;
        w32(&mut dbuf, (gdt_off * 4) as usize, gdt_blk as u32);
        nblocks += 1;
        let mut ibuf = vec![0u8; fs.bs as usize];
        for (last, &grp) in backups.iter().enumerate() {
            if last as u64 >= apb {
                break;
            }
            w32(&mut ibuf, last * 4, (gdt_blk + grp * fs.bpg) as u32);
            nblocks += 1;
        }
        fs.write_block(gdt_blk, &ibuf)?;
    }
    fs.write_block(dind, &dbuf)?;
    let per = fs.iblocks_per_block(inode);
    inode.set_iblocks_raw(nblocks * per);
    let now = Fs::now();
    w32(&mut inode.raw, 0x8, now);
    w32(&mut inode.raw, 0x10, now);
    fs.write_inode(RESIZE_INO, inode)
}

/// Recompute and write every group's bitmaps, counters and flags, then the
/// superblock totals and all superblock/GDT copies.
pub fn write_group_state(
    fs: &mut Fs,
    used: &Bitset,
    inode_used: &BTreeSet<u32>,
    dirs: &HashSet<u32>,
) -> Result<()> {
    let total = fs.blocks_count();
    let bs = fs.bs as usize;
    let ipg = fs.ipg;
    let first_ino = fs.first_ino();
    let mut free_total = 0u64;
    let mut free_inodes_total = 0u64;
    for g in 0..fs.ngroups {
        let start = fs.group_first_block(g);
        let glen = fs.group_len(g, total);
        let mut bb = vec![0u8; bs];
        let mut nused = 0u64;
        for i in 0..glen {
            if used.get(start + i) {
                bit_set(&mut bb, i as usize);
                nused += 1;
            }
        }
        for i in glen as usize..bs * 8 {
            bit_set(&mut bb, i);
        }
        let free = glen - nused;
        free_total += free;

        let mut ib = vec![0u8; bs];
        let mut icount = 0u64;
        let mut ndirs = 0u64;
        let mut hw = 0u64;
        for idx in 0..ipg {
            let ino = (g * ipg + idx + 1) as u32;
            if inode_used.contains(&ino) || ino < first_ino {
                bit_set(&mut ib, idx as usize);
                icount += 1;
                hw = idx + 1;
                if dirs.contains(&ino) {
                    ndirs += 1;
                }
            }
        }
        for i in ipg as usize..bs * 8 {
            bit_set(&mut ib, i);
        }
        free_inodes_total += ipg - icount;

        let mut flags = fs.gd_flags(g) & !BG_BLOCK_UNINIT;
        if icount > 0 {
            flags &= !BG_INODE_UNINIT;
        }
        fs.set_gd_flags(g, flags);
        fs.set_gd_free_blocks(g, free);
        fs.set_gd_free_inodes(g, ipg - icount);
        fs.set_gd_used_dirs(g, ndirs);
        if fs.gdt_csum() {
            let unused = if flags & BG_INODE_UNINIT != 0 {
                ipg
            } else {
                ipg - hw
            };
            fs.set_gd_itable_unused(g, unused);
        }
        let bbl = fs.gd_block_bitmap(g);
        let ibl = fs.gd_inode_bitmap(g);
        fs.write_block(bbl, &bb)?;
        fs.write_block(ibl, &ib)?;
        fs.set_bitmap_csums(g, Some(&bb), Some(&ib));
        fs.update_gd_csum(g);
    }
    fs.set_free_blocks_count(free_total);
    fs.set_sb_u32(0x10, free_inodes_total as u32);
    // Clean state, no recovery needed.
    let st = fs.sb_u16(0x3A);
    fs.set_sb_u16(0x3A, st | 1);
    let inc = fs.incompat() & !INCOMPAT_RECOVER;
    fs.set_sb_u32(0x60, inc);
    fs.set_sb_u32(0x30, Fs::now()); // s_wtime
    fs.update_sb_csum();
    fs.write_all_meta()
}
