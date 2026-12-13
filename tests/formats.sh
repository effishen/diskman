#!/bin/bash
# Image format readers vs. reference tools (qemu-img, ewfacquirestream, gzip, xz, zstd, zip).
set -uo pipefail
B=${BIN:-$(dirname $0)/../target/release/diskman}; B=$(realpath $B)
SRC=${1:?usage: formats.sh <raw image>}
W=$(mktemp -d); cd $W
head -c 314572800 $SRC > base.img; dd if=/dev/zero of=base.img bs=1M seek=100 count=50 conv=notrunc status=none; truncate -s 320M base.img
for spec in "vpc:subformat=dynamic:vhd_dyn.vhd" "vpc:subformat=fixed:vhd_fix.vhd" "vhdx:subformat=dynamic:dyn.vhdx" "vhdx:subformat=fixed:fix.vhdx" "vdi:static=off:dyn.vdi" "vdi:static=on:fix.vdi" "vmdk:subformat=monolithicSparse:ms.vmdk" "vmdk:subformat=streamOptimized:so.vmdk" "vmdk:subformat=monolithicFlat:mf.vmdk" "vmdk:subformat=twoGbMaxExtentSparse:ts.vmdk" "vmdk:subformat=twoGbMaxExtentFlat:tf.vmdk"; do
  IFS=: read fmt opt name <<< "$spec"; qemu-img convert -O $fmt -o $opt base.img $name
done
gzip -c base.img > base.img.gz; xz -T0 -1 -c base.img > base.img.xz; zstd -q -1 base.img -o base.img.zst
python3 -c "
import zipfile
with zipfile.ZipFile('base.zip','w',zipfile.ZIP_DEFLATED,compresslevel=1) as z: z.write('base.img','pi/base.img')
with zipfile.ZipFile('stored.zip','w',zipfile.ZIP_STORED,allowZip64=True) as z: z.write('base.img','base.img')"
ewfacquirestream -q -c fast -t e01fast < base.img >/dev/null 2>&1; ewfacquirestream -q -c none -S 150MiB -t e01none < base.img >/dev/null 2>&1
LEN=$(stat -c %s base.img); fail=0
for f in *.vhd *.vhdx *.vdi ms.vmdk so.vmdk mf.vmdk ts.vmdk tf.vmdk base.img.* *.zip e01fast.E01 e01none.E01; do
  rm -f out.raw
  if $B convert $f out.raw >/dev/null 2>&1 && cmp -n $LEN base.img out.raw >/dev/null && [ -z "$(tail -c +$((LEN+1)) out.raw | tr -d '\0' | head -c 1)" ]; then echo "PASS $f"; else echo "FAIL $f"; fail=1; fi
done
cd /; rm -rf $W; exit $fail
