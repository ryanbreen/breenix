# Disks of other systems: ext2, ext3, ext4, and FAT

`mount(2)` takes the filesystems below from any block device: a disk, a partition, or a file behind a loop device
([loop devices](../devices/loop-devices.md)). `kernel/src/fs/vfs/disk_mount.rs` is the way in. Any number of them can be
mounted at once, beside BreenFS, and each is unmounted clean.

| Type | Read | Written | Driver |
|------|------|---------|--------|
| `ext2`, and `ext3` that was unmounted | Yes | Yes | `kernel/src/fs/ext2` |
| `ext3` that was not unmounted, and `ext4` | Yes | No: the mount is read-only | `kernel/src/fs/ext2/ext4.rs`, `journal.rs`, and `xattr.rs` |
| `vfat`: FAT12, FAT16, and FAT32, with long names | Yes | Yes | `kernel/src/fs/fat` |

`/proc/filesystems` has them, so mount(8) without `-t` finds the type itself. A second mount of a disk shows the first
one's filesystem. EBUSY says that it is mounted in the other mode, or that a program has the disk open for writing.
umount(2) writes everything and answers EBUSY while a file is open or a program works in the tree.

## What a disk may say

An image is a stranger's data. Each number that is read from a disk (a size, a count, a block, a cluster, a length, or a
depth) is checked before it is used, and a loop over what a disk links together ends after as many steps as the disk has
blocks. A damaged filesystem gives EIO, or is not mounted. The host tests run ten thousand damaged disks of each kind
through the drivers (`tools/ext2-host-tests/src/images.rs` and `ext4_images.rs`, and
`tools/vfs-host-tests/tests/fat_tests.rs`).

After a write that failed, a filesystem takes no more of them (EROFS). A disk that was not unmounted is mounted, and the
kernel's log says to check it.

## ext2, ext3, and ext4

- Written: what e2fsprogs makes as ext2 or ext3, with `sparse_super`, `large_file`, and `filetype`. A folder that is
  changed loses its hashed index, which `e2fsck -D` makes again. A new file has no attributes.
- Read: extents, `64bit` with fewer than 2^32 blocks, `flex_bg`, `meta_bg`, `inline_data`, `large_dir`, `ea_inode`,
  `metadata_csum`, `metadata_csum_seed`, `mmp`, `sparse_super2`, and what other features leave readable. The checksums of
  the superblock, the groups, the inodes, the extents, the folders, and the attributes are compared, and one that differs
  is EIO. Blocks that were reserved and not written are zeros.
- Asked to write one of these, the mount is read-only and the log has one line about it. `/proc/mounts` says `ro`.
- A journal with work to do is read, not replayed: a block that the journal has a later copy of comes from there, and the
  disk stays as it is. With `noload` the journal is left out. Fast commits are not read, so the last seconds of a disk
  that uses them can be missing.
- Not mounted (EINVAL): `encrypt`, `casefold`, compression, a journal on another disk, `bigalloc`, blocks of more than
  4096 bytes, and 2^32 blocks or more.
- getfattr(1) shows the attributes of `user`, `trusted`, and `security`. None can be set (EOPNOTSUPP). Access control
  lists are neither shown nor applied: the mode decides, as with `noacl`.
- Options: those of ext4(5) that say how it is here (`errors=remount-ro`, `noacl`, `data=`, `barrier`, `commit=`, and more),
  `noload`, and those of every filesystem. Others are EINVAL.

## FAT

- Names are UTF-8, and up to 255 UTF-16 units long. Case is kept and does not tell names apart. Short names are in code
  page 437.
- `uid=`, `gid=`, `umask=`, `fmask=`, and `dmask=` give every file its owner and mode. chmod(1) can only take away
  writing, and chown(1) is EPERM, unless `quiet` is given.
- `shortname=lower`, `win95`, `winnt`, or `mixed`; `showexec`; `tz=UTC`; and `time_offset=`. `codepage=437` and
  `iocharset=utf8` are what there is, and other values are EINVAL.
- Times are UTC. They are kept to two seconds (a new file's birth to 10 ms), the last access to a day, from 1980 to 2107.
- A file has at most 4 GiB less one byte (EFBIG). There are no links, sockets, pipes, and devices (EPERM).
- Folders and tables reach the disk with fsync(2), sync(2), and umount(2), and a second after the change. The mark of a
  disk that was unmounted is taken away before the first change and set again by umount(2).
- Blocks that become free are not discarded.

## O_DIRECT

open(2) with `O_DIRECT` passes the page cache by on a regular file of any filesystem on a disk: a write is on the disk
when it returns, and a read comes from there. The offset and the length are multiples of 512, or the call is EINVAL.
Memory needs no alignment. On a disk or a partition itself the flag changes nothing: there is no cache to pass by, and
transfers of any length are made.

## Sources

The FAT driver is made from Microsoft's FAT File System Specification of 2005 and from what mount(8) says of its options.
What the ext2 driver reads of ext4 follows "ext4 Data Structures and Algorithms" of the Linux kernel's documentation. Both
were compared with disks that e2fsprogs, dosfstools, and Debian's kernel wrote.
