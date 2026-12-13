// SPDX-License-Identifier: GPL-3.0-or-later
//! JBD2 journal replay (what the kernel / e2fsck do after an unclean shutdown).

use super::fs::Fs;
use super::inode::{BlockMap, read_map};
use super::raw::*;
use super::*;
use anyhow::{Result, bail};
use std::collections::HashMap;

const JBD2_MAGIC: u32 = 0xC03B_3998;
const BT_DESCRIPTOR: u32 = 1;
const BT_COMMIT: u32 = 2;
const BT_SB_V1: u32 = 3;
const BT_SB_V2: u32 = 4;
const BT_REVOKE: u32 = 5;

const JI_REVOKE: u32 = 0x1;
const JI_64BIT: u32 = 0x2;
const JI_CSUM_V2: u32 = 0x8;
const JI_CSUM_V3: u32 = 0x10;
const JI_FAST_COMMIT: u32 = 0x20;

const TAG_ESCAPE: u32 = 1;
const TAG_SAME_UUID: u32 = 2;
const TAG_LAST: u32 = 8;

struct Journal {
    map: BlockMap,
    sb: Vec<u8>,
    maxlen: u64,
    first: u64,
    incompat: u32,
    bs: usize,
}

impl Journal {
    fn phys(&self, jblk: u64) -> Result<u64> {
        match self.map.lookup(jblk) {
            Some(p) => Ok(p),
            None => bail!("journal block {jblk} is not mapped"),
        }
    }
    fn wrap(&self, b: u64) -> u64 {
        if b >= self.maxlen {
            self.first + (b - self.maxlen)
        } else {
            b
        }
    }
    fn tag_bytes(&self) -> usize {
        if self.incompat & JI_CSUM_V3 != 0 {
            return 16;
        }
        let mut sz = 12;
        if self.incompat & JI_CSUM_V2 != 0 {
            sz += 2;
        }
        if self.incompat & JI_64BIT != 0 {
            sz
        } else {
            sz - 4
        }
    }
    /// Parse descriptor block tags → (fs block, flags)
    fn tags(&self, blk: &[u8]) -> Vec<(u64, u32)> {
        let tb = self.tag_bytes();
        let end = if self.incompat & (JI_CSUM_V2 | JI_CSUM_V3) != 0 {
            self.bs - 4
        } else {
            self.bs
        };
        let mut off = 12;
        let mut out = Vec::new();
        while off + tb <= end {
            let (nr, flags) = if self.incompat & JI_CSUM_V3 != 0 {
                let lo = rbe32(blk, off) as u64;
                let fl = rbe32(blk, off + 4);
                let hi = if self.incompat & JI_64BIT != 0 {
                    rbe32(blk, off + 8) as u64
                } else {
                    0
                };
                (lo | (hi << 32), fl)
            } else {
                let lo = rbe32(blk, off) as u64;
                let fl = u16::from_be_bytes([blk[off + 6], blk[off + 7]]) as u32;
                let hi = if self.incompat & JI_64BIT != 0 {
                    rbe32(blk, off + 8) as u64
                } else {
                    0
                };
                (lo | (hi << 32), fl)
            };
            out.push((nr, flags));
            off += tb;
            if flags & TAG_SAME_UUID == 0 {
                off += 16;
            }
            if flags & TAG_LAST != 0 {
                break;
            }
        }
        out
    }
}

fn read_jblock(fs: &mut Fs, j: &Journal, jb: u64) -> Result<Vec<u8>> {
    let p = j.phys(jb)?;
    fs.read_block(p)
}

/// Replays the journal if it holds committed transactions. Returns true when
/// anything was written (the caller must then re-open the filesystem).
pub fn replay(fs: &mut Fs, log: &dyn Reporter) -> Result<bool> {
    if !fs.has_compat(COMPAT_HAS_JOURNAL) {
        return Ok(false);
    }
    let jino = fs.sb_u32(0xE0);
    if jino == 0 {
        bail!("external journals are not supported");
    }
    let inode = fs.read_inode(jino)?;
    let map = read_map(fs, jino, &inode)?;
    let p0 = match map.lookup(0) {
        Some(p) => p,
        None => bail!("journal inode has no superblock"),
    };
    let sb = fs.read_block(p0)?;
    if rbe32(&sb, 0) != JBD2_MAGIC {
        bail!("journal superblock is corrupt");
    }
    let bt = rbe32(&sb, 4);
    if bt != BT_SB_V1 && bt != BT_SB_V2 {
        bail!("journal superblock has unknown type");
    }
    let mut j = Journal {
        map,
        maxlen: rbe32(&sb, 0x10) as u64,
        first: rbe32(&sb, 0x14) as u64,
        incompat: if bt == BT_SB_V2 { rbe32(&sb, 0x28) } else { 0 },
        bs: rbe32(&sb, 0xC) as usize,
        sb,
    };
    if j.bs != fs.bs as usize {
        bail!("journal block size differs from filesystem block size");
    }
    let start = rbe32(&j.sb, 0x1C) as u64;
    let mut seq = rbe32(&j.sb, 0x18);
    if start == 0 {
        return Ok(false);
    }
    if j.incompat & JI_FAST_COMMIT != 0 && rbe32(&j.sb, 0x54) != 0 {
        log.info("Note: journal has a fast-commit area; only the main journal is replayed");
    }
    log.info("Replaying filesystem journal (the image was not cleanly unmounted)");

    // Pass 1: find the end of the committed log.
    let begin_seq = seq;
    let mut b = start;
    let mut steps = 0u64;
    loop {
        steps += 1;
        if steps > j.maxlen * 2 {
            break;
        }
        let blk = read_jblock(fs, &j, b)?;
        if rbe32(&blk, 0) != JBD2_MAGIC || rbe32(&blk, 8) != seq {
            break;
        }
        match rbe32(&blk, 4) {
            BT_DESCRIPTOR => {
                let n = j.tags(&blk).len() as u64;
                b = j.wrap(b + 1 + n);
            }
            BT_COMMIT => {
                seq = seq.wrapping_add(1);
                b = j.wrap(b + 1);
            }
            BT_REVOKE => b = j.wrap(b + 1),
            _ => break,
        }
    }
    let end_seq = seq;
    if end_seq == begin_seq {
        log.info("Journal contains no committed transactions");
    }

    // Pass 2: revoke records.
    let mut revoked: HashMap<u64, u32> = HashMap::new();
    if j.incompat & JI_REVOKE != 0 {
        let mut b = start;
        let mut s = begin_seq;
        while s != end_seq {
            let blk = read_jblock(fs, &j, b)?;
            if rbe32(&blk, 0) != JBD2_MAGIC || rbe32(&blk, 8) != s {
                break;
            }
            match rbe32(&blk, 4) {
                BT_DESCRIPTOR => {
                    let n = j.tags(&blk).len() as u64;
                    b = j.wrap(b + 1 + n);
                }
                BT_COMMIT => {
                    s = s.wrapping_add(1);
                    b = j.wrap(b + 1);
                }
                BT_REVOKE => {
                    let count = (rbe32(&blk, 12) as usize).min(j.bs);
                    let rsz = if j.incompat & JI_64BIT != 0 { 8 } else { 4 };
                    let mut off = 16;
                    while off + rsz <= count {
                        let nr = if rsz == 8 {
                            rbe64(&blk, off)
                        } else {
                            rbe32(&blk, off) as u64
                        };
                        let e = revoked.entry(nr).or_insert(s);
                        if seq_after(s, *e) {
                            *e = s;
                        }
                        off += rsz;
                    }
                    b = j.wrap(b + 1);
                }
                _ => break,
            }
        }
    }

    // Pass 3: replay.
    let total = fs.blocks_count();
    let mut b = start;
    let mut s = begin_seq;
    let mut written = 0u64;
    while s != end_seq {
        let blk = read_jblock(fs, &j, b)?;
        if rbe32(&blk, 0) != JBD2_MAGIC || rbe32(&blk, 8) != s {
            break;
        }
        match rbe32(&blk, 4) {
            BT_DESCRIPTOR => {
                let tags = j.tags(&blk);
                let mut db = j.wrap(b + 1);
                for (nr, flags) in tags {
                    let skip = revoked.get(&nr).is_some_and(|&rs| !seq_after(s, rs));
                    if !skip {
                        if nr >= total {
                            bail!("journal refers to block {nr} outside the filesystem");
                        }
                        let mut data = read_jblock(fs, &j, db)?;
                        if flags & TAG_ESCAPE != 0 {
                            wbe32(&mut data, 0, JBD2_MAGIC);
                        }
                        fs.write_block(nr, &data)?;
                        written += 1;
                    }
                    db = j.wrap(db + 1);
                }
                b = db;
            }
            BT_COMMIT => {
                s = s.wrapping_add(1);
                b = j.wrap(b + 1);
            }
            BT_REVOKE => b = j.wrap(b + 1),
            _ => break,
        }
    }
    log.info(&format!(
        "Journal replay: {} transaction(s), {} block(s) written",
        end_seq.wrapping_sub(begin_seq),
        written
    ));

    // Mark the journal empty.
    wbe32(&mut j.sb, 0x1C, 0);
    wbe32(&mut j.sb, 0x18, end_seq.wrapping_add(1));
    if bt == BT_SB_V2 && j.incompat & (JI_CSUM_V2 | JI_CSUM_V3) != 0 {
        wbe32(&mut j.sb, 0xFC, 0);
        let c = crc32c(!0, &j.sb[..1024]);
        wbe32(&mut j.sb, 0xFC, c);
    }
    let p0 = j.phys(0)?;
    let sbuf = j.sb.clone();
    fs.write_block(p0, &sbuf)?;
    fs.dev.flush()?;
    Ok(true)
}

/// Is sequence a strictly after b (with wraparound)?
fn seq_after(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) > 0
}
