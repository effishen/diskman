#!/bin/bash
# End-to-end shrink test for one variant. usage: run.sh <variant> [extra diskman flags]
set -uo pipefail
v=$1; shift; flags="$*"
D=$(cd "$(dirname "$0")/.." && pwd); BIN=${BIN:-$D/target/release/diskman}
tag=${TAG:-$v}; img=${IMG:-/tmp/t_$tag.img}; out=/tmp/t_${tag}_out.img
if [ -z "${KEEPIMG:-}" ] || [ ! -f $img ]; then $D/tests/mkpi.sh $v $img ${CARD:-1600} >/dev/null 2>&1 || { echo "[$v] image build failed"; tail -15 /tmp/mkpi_$v.log; exit 1; }; fi
P2=$(parted -ms $img unit B print | tail -1 | cut -d: -f2 | tr -d B)
M=$(mktemp -d)
L=$(losetup -f --show -r -o $P2 $img); { mount -o ro,noload $L $M 2>/dev/null || mount -o ro $L $M; }
python3 $D/tests/manifest.py $M /tmp/m_src_$tag.json etc/rc.local etc/rc.local.bak
cp $M/etc/rc.local /tmp/rc_orig_$tag 2>/dev/null || true
umount $M; losetup -d $L
rm -f $out*
start=$(date +%s.%N)
$BIN shrink -n $flags $img $out > /tmp/log_$tag.txt 2>&1; rc=$?
end=$(date +%s.%N)
if [ $rc -ne 0 ]; then echo "[$v] diskman FAILED rc=$rc"; tail -5 /tmp/log_$tag.txt; exit 1; fi
o=$out; [ -f $out ] || o=$(ls $out.* | head -1)
if [[ $o == *.gz ]]; then gzip -dc $o > $out.raw; o=$out.raw; elif [[ $o == *.xz ]]; then xz -dc $o > $out.raw; o=$out.raw; fi
e2fsck -fn "$o?offset=$P2" > /tmp/fsck_$tag.txt 2>&1; frc=$?
cmp -i 4194304 -n 67108864 $img $o >/dev/null && bootok=yes || bootok=NO
L=$(losetup -f --show -r -o $P2 $o); { mount -o ro,noload $L $M 2>/dev/null || mount -o ro $L $M; }
python3 $D/tests/manifest.py $M /tmp/m_dst_$tag.json etc/rc.local etc/rc.local.bak
python3 $D/tests/compare.py /tmp/m_src_$tag.json /tmp/m_dst_$tag.json > /tmp/cmp_$tag.txt; crc=$?
ae="n/a"
if [[ " $flags " != *" -s "* ]] && [ -f /tmp/rc_orig_$tag ]; then
  if grep -q "does not yet support autoexpanding" /tmp/log_$tag.txt; then ae=skipped; else grep -q "## PiShrink" $M/etc/rc.local && cmp -s $M/etc/rc.local.bak /tmp/rc_orig_$tag && [ -x $M/etc/rc.local ] && ae=ok || ae=BAD; fi
fi
umount $M; losetup -d $L; rmdir $M
pend=$(parted -ms $o unit B print 2>/dev/null | tail -1 | cut -d: -f3)
printf "[%-12s] fsck=%s manifest=%s boot=%s autoexpand=%s size %s -> %s (part end %s) %.1fs\n" $tag \
  $([ $frc -eq 0 ] && echo clean || echo "ERR$frc") $([ $crc -eq 0 ] && echo same || echo DIFF) $bootok $ae \
  $(stat -c %s $img) $(stat -c %s $o) "$pend" $(echo "$end - $start" | bc)
[ $frc -eq 0 ] && [ $crc -eq 0 ] && [ $bootok = yes ] && [ "$ae" != BAD ]; st=$?
# CI runners have little disk: CLEAN=1 removes this case's images afterwards
if [ -n "${CLEAN:-}" ]; then rm -f $img $out $out.* /tmp/m_*_$tag.json; fi
exit $st
