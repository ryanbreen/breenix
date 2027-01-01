# A disk and its partitions

Root can change the partition table of a disk while partitions of it are in use, add a partition beside a mounted one,
and use it without a restart. Root cannot write to a mounted partition through the disk.

A partition is **in use** while a file system on it is mounted, it is swap, or a program has it open for writing.

## Who may write what

| Open for writing | While |
|---|---|
| A partition | EBUSY if any of its sectors are mounted, are swap, or belong to the persistent install ([the write fence](../metal/README.md#the-write-fence)) |
| The whole disk | Opens beside partitions in use. EBUSY if the disk itself is mounted or swap |
| Either one with `O_EXCL` | EBUSY while anybody else has a file system or swap on any of its sectors, or has them open for writing |

A write through the whole disk that touches a byte of a partition that is mounted, is swap, or is open with `O_EXCL` is
EBUSY, and it changes nothing, also not in front of that partition. The same goes for a partition that belonged to the
persistent install when the disk was opened, mounted or not. A write anywhere else is done: to the table, between
partitions, and to partitions that nobody has. If somebody mounts a partition while the disk is open, the next write
there is refused. One call moves 1 MiB at most, so a longer write can end in front of such a partition, as a short one.

Every way to write to a disk's node is one function, `DiskFile::write_to`: write(2), pwrite(2), and the vectored and
synchronous ones, also with `O_DIRECT`. `BLKDISCARD` asks the same question. A node has no shared mappings and no
fallocate(2) (both ENODEV), no `BLKZEROOUT`, and no `SG_IO` (both ENOTTY), so nothing goes past the rule. There is no
setting that turns it off.

The node has no cache: a write goes to the device, and a read comes from there. A mounted file system has a cache of its
own sectors, which nobody else can write, and gives it up at the unmount. So the disk and its partitions show the same
bytes, and nothing old is written back. What a mounted file system has not written yet shows after sync(2).

`kernel/src/block/claims.rs` knows who uses what, and `kernel/src/block/whole.rs` judges a write.

## The table

| Request | Answer |
|---|---|
| `BLKRRPART` | Reads the table again: GPT, or MBR with the logical partitions, from 5 on. EBUSY while a partition is in use |
| `BLKPG` add | A partition that overlaps no other. EBUSY if it does, or if the number is taken |
| `BLKPG` delete | EBUSY if it is in use, ENXIO if there is none |
| `BLKPG` resize | The new start must be the old one (EINVAL). A partition in use can be made longer. It cannot be made shorter than what was mounted, was made swap, or was opened (EBUSY) |

A mounted partition that was made longer has its new size at once in `/proc/partitions`, in `/sys/block`, and for
`BLKGETSIZE64`. What has it open or mounted keeps the size that it began with, and nobody else can write to the rest. The
file system uses the new space so:

- **ext2, ext3, and ext4:** unmount it, run e2fsck(8) and resize2fs(8), and mount it again. They do not grow while they
  are mounted: resize2fs stops with an error and changes nothing.
- **BreenFS** cannot grow. Its size is fixed when the volume is made.
- **Swap:** `swapoff`, `mkswap`, and `swapon`.

A disk that was made longer from outside, as a virtual one, has its new size after the next start.

## What a disk says of itself

| Request | `/sys/block/DISK` | |
|---|---|---|
| `BLKSSZGET` | `queue/logical_block_size` | The sector |
| `BLKPBSZGET` | `queue/physical_block_size` | From ATA words 106 and 209, from the topology of a virtio disk, and the preferred write of an NVMe namespace, or else the sector |
| `BLKIOMIN` | `queue/minimum_io_size` | The least that is written without a read first, or the physical block |
| `BLKIOOPT` | `queue/optimal_io_size` | 0 if the disk does not say |
| `BLKALIGNOFF` | `alignment_offset`, also of a partition | The bytes from its start to the next physical block |
| `BLKSECTGET` | `queue/max_sectors_kb` and `queue/max_hw_sectors_kb` | The most that the driver sends in one request |
| | `queue/rotational` | Whether it turns, by ATA word 217, and 0 for NVMe. The file is absent for a disk that does not say |
| | `queue/scheduler` | `none`: the requests go to the disk as they come |
| `BLKRAGET`, `BLKRASET`, `BLKFRAGET`, and `BLKFRASET` | `queue/read_ahead_kb` | How far a file system on it reads ahead, in sectors. Only an administrator sets it, and both pairs set the same |
| `BLKBSZGET` and `BLKBSZSET` | | The block of the node, for the one that has it open: a power of two from the sector to a page |
| `BLKGETSIZE` and `BLKGETSIZE64` | `size` | EFBIG if the sectors do not fit the number |
| `BLKGETDISKSEQ` | `diskseq` | A number that no other disk of this start of the system has had. A loop device gets another with each file |
| `BLKDISCARDZEROES`, `BLKGETZONESZ`, and `BLKGETNRZONES` | | 0 |
| `BLKFLSBUF` | | Root only. Writes out what the device has, as fsync(2) does |
| | `serial`, `device/model`, `device/vendor`, `device/rev`, and `device/subsystem` | The number and the names that a disk gives, the revision of its firmware, and the bus it is on. The vendor of an ATA disk is `ATA`, as on Linux. Only root reads the number (mode 0400). What a disk does not give is absent: a virtio disk has no names |

## Where Linux differs

Measured on the kernel of Debian 13, with loop devices:

- Linux lets root write into a mounted partition, through its own node and through the disk. Here both are EBUSY.
- Linux makes a partition shorter than the file system that is mounted from it. Here that is EBUSY.
- A mounted ext2 grows there.
- The chain of logical partitions ends here at the first record that is not sound: a loop, a record outside the extended
  partition, or one that overlaps another. Linux shows such partitions, and cuts what is past the disk.

## Limits

- A partition that was made longer while it was mounted can be made as short again as it was at the mount, and not
  shorter, also if the file system in it is smaller.
- On x86-64 hardware and in Google's cloud, a new partition on the system's disk takes a file system and is mounted
  read-only, since [the write fence](../metal/README.md#the-write-fence) has only the system's own partitions for a mount.
- A SCSI disk does not say its physical block size, because the driver does not ask for it.
- No driver has a discard, so `BLKDISCARD` is EOPNOTSUPP where it is not EBUSY.

## Sources

open(2), mount(2), swapon(2), ioctl_list(2), blockdev(8), addpart(8), delpart(8), resizepart(8), and sysfs(5); the
kernel's ABI document of `/sys/block`; NVM Command Set 1.0c, Figure 97, and NVM Express Base 2.0c, Figure 275; and the
Extended Boot Record as it is described in public and as sfdisk(8) writes it.
