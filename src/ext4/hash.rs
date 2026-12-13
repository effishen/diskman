// SPDX-License-Identifier: GPL-3.0-or-later
//! ext4 htree directory name hashes (legacy, half-MD4, TEA).

pub const HASH_LEGACY: u8 = 0;
pub const HASH_HALF_MD4: u8 = 1;
pub const HASH_TEA: u8 = 2;
pub const HASH_LEGACY_UNSIGNED: u8 = 3;
pub const HASH_HALF_MD4_UNSIGNED: u8 = 4;
pub const HASH_TEA_UNSIGNED: u8 = 5;

fn tea_transform(buf: &mut [u32; 4], inp: &[u32]) {
    let mut sum: u32 = 0;
    let (mut b0, mut b1) = (buf[0], buf[1]);
    let (a, b, c, d) = (inp[0], inp[1], inp[2], inp[3]);
    for _ in 0..16 {
        sum = sum.wrapping_add(0x9E37_79B9);
        b0 = b0.wrapping_add(
            (b1 << 4).wrapping_add(a) ^ b1.wrapping_add(sum) ^ (b1 >> 5).wrapping_add(b),
        );
        b1 = b1.wrapping_add(
            (b0 << 4).wrapping_add(c) ^ b0.wrapping_add(sum) ^ (b0 >> 5).wrapping_add(d),
        );
    }
    buf[0] = buf[0].wrapping_add(b0);
    buf[1] = buf[1].wrapping_add(b1);
}

fn half_md4_transform(buf: &mut [u32; 4], x: &[u32]) {
    let f = |x: u32, y: u32, z: u32| z ^ (x & (y ^ z));
    let g = |x: u32, y: u32, z: u32| (x & y).wrapping_add((x ^ y) & z);
    let h = |x: u32, y: u32, z: u32| x ^ y ^ z;
    const K2: u32 = 0x5A82_7999;
    const K3: u32 = 0x6ED9_EBA1;
    let (mut a, mut b, mut c, mut d) = (buf[0], buf[1], buf[2], buf[3]);
    macro_rules! round {
        ($f:expr, $a:ident, $b:ident, $c:ident, $d:ident, $x:expr, $s:expr) => {
            $a = $a.wrapping_add($f($b, $c, $d)).wrapping_add($x);
            $a = $a.rotate_left($s);
        };
    }
    round!(f, a, b, c, d, x[0], 3);
    round!(f, d, a, b, c, x[1], 7);
    round!(f, c, d, a, b, x[2], 11);
    round!(f, b, c, d, a, x[3], 19);
    round!(f, a, b, c, d, x[4], 3);
    round!(f, d, a, b, c, x[5], 7);
    round!(f, c, d, a, b, x[6], 11);
    round!(f, b, c, d, a, x[7], 19);

    round!(g, a, b, c, d, x[1].wrapping_add(K2), 3);
    round!(g, d, a, b, c, x[3].wrapping_add(K2), 5);
    round!(g, c, d, a, b, x[5].wrapping_add(K2), 9);
    round!(g, b, c, d, a, x[7].wrapping_add(K2), 13);
    round!(g, a, b, c, d, x[0].wrapping_add(K2), 3);
    round!(g, d, a, b, c, x[2].wrapping_add(K2), 5);
    round!(g, c, d, a, b, x[4].wrapping_add(K2), 9);
    round!(g, b, c, d, a, x[6].wrapping_add(K2), 13);

    round!(h, a, b, c, d, x[3].wrapping_add(K3), 3);
    round!(h, d, a, b, c, x[7].wrapping_add(K3), 9);
    round!(h, c, d, a, b, x[2].wrapping_add(K3), 11);
    round!(h, b, c, d, a, x[6].wrapping_add(K3), 15);
    round!(h, a, b, c, d, x[1].wrapping_add(K3), 3);
    round!(h, d, a, b, c, x[5].wrapping_add(K3), 9);
    round!(h, c, d, a, b, x[0].wrapping_add(K3), 11);
    round!(h, b, c, d, a, x[4].wrapping_add(K3), 15);

    buf[0] = buf[0].wrapping_add(a);
    buf[1] = buf[1].wrapping_add(b);
    buf[2] = buf[2].wrapping_add(c);
    buf[3] = buf[3].wrapping_add(d);
}

fn dx_hack_hash(name: &[u8], unsigned: bool) -> u32 {
    let (mut hash0, mut hash1): (u32, u32) = (0x12a3_fe2d, 0x37ab_e8f9);
    for &ch in name {
        let c: i32 = if unsigned { ch as i32 } else { ch as i8 as i32 };
        let mut hash = hash1.wrapping_add(hash0 ^ (c.wrapping_mul(7_152_373) as u32));
        if hash & 0x8000_0000 != 0 {
            hash = hash.wrapping_sub(0x7fff_ffff);
        }
        hash1 = hash0;
        hash0 = hash;
    }
    hash0 << 1
}

fn str2hashbuf(msg: &[u8], num: usize, unsigned: bool) -> Vec<u32> {
    let mut out = Vec::with_capacity(num);
    let len = msg.len();
    let mut pad = (len as u32) | ((len as u32) << 8);
    pad |= pad << 16;
    let mut val = pad;
    let mut num_left = num as isize;
    let take = len.min(num * 4);
    for (i, &ch) in msg[..take].iter().enumerate() {
        let c: i32 = if unsigned { ch as i32 } else { ch as i8 as i32 };
        val = (c as u32).wrapping_add(val << 8);
        if i % 4 == 3 {
            out.push(val);
            val = pad;
            num_left -= 1;
        }
    }
    num_left -= 1;
    if num_left >= 0 {
        out.push(val);
    }
    while {
        num_left -= 1;
        num_left >= 0
    } {
        out.push(pad);
    }
    out
}

/// Returns (major hash, minor hash) exactly as ext4 computes them.
pub fn dirhash(version: u8, name: &[u8], seed: &[u32; 4]) -> (u32, u32) {
    let mut buf: [u32; 4] = [0x6745_2301, 0xefcd_ab89, 0x98ba_dcfe, 0x1032_5476];
    if seed.iter().any(|&s| s != 0) {
        buf = *seed;
    }
    let (hash, minor) = match version {
        HASH_LEGACY | HASH_LEGACY_UNSIGNED => {
            (dx_hack_hash(name, version == HASH_LEGACY_UNSIGNED), 0)
        }
        HASH_HALF_MD4 | HASH_HALF_MD4_UNSIGNED => {
            let uns = version == HASH_HALF_MD4_UNSIGNED;
            let mut p = 0usize;
            let mut len = name.len() as isize;
            while len > 0 {
                let inp = str2hashbuf(&name[p..], 8, uns);
                half_md4_transform(&mut buf, &inp);
                len -= 32;
                p += 32;
            }
            (buf[1], buf[2])
        }
        HASH_TEA | HASH_TEA_UNSIGNED => {
            let uns = version == HASH_TEA_UNSIGNED;
            let mut p = 0usize;
            let mut len = name.len() as isize;
            while len > 0 {
                let inp = str2hashbuf(&name[p..], 4, uns);
                tea_transform(&mut buf, &inp);
                len -= 16;
                p += 16;
            }
            (buf[0], buf[1])
        }
        _ => (0, 0),
    };
    (hash & !1, minor)
}
