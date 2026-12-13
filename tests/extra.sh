#!/bin/bash
# Extra scenarios: unclean shutdown (journal replay), orphans, flags, in-place,
# idempotence, larger cards, and growing the result again (first boot).
set -uo pipefail
D=$(cd "$(dirname "$0")/.." && pwd); BIN=${BIN:-$D/target/release/diskman}
pass=0; fail=0
ok() { echo "PASS: $*"; pass=$((pass+1)); }
ko() { echo "FAIL: $*"; fail=$((fail+1)); }
p2() { parted -ms $1 unit B print | tail -1 | cut -d: -f2 | tr -d B; }
fsck_ok() { e2fsck -fn "$1?offset=$(p2 $1)" >/tmp/x_fsck.txt 2>&1; }

# 1. unclean shutdown: copy the image while it is mounted and being written
$D/tests/mkpi.sh pi /tmp/u.img >/dev/null 2>&1
P=$(p2 /tmp/u.img); M=$(mktemp -d)
L=$(losetup -f --show -o $P /tmp/u.img); mount $L $M
mkdir $M/unclean; for i in $(seq 1 200); do echo "line $i" > $M/unclean/f$i; done
dd if=/dev/urandom of=$M/unclean/data.bin bs=1M count=20 status=none
exec 9>$M/unclean/open-deleted; echo secret >&9; rm $M/unclean/open-deleted   # orphan
sync; sleep 1
cp --sparse=always /tmp/u.img /tmp/u_dirty.img
sha=$(sha256sum $M/unclean/data.bin | cut -c1-64)
exec 9>&-; umount $M; losetup -d $L
dumpe2fs -h "/tmp/u_dirty.img?offset=$P" 2>/dev/null | grep -q needs_recovery && echo "  (copy has needs_recovery set)"
$BIN shrink -n -f -v /tmp/u_dirty.img /tmp/u_out.img > /tmp/x_log.txt 2>&1 && fsck_ok /tmp/u_out.img && {
  L=$(losetup -f --show -r -o $P /tmp/u_out.img); mount -o ro $L $M
  [ "$(sha256sum $M/unclean/data.bin | cut -c1-64)" = "$sha" ] && [ -f $M/unclean/f200 ] && r=0 || r=1
  umount $M; losetup -d $L; [ $r = 0 ]; } && ok "unclean image (journal replay + orphan) $(grep -c -i -E 'replay|orphan' /tmp/x_log.txt) msgs" || { ko "unclean image"; tail -5 /tmp/x_log.txt; head -20 /tmp/x_fsck.txt; }
rm -f /tmp/u.img /tmp/u_dirty.img /tmp/u_out.img

# 2. -s keeps rc.local untouched
$BIN shrink -n -f -s /tmp/t_pi.img /tmp/s_out.img >/dev/null 2>&1 && fsck_ok /tmp/s_out.img && {
  L=$(losetup -f --show -r -o $(p2 /tmp/s_out.img) /tmp/s_out.img); mount -o ro $L $M
  ! grep -q PiShrink $M/etc/rc.local && [ ! -e $M/etc/rc.local.bak ]; r=$?; umount $M; losetup -d $L; [ $r = 0 ]; } && ok "-s (no autoexpand)" || ko "-s"

# 3. compression variants
for fl in -z -Z "-a -z" "-a -Z"; do
  rm -f /tmp/c_out.img*
  $BIN shrink -n -f $fl /tmp/t_pi.img /tmp/c_out.img >/dev/null 2>&1
  f=$(ls /tmp/c_out.img.* 2>/dev/null | head -1)
  if [ -n "$f" ] && { [[ $f == *.gz ]] && gzip -t $f || xz -t $f; } ; then
    if [[ $f == *.gz ]]; then gzip -dc $f > /tmp/c_raw.img; else xz -dc $f > /tmp/c_raw.img; fi
    fsck_ok /tmp/c_raw.img && ok "compression $fl ($(stat -c %s $f) bytes)" || ko "compression $fl fsck"
  else ko "compression $fl"; fi
  rm -f /tmp/c_out.img* /tmp/c_raw.img
done

# 4. in-place
cp --sparse=always /tmp/t_ext4.img /tmp/ip.img
$BIN shrink -n -f /tmp/ip.img >/dev/null 2>&1 && fsck_ok /tmp/ip.img && [ $(stat -c %s /tmp/ip.img) -lt 1000000000 ] && ok "in-place" || ko "in-place"
rm -f /tmp/ip.img

# 5. idempotent: shrinking an already shrunk image
$BIN shrink -n -f /tmp/s_out.img /tmp/s2_out.img > /tmp/x_log2.txt 2>&1 && fsck_ok /tmp/s2_out.img && [ $(stat -c %s /tmp/s2_out.img) -le $(stat -c %s /tmp/s_out.img) ] && ok "second shrink stays valid ($(stat -c %s /tmp/s_out.img) -> $(stat -c %s /tmp/s2_out.img))" || { ko "second shrink"; tail -3 /tmp/x_log2.txt; }

# 6. grow the shrunk filesystem again (what the first boot does) and use it
for v in pi k1 noresize ext3; do
  f=/tmp/t_${v}_out.img; [ -f $f ] || continue
  cp --sparse=always $f /tmp/g.img; truncate -s 2500M /tmp/g.img
  P=$(p2 /tmp/g.img)
  echo ", +" | sfdisk -q -N $(parted -ms /tmp/g.img print | tail -1 | cut -d: -f1) /tmp/g.img >/dev/null 2>&1
  L=$(losetup -f --show -o $P /tmp/g.img)
  if resize2fs $L >/tmp/x_rs.txt 2>&1 && e2fsck -fn $L >/tmp/x_fsck.txt 2>&1; then
    mount $L $M && dd if=/dev/urandom of=$M/after-grow.bin bs=1M count=300 status=none && rm -rf $M/var/lib/many && sync && umount $M
    e2fsck -fn $L >/tmp/x_fsck.txt 2>&1 && ok "grow+use after shrink ($v)" || { ko "use after grow ($v)"; head /tmp/x_fsck.txt; }
  else ko "grow after shrink ($v)"; cat /tmp/x_rs.txt; head /tmp/x_fsck.txt; fi
  losetup -d $L; rm -f /tmp/g.img
done

# 7. not an ext filesystem
truncate -s 100M /tmp/fat.img; printf 'label: dos\nstart=2048, type=c\n' | sfdisk -q /tmp/fat.img; mkfs.vfat --offset 2048 /tmp/fat.img >/dev/null 2>&1
$BIN shrink -n -f /tmp/fat.img /tmp/fat_out.img >/tmp/x_log3.txt 2>&1; [ $? -ne 0 ] && grep -q -i "unable to shrink" /tmp/x_log3.txt && ok "non-ext partition rejected cleanly" || { ko "non-ext"; cat /tmp/x_log3.txt; }
rmdir $M
echo "extra: $pass passed, $fail failed"
[ $fail -eq 0 ]
