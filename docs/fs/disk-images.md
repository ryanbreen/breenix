# Disks of other systems: ext2, ext3, ext4, and FAT

`mount(2)` takes the filesystems below from any block device: a disk, a partition, or a file behind a loop device
([loop devices](../devices/loop-devices.md)). `kernel/src/fs/vfs/disk_mount.rs` is the way in. Any number of them can be
mounted at once, beside BreenFS, and each is unmounted clean.

| Type | Read | Written | Driver |
|------|------|---------|--------|
| `ext2` and `ext3` | Yes | Yes | `kernel/src/fs/ext2` |
| `ext4` | Yes | Yes, as `mkfs.ext4` makes it. With some features that are not its default the mount is read-only | `kernel/src/fs/ext2` too: `ext4.rs`, `extents.rs`, `groups.rs`, `folders.rs`, `journal.rs`, `replay.rs`, `orphans.rs`, and `xattr.rs`, with `kernel/src/block/journaled.rs` |
| `vfat`: FAT12, FAT16, and FAT32, with long names | Yes | Yes | `kernel/src/fs/fat` |

`/proc/filesystems` has them, so mount(8) without `-t` finds the type itself. A second mount of a disk shows the first
one's filesystem, also when both are asked for at the same time. EBUSY says that it is mounted in the other mode (`ro` or
`rw`, in either order, as on Linux), that a program has the disk or this partition open for writing, or that another
filesystem or a swap area has some of the same sectors, as a partition and its whole disk do. A program that has only the
whole disk open for writing is not in the way of a mount of a partition ([a disk and its
partitions](../devices/partitions.md)).
umount(2) writes everything and answers EBUSY while anything uses this mount: an open file, a mapping, a working or root
directory, a running program, a system call on one of its files, or a mount on top of it. A user of the disk's other
mount does not count. Of two unmounts at once one does the work, and the other waits and then gets EINVAL. `umount -l`
takes the name away at once, and the filesystem ends as always when the last user of its last mount goes. While a
filesystem ends, only who names its mount waits for it, and a mount, a bind, or a move onto it is ENOENT.

## What a disk may say

An image is a stranger's data. Each number that is read from a disk (a size, a count, a block, a cluster, a length, or a
depth) is checked before it is used, and a loop over what a disk links together ends after as many steps as the disk has
blocks. A damaged filesystem gives EIO, or is not mounted. The host tests run ten thousand damaged disks of each kind
through the drivers (`images.rs`, `ext4_images.rs`, `replayed.rs`, and `written.rs` in `tools/ext2-host-tests/src`, and
`tools/vfs-host-tests/tests/fat_tests.rs`).

A disk that was not unmounted is mounted, and the kernel's log says to check it.

## When a write fails

After a write of a table, a folder, or an inode that failed, a filesystem takes no more changes (EROFS). What the disk
lacks stays in memory, and syncfs(2) and fsync(2) give EIO from then on, since not everything that was written is on
the disk. sync(2) cannot fail, and the log has a line about it. Its files can still be read. What it could not write is
given up by the next umount(2), by the end of its last user after `umount -l`, and by a restart or a power-off, and the
log then says so. That umount(2) gives EIO, and the filesystem is unmounted even so, if the write failed in it or if no
call has given this EIO before.

An error that may pass (no memory, or a filesystem that is busy) stops nothing for good: a lazy unmount and a restart
try again. A restart stops the filesystems side by side, and gives one on a loop device 40 seconds, and each other one 10.
What a disk still refuses then is given up, with a line in the log that names the filesystem, and the machine goes down.

## ext2, ext3, and ext4

- Written: what e2fsprogs makes as ext2, ext3, or ext4 without options, with fewer than 2^32 blocks. These are the features
  `has_journal`, `ext_attr`, `resize_inode`, `dir_index`, `orphan_file`, `filetype`, `extent`, `64bit`, `flex_bg`,
  `metadata_csum_seed`, `sparse_super`, `large_file`, `huge_file`, `dir_nlink`, `extra_isize`, and `metadata_csum`, each
  of them or none. `uninit_bg`, `meta_bg`, and `sparse_super2` are written too.
- Every change of an ext4 with a journal goes through it, as with `data=ordered` on Linux: the bytes of files are at their
  places before a commit names them. After a loss of power the filesystem is whole, and has all that was synced, once the
  journal is replayed, here, by Linux, or by e2fsck(8). `needs_recovery` is set from mount(2) to umount(2). The rules are
  at the top of `kernel/src/block/journaled.rs`.
- The journal of an ext3 stays empty, and an ext3 is written as an ext2 is. An ext4 without a journal is too. After a loss
  of power e2fsck(8) corrects their counts, and no data that was synced is lost.
- A new file has its blocks in extents where the disk has that feature, up to 2^32 blocks. A file with blocks in the older
  form stays in it.
- A new file has no attributes but the access control lists that its folder gives it. A change that fails, for example because the disk is full, is
  taken back whole: the link count, the times with their fractions, and the blocks are what they were. write(2) returns
  the number of bytes that are in the file. On a full disk a write into room that fallocate(2) reserved can need one block
  more, for the tree of extents, and is then ENOSPC.
- A folder that is changed loses its hashed index, which `e2fsck -D` makes again: without the index's mark a folder is a
  plain list of names, which every system reads. With checksums the blocks of the index get those of a list. A loss of
  power just then can leave some without: they are read, and one gets its checksum before a name goes into it.
- A map of free blocks or inodes that does not go with its checksum, as a loss of power can leave it, is not used: its
  group gets nothing new, and gives nothing back, until e2fsck(8) has corrected it. Without a journal the same loss can
  leave only some sectors of a block of a folder, of extents, or of attributes. With checksums reading the block is then
  EIO until e2fsck(8) has corrected it.
- A mount changes only one sector of the superblock, whose checksum is in the other one: a field that no system uses,
  `s_snapshot_id`, gets the value with which the checksum stays right. So no loss of power leaves half of a change there.
- A volume whose groups have their maps or inodes outside of the filesystem, on each other, or on the superblock is
  mounted read-only, and the log names e2fsck(8).
- Without `huge_file`, and for blocks in the older form, a file has at most 2 TiB (EFBIG). A block of attributes whose
  checksum differs is neither counted down nor given back when a file that has it goes.
- A write that is refused memory gives ENOMEM. Blocks that are still to be given back then, behind the end of a file,
  are remembered, and the kernel gives them back later. Until then only writes to that file fail, with ENOMEM.
- A block or an inode that is given back is handed out again when its bit and the counts are on the disk. When a write of
  them fails, it stays out until a next try of the same release has ended well, or until the volume is mounted anew. With a
  journal that is after the commit, and when little else is free, a write waits for one.
- Only read: `fast_commit`, `inline_data`, `large_dir`, `ea_inode`, `mmp`, `quota`, `project`, `verity`, `read-only`,
  `shared_blocks`, and what other features leave readable. The checksums of the superblock, the groups, the inodes, the
  extents, the folders, and the attributes are compared, and one that differs is EIO. Blocks that were reserved and not
  written are zeros.
- Asked to write a disk with a feature that is only read, the mount is read-only and the log has one line about it.
  `/proc/mounts` says `ro`. mount(8) says so too. The same holds for a journal on another disk, of an older form (its
  superblock of version 1), with holes, or that says that an error happened: the log says which.
- An ext3 or ext4 disk that was not unmounted has its last changes in its journal. A mount reads the whole journal first.
  Then it writes them to their places up to the last whole commit, before it reads anything else, and the log says how many
  blocks that were. A read-only mount does it too. A loss of power on the way does no harm: the next mount begins again.
- A journal may end in the middle of a transaction, or of the block of its commit, which is what a loss of power leaves.
  Anything else is damage: a commit whose checksum differs, a block that cannot be read, and a commit or a later
  transaction behind the place where the journal ends. Without checksums in the journal, a changed byte in a copy of a
  block cannot be told.
- A journal is not replayed when it is damaged, when it can have fast commits, on a device that takes no writes, and on a
  disk with `mmp`, which another host can have mounted. Then nothing is written to the disk, and the mount is read-only
  as long as it lasts: `mount -o remount,rw` is EROFS. A block that the journal has a later copy of is read from there,
  and the log says why, and names e2fsck(8) for a damaged one. Behind the damage, and in fast commits, nothing is read, so
  the last changes are missing.
- With `noload` the journal is left out, nothing is written, and the mount is read-only as long as it lasts.
- Files that had no name but were in use, and files that were being cut shorter, are on a list on the disk, or in the
  file of the feature `orphan_file`. A mount that may write ends them. When the list, that file, or one of them is
  damaged, they stay, and the mount is read-only. This driver puts its own on the list alone, which Linux and e2fsck(8)
  read on every ext4. Without a journal a block of attributes that such a file shared can be counted once too often after
  a loss of power at that moment, which e2fsck(8) corrects.
- Not mounted (EINVAL): `encrypt`, `casefold`, compression, a journal on another disk, `bigalloc`, blocks of more than
  4096 bytes, and 2^32 blocks or more.
- Attributes of `user`, `trusted`, and `security`, and access control lists, are read, set, and removed on a disk with
  the feature `ext_attr`, which mke2fs gives each. On one without it, setting one is EOPNOTSUPP, where Linux turns the
  feature on. They are in the room behind the inode, or in one block of their own with what does not fit there: together
  they are ENOSPC when they need more. A block that several files share is copied first. A loss of power between any two
  writes leaves the attributes as they were or as they became.
- Access control lists are applied (acl(5), getfacl(1)). One that is damaged, or that does not go with the mode, gives
  nobody but root and the owner a right, and reading it is EIO. What is made in a folder with a default list gets its
  access list from it, and a folder the default list too, in a block of its own (ENOSPC on a full disk). chmod(1) changes
  the owner's entry, the mask, and the entry for others, and leaves the named entries as they are.
- The attribute `security.capability` gives a program its capabilities, as [capabilities.md](../users/capabilities.md)
  says.
- Attributes with a length, an offset, or a name that cannot be, or with values that overlap, are damage, and never the
  absence of a list: the file is treated as one with a damaged list, chmod(1) of it is EIO, and the log has one line for
  the volume. An inode without the mark that attributes begin with has none there, which is what e2fsck(8) says too.
- Not repaired: a block of attributes that more files use than its count says. chmod(1) of one of them can then change the
  list of the others, and the removal of one can free the block. e2fsck(8) corrects the count.
- Options: those of ext4(5) that say how it is here (`errors=remount-ro`, `acl`, `data=`, `barrier`, `commit=`, and more),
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
- Folders and tables reach the disk with fsync(2), sync(2), and umount(2), and a second after the change. They go in this
  order, with a flush of the disk between the steps: new data and new chains, new and changed entries, removed entries,
  and freed chains. A cluster that was freed is given out again after that. So what a power cut can leave is clusters that
  no file has, or both names of a file that was being renamed, which fsck.fat(8) repairs. No name leads to clusters that
  are free or another file's, and no file is without a name. Of a folder that moves to another folder the new name comes
  first, then its entry `..`, and then the old name goes, each with a flush.
- An entry of a FAT12 table can lie in two sectors, and a power cut can leave one of them. No chain that a name leads to
  ends or goes on in such a way that the half would lead astray: a chain goes on there only from an end whose first half
  the new value has too, and it is cut at an entry that lies in one sector. On a full disk one or two clusters can stay
  behind the end of a file until it changes again. If the last free cluster has such an entry, a file gets it and a folder
  does not (ENOSPC), and a folder that another system ended at such an entry cannot grow until some cluster is free.
- The mark of a disk that was unmounted is taken away before the first change and set again by umount(2).
- A chain of clusters that comes back to itself, leaves the disk, or is shorter than the file is EIO. A cluster that two
  files have is not found: the format does not say whose it is, and a look at every chain at mount(2) would take as long as
  fsck.fat(8) does.
- Blocks that become free are not discarded.

## O_DIRECT

open(2) with `O_DIRECT` passes the page cache by on a regular file of any filesystem on a disk: a write is on the disk
when it returns, and a read comes from there. The offset and the length are multiples of 512, or the call is EINVAL. With
`O_APPEND` the offset is the end of the file at the moment of the write. A read at or past the end of the file gives 0
wherever that is, so a program that reads block by block finds the end of a file of any length. Debian's kernel does the
same. A write that cannot be put on the disk is an error of the whole call, also of a long sendfile(2).
Memory needs no alignment. On a disk or a partition itself the flag changes nothing: there is no cache to pass by, and
transfers of any length are made.

## Sources

The FAT driver is made from Microsoft's FAT File System Specification of 2005 and from what mount(8) says of its options.
What the ext2 driver does with ext4 follows "ext4 Data Structures and Algorithms" of the Linux kernel's documentation. Both
were compared with disks that e2fsprogs, dosfstools, and Linux wrote, and Linux and e2fsprogs read what this kernel writes
(`tools/ext2-host-tests/linux`).
