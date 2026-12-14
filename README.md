# diskman

**Disk imaging + PiShrink for Windows, in one double-clickable `.exe`.**

diskman is a single, dependency-free Windows program (written in Rust) that does two jobs:

1. **Shrink Raspberry Pi / Linux images, like [PiShrink](https://github.com/Drewsif/PiShrink).**
   The shrinking runs natively on Windows, with no WSL, Linux VM, Cygwin or e2fsprogs.
   diskman has its own ext2/ext3/ext4 engine that checks, repairs, shrinks and
   edits the root filesystem.
2. **Read and write disk images, like Win32 Disk Imager / [DiskImager](https://diskimager.org/).**
   It writes raw, compressed and virtual-machine images (VHD, VHDX, VDI, VMDK, E01) to SD cards and
   USB drives, and saves disks back to image files.

![diskman](assets/screens.png)

## Download

Get `diskman.exe` from the [latest release](https://github.com/effishen/diskman/releases/latest).
There is nothing to install. Windows asks for administrator rights because raw disk access requires them.

### Updates

diskman updates itself. At startup it checks GitHub for a newer release (you can turn this off in
Settings). When there is one, the home screen offers **Update now**. diskman downloads the new
`diskman.exe`, checks its SHA-256 against the checksum published with the release, swaps it in place
of the running program, and offers to restart. If anything goes wrong, nothing is changed.
From a terminal: `diskman update` (or `diskman update --check`). Updates use Windows' own proxy
settings; to force a proxy, set `DISKMAN_PROXY=host:port`.

## Using it

Double-click `diskman.exe` and pick one of four tasks: **Shrink an image**, **Write to a disk**,
**Back up a disk**, or **Verify & checksum**. Each is a short guided screen. Choose the image and
check the options (the defaults are sensible), then press the button in the bottom bar. A progress
screen lists every step, and the result screen offers the natural next step. After a shrink, for
example, **Write it to a disk** flashes the shrunk image straight away.

You can also drop an image onto the window, or open one with diskman ("Open with…" in Explorer, or
drop it on `diskman.exe`). diskman then asks whether to shrink it, write it or verify it.

## Shrinking an image

1. **Shrink an image** → choose your `.img`. diskman shows its partitions, how much space is used,
   and roughly how small it will get. Compressed images (`.img.xz`, `.zip`, …) are extracted first.
2. Press **Shrink…** and choose where to save the result.

The original file is never modified. The result is what PiShrink produces:

* the filesystem is checked and repaired the way `e2fsck -p` would. This covers journal replay after
  an unclean shutdown, orphaned inodes, link counts, bitmaps and free counts
* optionally, `/etc/rc.local` is replaced by PiShrink's first-boot script, so the Pi grows the
  filesystem back to fill the SD card on first boot. The original is kept as `rc.local.bak`. This is
  **off by default** in the window (switch on "Grow back to fill the SD card on first boot"). The
  `diskman shrink` command keeps PiShrink's behaviour (on, `-s` to skip) so existing scripts work.
* the filesystem is shrunk to its minimum size plus a little headroom (PiShrink's 5000/1000/100-block rule)
* free space is zeroed so the image compresses well
* the partition is shrunk and the image file truncated
* optionally the result is compressed with gzip or xz, using all cores if you want

All of PiShrink's options are available, in the window and on the command line:

| PiShrink | diskman window                                     | diskman CLI |
|----------|----------------------------------------------------|-------------|
| `-s`     | untick "Expand the filesystem … on first boot"     | `-s`        |
| `-v`     | "Verbose log"                                      | `-v`        |
| `-n`     | untick "Check for updates"                         | `-n`        |
| `-r`     | "Use advanced filesystem repair"                   | `-r`        |
| `-z`     | Compression: gzip                                  | `-z`        |
| `-Z`     | Compression: xz                                    | `-Z`        |
| `-a`     | "Compress using all CPU cores"                     | `-a`        |
| `-d`     | "Write a debug log file"                           | `-d`        |
| `PISHRINK_GZIP`/`PISHRINK_XZ` | –                                     | `-L <level>` |

diskman also handles images PiShrink cannot shrink cleanly. With **GPT** images the backup GPT
header is moved to the new end of the image, so the result has no broken backup table. With
**logical partitions** the extended container is shrunk too, so the image actually gets smaller.

It is also faster than copy-then-shrink. diskman reads the original, works out the final size first,
and only copies the part that survives, so a 64 GB card image holding 3 GB of data costs about
3 GB of writes instead of 64.

### Supported filesystems

ext2, ext3 and ext4, with 1k/2k/4k blocks, 32/64-bit, `metadata_csum` or `gdt_csum`, `flex_bg`,
`resize_inode`, `orphan_file`, `huge_file`, htree directories, extents and indirect-block files,
and large/small inodes. Not supported (diskman stops safely with a message): `bigalloc`, `meta_bg`,
`inline_data`, `ea_inode`, `sparse_super2`, external journals and casefolded `/etc`.

## Writing an image to an SD card / USB drive

**Write to disk** tab: pick an image, pick the disk, and press **Write**. Supported image formats:

| Format | Notes |
|--------|-------|
| raw `.img` / `.iso` / `.bin` / `.dd` | |
| `.img.gz`, `.img.xz`, `.img.zst`, `.zip` | streamed, no temporary files. Zip64 is supported |
| VHD | fixed and dynamic |
| VHDX | fixed and dynamic |
| VDI (VirtualBox) | fixed and dynamic |
| VMDK (VMware) | monolithic/split sparse, streamOptimized (OVA), monolithic/split flat |
| E01 (EnCase / EWF) | compressed or not, multi-segment (`.E01`, `.E02`, …) |

Options: verify after writing, MD5/SHA-1/SHA-256 of the written data, and eject when done.
Only removable, USB and SD disks are listed unless you tick *Show all disks*. The disk holding Windows
can never be written to. Every volume on the target is locked and dismounted before writing.

## Reading a disk to an image

**Read from disk** tab: pick the disk and a file name. Options:

* *Read only allocated partitions*: stops at the end of the last partition, like Win32 Disk Imager. For GPT
  disks a valid backup header is written at the new end.
* compress on the fly (gzip, or multi-threaded xz)
* *Shrink the image (PiShrink)*: card → shrunk image in one job. The image is shrunk in place as soon
  as it has been read, so it needs no extra copy and about half the free space of read-then-shrink.
  From a terminal: `diskman read --shrink [-e] [-z|-Z] <disk> out.img` (`-e` adds the grow-back script)
* verify, and MD5/SHA-1/SHA-256

## Verify / checksum

Compare an image with a disk, or compute checksums of an image's *content* (decompressed or converted)
or of a whole disk.

## Command line

`diskman.exe` with arguments works as a console tool (run it from an elevated prompt for disk commands):

```
diskman shrink [-adhnrsvzZf] [-L level] image.img [shrunk.img]   # PiShrink-compatible
diskman list [-a]
diskman write [--verify] [--hash sha256] [--eject] <image> <disk-number>
diskman read  [-a] [-z|-Z] [--hash md5,sha1,sha256] [--verify] <disk-number> <out.img>
diskman verify <image> <disk-number>
diskman hash <image|disk-number>
diskman convert <image.vhdx|.vmdk|.vdi|.E01|.img.xz|…> <out.img>
diskman info <image|disk-number>
```

`diskman shrink image.img` with no output name shrinks in place, like PiShrink does. Shrinking into a
new file is safer.

## How the shrink works

The ext4 engine is in [`src/ext4`](src/ext4). It was written from the on-disk format and contains no
e2fsprogs code. A shrink goes through these steps:

1. Replay the journal if needed, then clean up orphans.
2. Scan every inode and directory. This rebuilds the block and inode usage maps from scratch, so
   wrong bitmaps or free counts in the image cannot mislead it, and it validates every block map and
   directory block.
3. Compute the minimum size, like `resize2fs -P`, then add PiShrink's headroom.
4. Move data blocks, extent trees, indirect blocks, xattr blocks, the journal, and inode tables or
   bitmaps that lie beyond the new end. Extent trees and indirect maps are rebuilt.
5. Renumber inodes that live in block groups being removed. Every directory entry, `..` link and
   superblock reference is updated, and the checksums of all affected inodes, extent blocks, directory
   leaves and htree nodes are recomputed for the new inode numbers.
6. Rebuild the resize inode, and rewrite all bitmaps, group descriptors and superblock copies, with
   checksums.
7. Zero the free space, shrink the partition entry (MBR, EBR or GPT) and truncate the image.

### Testing

`tests/` contains the end-to-end suite that CI runs on Linux. It creates Pi-style images with the real
kernel: a small root filesystem is made, filled, grown like a first boot, then used with thousands of
files, htree directories, hard links, symlinks, device nodes, FIFOs, xattrs, sparse and preallocated
files, and fragmented and deleted data. diskman then shrinks each image, and the test requires:

* `e2fsck -fn` reports the result **clean**
* every file's content, mode, owner, link count, xattrs, symlink target and hard-link group is
  **identical**
* the boot partition is byte-for-byte unchanged and the autoexpand script is installed correctly
* the shrunk filesystem can be grown with `resize2fs`, used, and still passes `e2fsck`, which is what
  the first boot does

The matrix covers ext2, ext3, ext4, 32/64-bit, with and without metadata_csum, 1k blocks, no flex_bg,
no resize_inode, 128-byte inodes, orphan_file, GPT, logical partitions, images copied while mounted
(journal replay plus orphan cleanup), in-place mode and all compression modes. The image readers are
checked byte-for-byte against `qemu-img`, `ewfacquirestream`, gzip, xz, zstd and zip.

```
cargo build --release
sudo tests/matrix.sh           # results in /tmp/matrix.txt
sudo tests/formats.sh some.img
```

## Building

```
cargo build --release            # on Windows (MSVC or GNU toolchain)
```

The Windows `.exe` embeds an administrator manifest and the icon (see `build.rs`). On Linux the same
sources build a command-line-only `diskman` (useful for scripting and for the test suite).

## Releasing

Releases are automatic. Every push to `main` that passes CI (the Windows build and the Linux
end-to-end tests) is published as a GitHub release with `diskman.exe` and a `diskman.exe.sha256`
checksum, and every running diskman will offer the update.

* The version goes up one patch number per release (0.1.1, 0.1.2, ...). For a bigger jump, set
  `version` in `Cargo.toml` (e.g. `0.2.0`) and the next release uses it.
* Pushes that only touch `*.md`, `LICENSE` or `docs/` don't build or release.
* Put `[no release]` in the commit message to build and test without releasing.

## License

diskman is free software: you can redistribute it and/or modify it under the terms of the
**GNU General Public License v3.0 or later**. See [LICENSE](LICENSE).
The first-boot `rc.local` script is PiShrink's (MIT); see [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md).
