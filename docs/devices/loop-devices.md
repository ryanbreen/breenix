# Loop devices

Kernel wave 2 lane 2b (rulings DEV-640(3) and DEV-664(2)): need K40. A loop device is a disk whose sectors are a
regular file, so losetup(8) can attach an image and mount(2) can mount it.

| Need | State | What a caller gets |
|------|-------|--------------------|
| K40 loop devices | Real, with the stubs below | `/dev/loop-control`, and `/dev/loop0` to `/dev/loop255` as they are added. The requests are root's alone: anyone else gets EPERM, and the nodes are mode 0600 |

| Stub | Answer |
|------|--------|
| `LO_FLAGS_DIRECT_IO`, and `LOOP_SET_DIRECT_IO` with a value other than 0 (losetup `--direct-io=on`) | EINVAL. I/O goes through the file's page cache. Turning it off succeeds, since it is off |
| An encryption type or key | EINVAL. losetup(8): "Cryptoloop is no longer supported" |
| `LOOP_CHANGE_FD` | ENOTTY |
| `LOOP_SET_STATUS` and `LOOP_GET_STATUS`, with the older `struct loop_info` | ENOTTY. Use `LOOP_SET_STATUS64` and `LOOP_GET_STATUS64` |

`/sys/block/loop<N>/loop` is there while a file is attached, and each user can read it: `backing_file` (the file's
name now, or `NAME (deleted)`), `offset`, `sizelimit`, `autoclear`, `partscan`, and `dio`. The last is always 0.

## Partitions

`LO_FLAGS_PARTSCAN` (losetup `--partscan`) reads the partition table, GPT or MBR, when a file is attached or the flag is
set, and with `BLKRRPART` after that. Each partition is a disk of its own, `/dev/loop<N>p<M>`, in `/proc/partitions` and
`/sys/block/loop<N>` too. `BLKPG` (addpart(8), delpart(8), resizepart(8), and partx(8)) adds, removes, and resizes one
without a look at the table. A partition that is mounted, is swap, or is open for writing is not taken away (EBUSY), and
neither is the file below it. The partitions go with the file. [A disk and its partitions](partitions.md) has the rules for
the table and for writes while a partition is in use, which are those of any disk.

## Sources

- loop(4) for the requests, `struct loop_info64`, `struct loop_config`, and the block sizes; losetup(8) for the
  autoclear and detach rules; mount(8) for mounting one.
- The request numbers and flag values are interface facts from the published ABI header linux/loop.h. The
  rust-lang libc crate (0.2.192) does not bind them.
- capabilities(7) for who may ask, and ioctl_list(2) and blockdev(8) for the `BLK*` requests.

## Requests

`kernel/src/block/loop_abi.rs` holds the numbers, the structures, and what is accepted; `loops.rs` the devices;
`kernel/src/fs/devfs/loop_ioctl.rs` the requests.

| Request | Answer |
|---------|--------|
| `LOOP_CTL_GET_FREE` | The lowest device without a file, or a new one. It is not reserved, so another caller can attach to it first; a program that must have one of its own adds it. ENOSPC when 256 of 256 have files |
| `LOOP_CTL_ADD` | The number, whose node now exists. EEXIST if it did already, EINVAL outside 0 to 255 |
| `LOOP_CTL_REMOVE` | The number, whose node is gone. EBUSY while the device is open, has a file, or is still closing one, ENODEV if it does not exist |
| `LOOP_SET_FD` | Attach a regular file, whole, with 512-byte blocks. EBUSY if the device has a file or is still closing the last one, EBADF for a descriptor that cannot be read, EINVAL for another kind of file. A descriptor that cannot be written makes the device read-only. For a device that can be written, EBUSY if a shared mapping can store into the file or its filesystem is frozen |
| `LOOP_CONFIGURE` | The same with the block size, offset, limit, name, `LO_FLAGS_READ_ONLY`, `LO_FLAGS_AUTOCLEAR`, and `LO_FLAGS_PARTSCAN` in one step |
| `LOOP_CLR_FD` | Detach. EBUSY while a filesystem is mounted from the device. If the node is open elsewhere, the file is detached at the last close and the status shows `LO_FLAGS_AUTOCLEAR`; otherwise it is synced and closed when the request returns. If that sync fails, or one that the device made by itself after 8 MiB of writes failed and no flush has said so, the request gives the error, EIO or ENOSPC, and the file is detached even so. A write that failed earlier, as when the file's filesystem was full (ENOSPC), has told its writer, and does not fail the detach. It waits as long as that sync does, for the thaw of a frozen filesystem too, and other devices do not wait with it |
| `LOOP_GET_STATUS64`, `LOOP_SET_STATUS64` | The offset, limit, name, and flags. Setting changes the autoclear and partition scan flags and no other. A new offset or limit is EBUSY while the device is in use (below) |
| `LOOP_SET_CAPACITY` | Read the file's length again. A mounted device can grow, unless into bytes that are mounted through another device (EBUSY), and shrinking one that is in use is EBUSY |
| `LOOP_SET_BLOCK_SIZE` | 512, 1024, 2048, or 4096, else EINVAL. A change is EBUSY while the device is in use |
| `BLKROSET` | Later opens for writing are EROFS and later mounts find a read-only device, until it is cleared or the file is detached |

A device is in use while it or one of its partitions is mounted, is swap, or is open for writing. The caller's own
descriptor for the whole device does not count. An open for reading is not in the way: a partition that was open when the
device's blocks moved reads as an empty disk, and never as bytes outside the range that it was opened with.

The requests that need the file's length (`LOOP_SET_STATUS64`, `LOOP_SET_CAPACITY`, and `LOOP_SET_BLOCK_SIZE`) are
ENXIO if the file is detached while they ask for it.

Without a file, each loop(4) request on `/dev/loop<N>` other than the two that attach one is ENXIO, the node reads
as an empty disk, and a mount of it is ENXIO.

Two answers differ from losetup(8). It says that detaching a device in use, a mounted one included, succeeds and
takes effect later; here a mounted one is EBUSY (the wave 2 plan's choice), so a script learns that the file is still
in use. And a program that has written to the loop device keeps a mount of it away until it closes it, as an open for
writing does for any other Breenix disk. An open alone does not, because mount(8) holds the device while it mounts it; a
write after that is EBUSY. It does keep swapon(2) away. A mount of one of its partitions is not kept away.

## One writer

A filesystem believes that it alone writes its blocks. Three rules keep that so for one on a loop device:

- **While a device can write a file on BreenFS, other writers are refused.** write(2), truncate(2), fallocate(2), and
  open(2) with `O_TRUNC` on the file return ETXTBSY, which is what they return for a running program. An open for
  writing succeeds, so a second device can take another part of the file. A new shared writable mapping is ETXTBSY
  too, on each kind of filesystem. The reason is more than tidiness: see rule 6 below. A file on tmpfs or ext2 is
  protected from mappings alone. A read-only device leaves its file as it is.
- **The same bytes are mounted through one device at a time.** A mount is EBUSY while another device with a common
  part of the same file is mounted, unless neither device can be written (losetup(8) warns of this under
  `--nooverlap`). Root can still open the second node and write to it, as to any disk. An open for writing with
  `O_EXCL`, which mkfs and fsck use, is for one program alone, on any disk: it is EBUSY while the device is mounted,
  is swap, or is open for writing, and until it is closed no other program mounts it or opens it with `O_EXCL`. That
  goes by the device: a second one on the same file is another disk to it, which mkfs.breenfs(8) names as a limit.
- **The file's filesystem does not end.** The device's open file is a user of its mount as any other: an unmount is
  EBUSY, with `MNT_FORCE` too, and after `MNT_DETACH` the filesystem runs until the device closes the file. The paired
  installer's root freeze, which makes writes fail, is EBUSY, since the filesystem on the device does not survive a
  failed write.

## Lifetimes

- An open is of the number. It outlives a detach and sees the next file. One read or write keeps the file, offset,
  and block size it began with, so a change meanwhile does not send a part of it elsewhere (`loops::View`).
- A mount is of the file. It holds the attachment and the claim (`block::claims`) that refuses a detach, a
  writer, and any change that moves a block.
- An attachment holds a copy of the caller's descriptor, so the file's own filesystem cannot be unmounted under it.
- Each attachment, and each change of offset, limit, or block size, gives the device a new identity in the block
  cache, and what the cache keeps for the old one is dropped. A later file on the same number is not read through them.
- Autoclear detaches the file when the last open or mount goes, so an open right after that finds a device without a
  file. A close can hold the process manager's lock, so it leaves the sync and the close of the file to the device's
  thread. Until those are done, attaching another file is EBUSY. umount(2) of a filesystem on such a device, and
  swapoff(2) of a file, return after the close, so the filesystem that has the file can be unmounted next.

## What may wait for what

A filesystem on a loop device (the inner one) writes into a file on another filesystem (the outer one). Both can be
BreenFS, with one block cache, one dirty limit, and one readahead thread between them. The inner one waits for the
outer one. If the outer one ever waited for the inner one, both would stop, so the outer one must not. The rules:

1. **A thread of the device's own does the file's I/O** (`loop_channel.rs`). A caller hands it one request at a time
   and waits, so the thread that takes the outer filesystem's locks does not hold the inner one's. The
   caller's buffer is lent, so the wait does not end early, for a kill either. A SIGKILL for a thread that waits
   here in a page fault stays pending until its request is done, as one in a syscall does. If it ended the thread
   there, no later request would get the device's turn. A thread that the kill claimed before its request gets
   `BlockError::KillClaimed` without one. BreenFS answers that with EAGAIN, and does not fail the volume for it.
2. **That thread's writes pass the dirty limit** (`breenfs/vfs_admission.rs`, `block/stacked.rs`). At the limit a
   writer waits in line for pages to be written out. Those pages can be the inner filesystem's, whose commit waits
   for this thread. In exchange the thread syncs the file itself after each 8 MiB of writes,
   and after each 1 MiB of swap's, whose sync must do with little memory ([swap](swap.md)).
3. **No other mount submits a loop mount's staged blocks** (`BreenFs::write_group`). A commit that finds the block
   cache full may submit another mount's group to make room. If the outer filesystem submitted the inner one's, its
   commit would wait for a write to itself.
4. **A loop mount queues no readahead** (`memory/file_map.rs`). The one readahead thread fills windows in turn, and
   a queued window holds its pages. The inner window at the front could wait for the device's thread, which could
   wait for a page held by an outer window behind it. Reads, mappings, and WILLNEED fill what they ask for directly.
5. **A freeze that is starting still admits that thread** (`vfs/freeze.rs`). `fsfreeze` of the outer filesystem waits
   for the writers under way, and one of those can be waiting at the dirty limit for the inner one's commit. So can
   the freeze's own sync, which writes mapped pages out as a writer does. Once the writers have gone and that sync is
   done, the freeze holds the thread like any writer, waits for the write it has under way, and syncs again.
6. **No other writer of the file holds its I/O lock and waits** (`BreenFs::write`). A write holds the file's I/O lock
   while it waits at the dirty limit, and the thread needs that lock. So a file that a device can write refuses
   other writers (above), after they take the lock and before they wait. The deferred-metadata path that BreenFS keeps
   switched off (`DEFERRED_ADMISSION` in `breenfs/vfs.rs`) has a wait of the same kind: a writer keeps the mount's
   one exact-edit gate at the dirty limit, and the thread needs that gate. Turning the path on needs an answer to
   that first.
7. **Shutdown thaws each filesystem before it stops one, and stops those on loop devices first**, the last one mounted
   first (`shutdown` in `vfs/unmount.rs`). It holds each filesystem itself, whatever becomes of its mounts meanwhile.
   Each has 40 seconds, longer than the thread waits for memory (below), and is asked again after an error that may
   pass. One without space for some mapped pages commits its other changes, and the pages that fit, in the order of
   the files. What is not written by then is given up, with a line in the kernel's log that names the filesystem, and
   the machine goes down: no disk can keep it up.
8. **No lock of the loop devices is held while a file's filesystem is waited for** (`loops.rs`). One lock covers each
   device's changes, so a detach that waits for a frozen filesystem has let go of it. The device is closing until
   then, and the filesystem with its file cannot be unmounted. Writes to a loop node have a lock for each file too, or
   nearly: 256 of them for the files there are.

The page daemon does not write pages, so it has no part in this. A loop device on a file in a loop mount is a longer
chain in the same direction. There is no cycle: a device needs its file before it can be mounted, and refuses
another while it has one.

`fsfreeze` of the outer filesystem holds the inner one's writes until the thaw, as it holds any other writer's. The
inner one's dirty pages then stay, so a program that keeps writing to it can fill the dirty limit, and writers on
other filesystems wait for the thaw too. Freeze the inner filesystem first to avoid that.

An unmount of the inner filesystem waits for the thaw as well. Only who names that mount waits with it: unshare(2), a
bind, and an unmount elsewhere do not. The unmount syncs first, while it can still be interrupted with the mount left
as it was. If its last commit then has to wait again it is EBUSY after 10 seconds (ETIMEDOUT for FAT), with the
changes kept and the mount in use as before. A read or a write that the device has already taken has no such limit, so
on FAT and ext2, whose unmount writes itself, the unmount then goes on at the thaw. An EBUSY that comes after the last
commit, while the mount's own thread still ends, leaves the mount without writes, and a second unmount finishes it.

A request on a loop node waits for the thaw even when its caller is killed, since the thread may still be using the
caller's memory. Init does not shut the machine down while such a process is left, so thaw the outer filesystem first.

## Durability

A flush of the device is an fsync of the file, and it returns after the file's data and length are durable. The inner
filesystem orders its commits by those flushes, as on a disk. A write the outer filesystem refuses (no space, or an
I/O error) reaches the inner one as an I/O error, and the next flush reports it as well. A write(2) or fsync(2) of
the device's node says ENOSPC when it was the room. The device keeps its own
count of the errors it has seen, so an fsync(2) through the caller's descriptor does not take one from it, and each
flush after the outer filesystem has failed is an error. BreenFS then fails the
inner mount rather than publish a commit it could not write. A full outer volume is the usual way to meet this, and
allocating the image beforehand does not prevent it on BreenFS, which writes changed blocks to new places. Keep an
image that matters on a volume that untrusted users cannot fill.

A shortage of memory is not such an error at first: the device's thread makes a call that found no memory again for
30 seconds (`loop_channel.rs`), and then reports it.

A mount of an image reads whatever is in it, with the checks BreenFS makes of any disk. Attaching and mounting are
both root's alone.

## Tests

- `tools/loop-host-tests`: the numbers and layouts, what each request accepts and refuses, offsets and limits, the
  worker's order, its sync bound, sticky errors, a shortage of memory, autoclear, mounts, overlapping windows, a
  change during a transfer, a detach that waits, and data over a detach. Its file loses what was not synced when it closes, as in a power cut.
- `tools/breenfs-host-tests`, `stacked_mounts.rs`: rules 2 to 6 above, with an ordinary disk or an ordinary writer
  that behaves the other way. `w2_fs_needs.rs` there has a freeze among workers whose writes overlap.
- `tools/block-host-tests`: what the block cache gives back when a device's identity ends.
- `tests/devfs_disks.rs` and `tests/breenfs_mount_args.rs`: the nodes' names and inodes, and a mount's source.
- Guest cases in the users suite, selected together as `--case loop-needs`: `proc-dev/loop-control`,
  `proc-dev/loop-file`, and `proc-dev/loop-mount`. The last mounts a BreenFS image from a file on BreenFS, writes to
  it, unmounts, detaches, attaches, and mounts again, and compares each byte. It also tries the refusals of "One
  writer". Where `/home` is another filesystem, as on the ext2 test root, the file is in a volume on a loop device of
  its own, so a loop device on a file in a loop mount is tried there too. Each case detaches what it attached.

The image that case uses is a fresh 64 MiB volume, the smallest BreenFS makes, stored without its runs of zeros in
`userspace/programs/src/suite_loop_needs/volume.pack` (offset and length as 32-bit little-endian numbers, then the
bytes). It came from `breenfs-mkfs --uuid 4b34306c6f6f7000b4ee4e4958000001 --hash-key
0f1e2d3c4b5a69788796a5b4c3d2e1f0 --time 1765000000 --size 67108864`.
