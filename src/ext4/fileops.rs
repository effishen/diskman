// SPDX-License-Identifier: GPL-3.0-or-later
//! Higher level operations: orphan cleanup, link-count fixes, creating a
//! file, PiShrink's rc.local autoexpand hook, zeroing free space.

use super::alloc::{Allocator, Bitset};
use super::dir::{FT_REG, add_entry, lookup, resolve_path, set_entry_inode};
use super::fs::{Fs, Inode};
use super::inode::{Run, read_map, write_map};
use super::raw::*;
use super::scan::{Scan, expected_links, scan};
use super::*;
use anyhow::{Result, anyhow, bail};

/// Allocator over the whole filesystem built from a scan.
pub fn whole_fs_allocator(fs: &Fs, s: &Scan) -> Allocator {
    Allocator::new(s.used.clone(), fs.fdb, fs.blocks_count())
}

fn set_inode_bitmap_bit(fs: &mut Fs, ino: u32, on: bool) -> Result<()> {
    let g = (ino as u64 - 1) / fs.ipg;
    let idx = ((ino as u64 - 1) % fs.ipg) as usize;
    let bl = fs.gd_inode_bitmap(g);
    let flags = fs.gd_flags(g);
    let mut bm = if fs.gdt_csum() && flags & BG_INODE_UNINIT != 0 {
        let mut b = vec![0u8; fs.bs as usize];
        for i in fs.ipg as usize..fs.bs as usize * 8 {
            bit_set(&mut b, i);
        }
        fs.set_gd_flags(g, flags & !BG_INODE_UNINIT);
        fs.set_gd_itable_unused(g, fs.ipg);
        b
    } else {
        fs.read_block(bl)?
    };
    let was = bit_get(&bm, idx);
    if on {
        bit_set(&mut bm, idx);
    } else {
        bm[idx >> 3] &= !(1 << (idx & 7));
    }
    if was != on {
        let fi = fs.gd_free_inodes(g);
        let sfi = fs.sb_u32(0x10);
        if on {
            fs.set_gd_free_inodes(g, fi.saturating_sub(1));
            fs.set_sb_u32(0x10, sfi.saturating_sub(1));
        } else {
            fs.set_gd_free_inodes(g, fi + 1);
            fs.set_sb_u32(0x10, sfi + 1);
        }
    }
    if on && fs.gdt_csum() {
        let unused = fs.gd_itable_unused(g);
        let hw = fs.ipg - unused.min(fs.ipg);
        if idx as u64 >= hw {
            // Zero any never-initialised slots between the old high-water mark and us.
            if fs.gd_flags(g) & BG_INODE_ZEROED == 0 {
                let zero = vec![0u8; fs.isize];
                for k in hw..idx as u64 {
                    let ino2 = (g * fs.ipg + k + 1) as u32;
                    if !bit_get(&bm, k as usize) {
                        let off = fs.inode_offset(ino2);
                        fs.dev.write_at(off, &zero)?;
                    }
                }
            }
            fs.set_gd_itable_unused(g, fs.ipg - (idx as u64 + 1));
        }
    }
    fs.write_block(bl, &bm)?;
    fs.set_bitmap_csums(g, None, Some(&bm));
    fs.update_gd_csum(g);
    Ok(())
}

fn alloc_inode(fs: &mut Fs, s: &Scan) -> Result<u32> {
    let first = fs.first_ino();
    for ino in first..=fs.inodes_count() {
        if s.recs.contains_key(&ino) {
            continue;
        }
        // Double-check the on-disk bitmap (inodes freed but not yet reused).
        let g = (ino as u64 - 1) / fs.ipg;
        let idx = ((ino as u64 - 1) % fs.ipg) as usize;
        if let Some(bm) = super::scan::inode_bitmap(fs, g)? {
            if bit_get(&bm, idx) {
                continue;
            }
        }
        set_inode_bitmap_bit(fs, ino, true)?;
        return Ok(ino);
    }
    bail!("no free inodes")
}

/// Mark an inode deleted (its blocks become free on the next scan).
fn delete_inode(fs: &mut Fs, ino: u32, inode: &mut Inode) -> Result<()> {
    inode.set_links(0);
    inode.set_dtime(Fs::now().max(1));
    fs.write_inode(ino, inode)?;
    set_inode_bitmap_bit(fs, ino, false)
}

/// Read a whole (small) regular file.
pub fn read_file(fs: &mut Fs, ino: u32) -> Result<Vec<u8>> {
    let inode = fs.read_inode(ino)?;
    if inode.flags() & IFL_INLINE_DATA != 0 {
        bail!("inline-data files are not supported");
    }
    let size = inode.size();
    if size > 64 << 20 {
        bail!("file too large");
    }
    let map = read_map(fs, ino, &inode)?;
    let mut out = vec![0u8; size as usize];
    let nb = size.div_ceil(fs.bs);
    for l in 0..nb {
        if let Some(p) = map.lookup(l) {
            if map
                .runs
                .iter()
                .any(|r| r.uninit && l >= r.lblk && l < r.lblk + r.len)
            {
                continue;
            }
            let b = fs.read_block(p)?;
            let s = (l * fs.bs) as usize;
            let e = (s + fs.bs as usize).min(out.len());
            out[s..e].copy_from_slice(&b[..e - s]);
        }
    }
    Ok(out)
}

/// Create a regular file inode holding `data` (not linked anywhere yet).
pub fn create_inode(
    fs: &mut Fs,
    s: &mut Scan,
    al: &mut Allocator,
    data: &[u8],
    mode: u16,
) -> Result<u32> {
    let ino = alloc_inode(fs, s)?;
    let bs = fs.bs;
    let nb = (data.len() as u64).div_ceil(bs);
    let mut runs = Vec::new();
    let mut l = 0;
    while l < nb {
        let (p, got) = al.alloc(nb - l).ok_or_else(|| anyhow!("no free space"))?;
        for k in 0..got {
            let mut blk = vec![0u8; bs as usize];
            let s0 = ((l + k) * bs) as usize;
            let e0 = (s0 + bs as usize).min(data.len());
            blk[..e0 - s0].copy_from_slice(&data[s0..e0]);
            fs.write_block(p + k, &blk)?;
        }
        runs.push(Run {
            lblk: l,
            pblk: p,
            len: got,
            uninit: false,
        });
        l += got;
    }
    let mut inode = Inode {
        raw: vec![0u8; fs.isize],
    };
    let now = Fs::now();
    inode.set_mode(S_IFREG | (mode & 0o7777));
    inode.set_size(data.len() as u64);
    for o in [0x8usize, 0xC, 0x10] {
        w32(&mut inode.raw, o, now);
    }
    inode.set_links(1);
    if fs.has_incompat(INCOMPAT_EXTENTS) {
        inode.set_flags(IFL_EXTENTS);
    }
    w32(&mut inode.raw, 0x64, now ^ 0x5A5A_1234); // i_generation
    if fs.isize > 128 {
        let want = fs.sb_u16(0x15E).max(32).min((fs.isize - 128) as u16);
        w16(&mut inode.raw, 0x80, want);
        if want >= 0x18 {
            w32(&mut inode.raw, 0x90, now); // crtime
        }
    }
    let meta = write_map(fs, ino, &mut inode, &runs, al)?;
    inode.set_iblocks_raw((nb + meta.len() as u64) * (bs / 512));
    fs.write_inode(ino, &mut inode)?;
    // Track it so later allocations in this session don't reuse it.
    s.recs.insert(
        ino,
        super::scan::Rec {
            inode,
            map: super::inode::BlockMap {
                kind: super::inode::MapKind::Extent,
                runs,
                meta,
            },
        },
    );
    Ok(ino)
}

pub const PISHRINK_MARKER: &str = "## PiShrink https://github.com/Drewsif/PiShrink ##";

/// The rc.local script PiShrink installs to grow the root filesystem on first boot.
pub const RC_LOCAL: &str = r#"#!/bin/bash
## PiShrink https://github.com/Drewsif/PiShrink ##
do_expand_rootfs() {
  ROOT_PART=$(mount | sed -n 's|^/dev/\(.*\) on / .*|\1|p')

  PART_NUM=${ROOT_PART#mmcblk0p}
  if [ "$PART_NUM" = "$ROOT_PART" ]; then
    echo "$ROOT_PART is not an SD card. Don't know how to expand"
    return 0
  fi

  # Get the starting offset of the root partition
  PART_START=$(parted /dev/mmcblk0 -ms unit s p | grep "^${PART_NUM}" | cut -f 2 -d: | sed 's/[^0-9]//g')
  [ "$PART_START" ] || return 1
  # Return value will likely be error for fdisk as it fails to reload the
  # partition table because the root fs is mounted
  fdisk /dev/mmcblk0 <<EOF
p
d
$PART_NUM
n
p
$PART_NUM
$PART_START

p
w
EOF

cat <<EOF > /etc/rc.local &&
#!/bin/sh
echo "Expanding /dev/$ROOT_PART"
resize2fs /dev/$ROOT_PART
rm -f /etc/rc.local; cp -fp /etc/rc.local.bak /etc/rc.local && /etc/rc.local

EOF
reboot
exit
}
raspi_config_expand() {
/usr/bin/env raspi-config --expand-rootfs
if [[ $? != 0 ]]; then
  return -1
else
  rm -f /etc/rc.local; cp -fp /etc/rc.local.bak /etc/rc.local && /etc/rc.local
  reboot
  exit
fi
}
raspi_config_expand
echo "WARNING: Using backup expand..."
sleep 5
do_expand_rootfs
echo "ERROR: Expanding failed..."
sleep 5
if [[ -f /etc/rc.local.bak ]]; then
  cp -fp /etc/rc.local.bak /etc/rc.local
  /etc/rc.local
fi
exit 0
"#;

/// Install PiShrink's first-boot expand hook as /etc/rc.local, keeping any
/// existing rc.local as rc.local.bak (same as `mv` + `cat >` + `chmod +x`).
pub fn set_autoexpand(
    fs: &mut Fs,
    s: &mut Scan,
    al: &mut Allocator,
    log: &dyn Reporter,
) -> Result<bool> {
    let Some(etc) = resolve_path(fs, "/etc")? else {
        log.info("/etc not found, autoexpand will not be enabled");
        return Ok(false);
    };
    if !fs.read_inode(etc)?.is_dir() {
        log.info("/etc is not a directory, autoexpand will not be enabled");
        return Ok(false);
    }
    let existing = lookup(fs, etc, b"rc.local")?;
    if existing.is_none() {
        log.info("An existing /etc/rc.local was not found, autoexpand may fail...");
    }
    if let Some((rc_ino, _, _)) = existing {
        let ri = fs.read_inode(rc_ino)?;
        if ri.is_reg() {
            let content = read_file(fs, rc_ino).unwrap_or_default();
            if String::from_utf8_lossy(&content).contains(PISHRINK_MARKER) {
                log.info("/etc/rc.local already contains the PiShrink expand script");
                return Ok(true);
            }
        }
    }
    log.info("Creating new /etc/rc.local");
    let new_ino = create_inode(fs, s, al, RC_LOCAL.as_bytes(), 0o755)?;
    match existing {
        None => add_entry(fs, etc, b"rc.local", new_ino, FT_REG, al)?,
        Some((old_ino, _, _)) => {
            // mv rc.local rc.local.bak
            match lookup(fs, etc, b"rc.local.bak")? {
                Some((bak_ino, l, off)) => {
                    set_entry_inode(fs, etc, l, off, old_ino)?;
                    if bak_ino != old_ino {
                        let mut bi = fs.read_inode(bak_ino)?;
                        let links = bi.links();
                        if links <= 1 {
                            delete_inode(fs, bak_ino, &mut bi)?;
                            s.recs.remove(&bak_ino);
                        } else {
                            bi.set_links(links - 1);
                            fs.write_inode(bak_ino, &mut bi)?;
                        }
                    }
                }
                None => add_entry(fs, etc, b"rc.local.bak", old_ino, FT_REG, al)?,
            }
            let (_, l, off) =
                lookup(fs, etc, b"rc.local")?.ok_or_else(|| anyhow!("rc.local vanished"))?;
            set_entry_inode(fs, etc, l, off, new_ino)?;
        }
    }
    Ok(true)
}

/// Process the orphan list / orphan file (inodes deleted or truncated while
/// the filesystem was mounted). Returns true if anything changed.
pub fn process_orphans(
    fs: &mut Fs,
    s: &mut Scan,
    al: &mut Allocator,
    log: &dyn Reporter,
) -> Result<bool> {
    let mut list = Vec::new();
    let mut ino = fs.sb_u32(0xE8);
    let mut guard = 0;
    while ino != 0 && ino <= fs.inodes_count() && guard < 1_000_000 {
        let inode = fs.read_inode(ino)?;
        list.push(ino);
        ino = inode.dtime();
        guard += 1;
    }
    let mut orphan_file_blocks = Vec::new();
    if fs.has_compat(COMPAT_ORPHAN_FILE) && fs.has_ro(RO_COMPAT_ORPHAN_PRESENT) {
        let oino = fs.sb_u32(0x280);
        if oino != 0 {
            let oi = fs.read_inode(oino)?;
            let map = read_map(fs, oino, &oi)?;
            let ipob = (fs.bs as usize - 8) / 4;
            for r in &map.runs {
                for i in 0..r.len {
                    let p = r.pblk + i;
                    let buf = fs.read_block(p)?;
                    for k in 0..ipob {
                        let v = r32(&buf, k * 4);
                        if v != 0 {
                            list.push(v);
                        }
                    }
                    orphan_file_blocks.push(p);
                }
            }
        }
    }
    if list.is_empty() && fs.sb_u32(0xE8) == 0 && orphan_file_blocks.is_empty() {
        return Ok(false);
    }
    log.info(&format!("Cleaning up {} orphaned inode(s)", list.len()));
    for ino in list {
        if !s.recs.contains_key(&ino) {
            continue;
        }
        let mut inode = fs.read_inode(ino)?;
        if inode.links() == 0 {
            delete_inode(fs, ino, &mut inode)?;
            if let Some(r) = s.recs.remove(&ino) {
                for run in &r.map.runs {
                    al.release(run.pblk, run.len);
                }
                for &b in &r.map.meta {
                    al.release(b, 1);
                }
            }
        } else {
            // truncate to i_size
            let keep = inode.size().div_ceil(fs.bs);
            let rec = s.recs.get(&ino).unwrap();
            let mut map = rec.map.clone();
            if map.runs.iter().any(|r| r.lblk + r.len > keep)
                && map.kind != super::inode::MapKind::None
            {
                let mut runs = Vec::new();
                let mut freed = 0u64;
                for r in &map.runs {
                    if r.lblk >= keep {
                        al.release(r.pblk, r.len);
                        freed += r.len;
                    } else if r.lblk + r.len > keep {
                        let k = keep - r.lblk;
                        al.release(r.pblk + k, r.len - k);
                        freed += r.len - k;
                        runs.push(Run { len: k, ..*r });
                    } else {
                        runs.push(*r);
                    }
                }
                for &b in &map.meta {
                    al.release(b, 1);
                }
                let new_meta = write_map(fs, ino, &mut inode, &runs, al)?;
                fs.add_iblocks(
                    &mut inode,
                    -(freed as i64) + new_meta.len() as i64 - map.meta.len() as i64,
                );
                map.runs = runs;
                map.meta = new_meta;
            }
            inode.set_dtime(0);
            fs.write_inode(ino, &mut inode)?;
            s.recs.get_mut(&ino).unwrap().inode = inode;
            s.recs.get_mut(&ino).unwrap().map = map;
        }
    }
    fs.set_sb_u32(0xE8, 0);
    if !orphan_file_blocks.is_empty() {
        let oino = fs.sb_u32(0x280);
        let oi = fs.read_inode(oino)?;
        let seed = fs.inode_seed(oino, oi.generation());
        let ipob = (fs.bs as usize - 8) / 4;
        for p in orphan_file_blocks {
            let mut buf = fs.read_block(p)?;
            for b in &mut buf[..ipob * 4] {
                *b = 0;
            }
            if fs.metadata_csum() {
                let n = buf.len();
                let c = crc32c(seed, &p.to_le_bytes());
                let c = crc32c(c, &buf[..ipob * 4]);
                w32(&mut buf, n - 4, c);
            }
            fs.write_block(p, &buf)?;
        }
        let ro = fs.ro_compat() & !RO_COMPAT_ORPHAN_PRESENT;
        fs.set_sb_u32(0x64, ro);
    }
    Ok(true)
}

/// Fix inode link counts that disagree with the directory tree (what
/// `e2fsck -p` does silently). Returns how many were fixed.
pub fn fix_link_counts(fs: &mut Fs, s: &mut Scan, log: &dyn Reporter) -> Result<u64> {
    let mut fixed = 0;
    let inos: Vec<u32> = s.recs.keys().copied().collect();
    for ino in inos {
        let Some(want) = expected_links(fs, s, ino) else {
            continue;
        };
        let rec = s.recs.get_mut(&ino).unwrap();
        let have = rec.inode.links();
        if have != want && !(rec.inode.is_dir() && have == 1 && fs.has_ro(RO_COMPAT_DIR_NLINK)) {
            log.verbose(&format!("inode {ino}: link count {have} -> {want}"));
            rec.inode.set_links(want);
            let mut i = rec.inode.clone();
            fs.write_inode(ino, &mut i)?;
            rec.inode = i;
            fixed += 1;
        }
    }
    Ok(fixed)
}

/// Rewrite bitmaps and counters from a fresh scan (the "pass 5" fix-up).
pub fn finalize(fs: &mut Fs, s: &Scan) -> Result<()> {
    let inode_used = s.recs.keys().copied().collect();
    let dirs = s
        .recs
        .iter()
        .filter(|(_, r)| r.inode.is_dir())
        .map(|(&i, _)| i)
        .collect();
    super::shrink::write_group_state(fs, &s.used, &inode_used, &dirs)
}

/// Write zeros over every free block (makes the image compress well).
pub fn zero_free(fs: &mut Fs, used: &Bitset, log: &dyn Reporter) -> Result<u64> {
    let total = fs.blocks_count();
    let runs = used.free_runs(fs.fdb, total);
    let all: u64 = runs.iter().map(|r| r.1).sum();
    let mut done = 0;
    let chunk = (4 << 20) / fs.bs;
    let z = vec![0u8; (chunk * fs.bs) as usize];
    for (s, n) in runs {
        let mut k = 0;
        while k < n {
            if log.cancelled() {
                bail!("cancelled");
            }
            let m = chunk.min(n - k);
            fs.write_block(s + k, &z[..(m * fs.bs) as usize])?;
            k += m;
            done += m;
            log.progress(done, all.max(1));
        }
    }
    Ok(all * fs.bs)
}

/// Convenience: scan with directory checks.
pub fn full_scan(fs: &mut Fs, log: &dyn Reporter) -> Result<Scan> {
    scan(fs, log, true)
}
