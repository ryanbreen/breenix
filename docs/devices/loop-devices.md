# Loop devices

Kernel wave 2 lane 2b (rulings DEV-640(3) and DEV-664(2)): need K40. A loop device is a disk whose sectors are a
regular file, so losetup(8) can attach an image and mount(2) can mount it.

| Need | State | What a caller gets |
|------|-------|--------------------|
| K40 loop devices | Real, with the stubs below | `/dev/loop-control`, and `/dev/loop0` to `/dev/loop255` as they are added. The requests are root's alone: anyone else gets EPERM, and the nodes are mode 0600 |

| Stub | Answer |
|------|--------|
| `LO_FLAGS_PARTSCAN` (losetup `--partscan`) | EINVAL. There are no `/dev/loop<N>p<M>` nodes |
| `LO_FLAGS_DIRECT_IO`, and `LOOP_SET_DIRECT_IO` with a value other than 0 (losetup `--direct-io=on`) | EINVAL. I/O goes through the file's page cache. Turning it off succeeds, since it is off |
| An encryption type or key | EINVAL. losetup(8): "Cryptoloop is no longer supported" |
| `LOOP_CHANGE_FD` | ENOTTY |
| `LOOP_SET_STATUS` and `LOOP_GET_STATUS`, with the older `struct loop_info` | ENOTTY. Use `LOOP_SET_STATUS64` and `LOOP_GET_STATUS64` |

There is no `/sys/block/loop<N>`, so losetup's `--list` has only what `LOOP_GET_STATUS64` gives: the backing file's
device and inode, and the name the caller stored.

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
| `LOOP_CTL_GET_FREE` | The lowest device without a file, or a new one. ENOSPC when 256 of 256 have files |
| `LOOP_CTL_ADD` | The number, whose node now exists. EEXIST if it did already, EINVAL outside 0 to 255 |
| `LOOP_CTL_REMOVE` | The number, whose node is gone. EBUSY while the device is open or has a file, ENODEV if it does not exist |
| `LOOP_SET_FD` | Attach a regular file, whole, with 512-byte blocks. EBUSY if the device has a file, EBADF for a descriptor that cannot be read, EINVAL for another kind of file. A descriptor that cannot be written makes the device read-only |
| `LOOP_CONFIGURE` | The same with the block size, offset, limit, name, `LO_FLAGS_READ_ONLY`, and `LO_FLAGS_AUTOCLEAR` in one step |
| `LOOP_CLR_FD` | Detach. EBUSY while a filesystem is mounted from the device. If the node is open elsewhere, the file is detached at the last close and the status shows `LO_FLAGS_AUTOCLEAR`; otherwise it is synced and closed when the request returns |
| `LOOP_GET_STATUS64`, `LOOP_SET_STATUS64` | The offset, limit, name, and flags. Setting changes only the autoclear flag of the flags. A new offset or limit is EBUSY while mounted |
| `LOOP_SET_CAPACITY` | Read the file's length again. A mounted device can grow, and shrinking one is EBUSY |
| `LOOP_SET_BLOCK_SIZE` | 512, 1024, 2048, or 4096, else EINVAL. EBUSY while mounted |

Without a file, each request on `/dev/loop<N>` other than the two that attach one is ENXIO, the node reads as
an empty disk, and a mount of it is ENXIO.

Two answers differ from losetup(8). It says that detaching a device in use, a mounted one included, succeeds and
takes effect later; here a mounted one is EBUSY (the wave 2 plan's choice), so a script learns that the file is still
in use. And an open of a block device for writing keeps a mount away, as for any Breenix disk, so a program that
wants autoclear and a mount holds the loop device open for reading while it mounts.

## Lifetimes

- An open is of the number. It outlives a detach and sees the next file.
- A mount is of the file. It holds the attachment and the claim (`block::claims`) that refuses a detach, a
  writer, and any change that moves a block.
- An attachment holds a copy of the caller's descriptor, so the file's own filesystem cannot be unmounted under it.
- Each attachment, and each change of offset, limit, or block size, gives the device a new identity in the block
  cache, and the old one's blocks are dropped. A later file on the same number is not read through them.
- Autoclear detaches the file when the last open or mount goes. A close can hold the process manager's lock, so it
  only wakes the device's thread, which detaches shortly afterwards.

## What may wait for what

A filesystem on a loop device (the inner one) writes into a file on another filesystem (the outer one). Both can be
BreenFS, with one block cache, one dirty limit, and one readahead thread between them. The inner one waits for the
outer one. If the outer one ever waited for the inner one, both would stop, so the outer one must not. The rules:

1. **A thread of the device's own does the file's I/O** (`loop_channel.rs`). A caller hands it one request at a time
   and waits, so the thread that takes the outer filesystem's locks does not hold the inner one's. The
   caller's buffer is lent, so the wait does not end early, for a kill either.
2. **That thread's writes pass the dirty limit** (`breenfs/vfs_admission.rs`, `block/stacked.rs`). At the limit a
   writer waits in line for pages to be written out. Those pages can be the inner filesystem's, whose commit waits
   for this thread. In exchange the thread syncs the file itself after each 8 MiB of writes.
3. **No other mount submits a loop mount's staged blocks** (`BreenFs::write_group`). A commit that finds the block
   cache full may submit another mount's group to make room. If the outer filesystem submitted the inner one's, its
   commit would wait for a write to itself.
4. **A loop mount queues no readahead** (`memory/file_map.rs`). The one readahead thread fills windows in turn, and
   a queued window holds its pages. The inner window at the front could wait for the device's thread, which could
   wait for a page held by an outer window behind it. Reads, mappings, and WILLNEED fill what they ask for directly.
5. **Shutdown thaws each filesystem before it stops one** (`vfs/boot.rs`). An inner filesystem stops before the
   outer one it is on, and its last commit would wait on a frozen one.

The page daemon does not write pages, so it has no part in this. A loop device on a file in a loop mount is a longer
chain in the same direction. There is no cycle: a device needs its file before it can be mounted, and refuses
another while it has one.

`fsfreeze` of the outer filesystem holds the inner one's writes until the thaw, as it holds any other writer's.

## Durability

A flush of the device is an fsync of the file, and it returns after the file's data and length are durable. The inner
filesystem orders its commits by those flushes, as on a disk. A write the outer filesystem refuses (no space, or an
I/O error) reaches the inner one as an I/O error, and the next flush reports it as well. BreenFS then fails the
inner mount rather than publish a commit it could not write. A sparse image on a full disk is the usual way to
meet this.

A mount of an image reads whatever is in it, with the checks BreenFS makes of any disk. Attaching and mounting are
both root's alone.

## Tests

- `tools/loop-host-tests`: the numbers and layouts, what each request accepts and refuses, offsets and limits, the
  worker's order, its sync bound, sticky errors, autoclear, mounts, and data over a detach.
- `tools/breenfs-host-tests`, `stacked_mounts.rs`: rules 2 to 4 above, each beside an ordinary disk that behaves
  the other way.
- `tests/devfs_disks.rs` and `tests/breenfs_mount_args.rs`: the nodes' names and inodes, and a mount's source.
- Guest cases in the users suite, selected together as `--case loop-needs`: `proc-dev/loop-control`,
  `proc-dev/loop-file`, and `proc-dev/loop-mount`. The last mounts a BreenFS image from a file on BreenFS, writes to
  it, unmounts, detaches, attaches, and mounts again, and compares each byte. Each case detaches what it attached.

The image that case uses is a fresh 64 MiB volume, the smallest BreenFS makes, stored without its runs of zeros in
`userspace/programs/src/suite_loop_needs/volume.pack` (offset and length as 32-bit little-endian numbers, then the
bytes). It came from `breenfs-mkfs --uuid 4b34306c6f6f7000b4ee4e4958000001 --hash-key
0f1e2d3c4b5a69788796a5b4c3d2e1f0 --time 1765000000 --size 67108864`.
