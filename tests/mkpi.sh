#!/bin/bash
# Build a Raspberry-Pi-like test image: FAT boot partition + ext4 root that
# was created small, populated, grown online (like first boot), then used.
# usage: mkpi.sh <variant> <out.img> [card_MiB]
set -euo pipefail
exec 2>/tmp/mkpi_${1}.log; set -x
variant=$1; out=$2; card=${3:-1600}
case "$variant" in
  pi)        opts="-t ext4 -O ^64bit,^huge_file" ;;
  pinocsum)  opts="-t ext4 -O ^64bit,^huge_file,^metadata_csum,uninit_bg" ;;
  ext4)      opts="-t ext4" ;;
  orphan)    opts="-t ext4 -O orphan_file" ;;
  ext3)      opts="-t ext3" ;;
  ext2)      opts="-t ext2" ;;
  k1)        opts="-t ext4 -b 1024 -O ^64bit" ;;
  noresize)  opts="-t ext4 -O ^resize_inode" ;;
  noflex)    opts="-t ext4 -O ^flex_bg,^64bit" ;;
  smallinode) opts="-t ext4 -I 128 -O ^64bit,^metadata_csum" ;;
  quota)     opts="-t ext4 -O quota,project -I 256" ;;
  full)      opts="-t ext4" ; FULL=1 ;;
  *) echo "unknown variant"; exit 1 ;;
esac
rm -f "$out"; truncate -s ${card}M "$out"
LABEL=${LABEL:-dos}
P1=$((8192*512)); P2=$((139264*512)); P2SIZE=$(( card*1024*1024 - P2 ))
if [ $LABEL = gpt ]; then
  printf 'label: gpt\nstart=8192, size=131072, type=EBD0A0A2-B9E5-4433-87C0-68B6B72699C7\nstart=139264, size=%d, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4\n' $(( (card*1024*1024 - P2)/512 - 2048 )) | sfdisk -q "$out"
  P2SIZE=$(( P2SIZE - 2048*512 ))
elif [ $LABEL = logical ]; then
  printf 'label: dos\nstart=8192, size=131072, type=c\nstart=139264, type=5\nstart=141312, type=83\n' | sfdisk -q "$out"
  P2=$((141312*512)); P2SIZE=$(( card*1024*1024 - P2 ))
else
  printf 'label: dos\nstart=8192, size=131072, type=c\nstart=139264, type=83\n' | sfdisk -q "$out"
fi
L1=$(losetup -f --show -o $P1 --sizelimit $((131072*512)) "$out")
mkfs.vfat -n BOOT "$L1" >/dev/null
M=$(mktemp -d); echo "console=serial0,115200 root=PARTUUID=x-02 rootfstype=ext4 rootwait" > /tmp/cmdline.txt; dd if=/dev/urandom of=/tmp/kernel.img bs=1M count=6 status=none
losetup -d $L1; mcopy -i "$out@@$P1" /tmp/cmdline.txt /tmp/kernel.img ::/
# small root fs first (like the downloadable image)
FIRST=$((360*1024*1024)); [ -n "${FULL:-}" ] && FIRST=$P2SIZE
L2=$(losetup -f --show -o $P2 --sizelimit $FIRST "$out")
mkfs.ext4 -q -F $opts -L rootfs "$L2" 2>/dev/null || mkfs.ext2 -q -F $opts -L rootfs "$L2"
mount "$L2" $M
mkdir -p $M/etc $M/usr $M/home/pi $M/var/log $M/var/cache/apt/archives $M/dev
# deterministic "system" content: ~2500 files in a nested tree (~120 MB)
python3 - "$M/usr" <<'PY'
import os, random, sys
root = sys.argv[1]; r = random.Random(42)
for d in range(50):
    p = os.path.join(root, 'lib', f'pkg{d:02d}', 'sub' * (d % 3))
    os.makedirs(p, exist_ok=True)
    for f in range(50):
        n = int(r.expovariate(1 / 30000))
        with open(os.path.join(p, f'file{f:03d}.dat'), 'wb') as fh:
            fh.write((bytes(r.getrandbits(8) for _ in range(min(n, 4096))) * (n // 4096 + 1))[:n])
PY
printf '#!/bin/sh -e\n# rc.local\n_IP=$(hostname -I) || true\nexit 0\n' > $M/etc/rc.local; chmod 755 $M/etc/rc.local
for i in $(seq 1 700); do echo "config $i" > $M/etc/configuration-file-number-$i.conf; done
umount $M; losetup -d $L2
# "first boot": grow the root filesystem online to the full partition
L2=$(losetup -f --show -o $P2 --sizelimit $P2SIZE "$out")
mount "$L2" $M
umount $M; e2fsck -fy "$L2" >/dev/null 2>&1 || true; resize2fs "$L2" >/dev/null 2>&1; mount "$L2" $M
# use the system: spread directories, big + fragmented + sparse files, links, xattrs
for d in $(seq 1 60); do mkdir -p $M/home/pi/proj$d; for f in $(seq 1 25); do head -c $((RANDOM*3)) /dev/urandom > $M/home/pi/proj$d/f$f.bin; done; done
dd if=/dev/urandom of=$M/home/pi/big.bin bs=1M count=180 status=none
dd if=/dev/urandom of=$M/var/filler bs=1M count=500 status=none; sync
for i in $(seq 1 30); do dd if=/dev/urandom of=$M/var/log/frag.log bs=4k count=3 oflag=append conv=notrunc status=none; dd if=/dev/urandom of=$M/var/log/frag2.log bs=4k count=5 oflag=append conv=notrunc status=none; sync; done
rm $M/var/filler
mkdir -p $M/var/lib/many; for i in $(seq 1 3000); do echo $i > $M/var/lib/many/file_with_a_longish_name_$i; done
truncate -s 3G $M/home/pi/sparse.img; echo hello | dd of=$M/home/pi/sparse.img bs=1 seek=2000000000 conv=notrunc status=none
fallocate -l 20M $M/home/pi/prealloc.bin 2>/dev/null || true
ln $M/home/pi/big.bin $M/home/pi/big-hardlink.bin
ln -s /etc/rc.local $M/home/pi/short-link
ln -s "$(printf 'x%.0s' $(seq 1 200))" $M/home/pi/long-link
mkfifo $M/home/pi/fifo; mknod $M/dev/null-test c 1 3
setfattr -n user.comment -v "hello xattr" $M/home/pi/big.bin
setfattr -n user.big -v "$(head -c 3000 /dev/zero | tr '\0' 'a')" $M/home/pi/proj3/f1.bin 2>/dev/null || true
for d in $(seq 1 60); do mkdir -p $M/opt/d$d/sub; echo $d > $M/opt/d$d/sub/x; done
rm -rf $M/home/pi/proj1[0-9]
dd if=/dev/urandom of=$M/home/pi/tail.bin bs=1M count=40 status=none
sync; umount $M; losetup -d $L2; rmdir $M
