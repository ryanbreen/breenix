# Swap

`swapon(2)`, `swapoff(2)`, `/proc/swaps`, `madvise(MADV_PAGEOUT)`, and the swap
figures of `/proc/meminfo`, `/proc/vmstat`, `/proc/PID/status`,
`/proc/PID/smaps`, and `sysinfo(2)`, on x86-64 and ARM64.

Sources: swapon(2), madvise(2), proc(5), sysinfo(2), and mkswap(8); the
`SWAP_FLAG_*` values from the published `sys/swap.h` interface; the header and
the `/proc/swaps` columns as observed on a reference system. The code is in
`kernel/src/memory/swap/` and `kernel/src/syscall/swap.rs`.

## Design

**What is swapped.** Pages of private anonymous mappings (`mmap`), when no other
process shares the frame and the page is not locked. The program's image, its
`brk` heap, its main stack, shared memory, and pages still shared after a fork
stay in memory.

**Areas and slots** (`areas.rs`, `slots.rs`). An area is one block device or
partition with a valid header. A slot is one page of it, with a reference count.
A slot is in use while a process's page, a write, or a read refers to it, and it
is not given out again until the last of them goes. A new page goes to the open
area of the highest priority, and areas of one priority take turns.

**Where a page is** (`shadow.rs`). Each page table has a small side table from
page to slot, under the page-table lock. The hardware entry of a swapped page is
an ordinary absent entry, so no walker of either architecture needs a new rule.
Fork, `munmap`, `MADV_DONTNEED`, exec, and exit handle the side table where they
handle the mappings.

**Out.** Under the mapping lock held alone, a batch of at most 32 pages is
unmapped, recorded, and flushed from the TLBs. The locks are then dropped and
the pages written. A slot names its page's frame until the write has reached the
device, so a page wanted back early comes from memory. After a failed write the
page stays in its frame and the area takes no more pages. A device that had no
memory for the write, as a loop device on a file can, is asked again 200 ms later.

**In.** A fault on a swapped page takes a reference to the slot, drops the
locks, reads the page into a new frame, and maps it if the entry is still the
same. A read error is SIGBUS. It never maps zeros or old bytes. The fault counts
as a major fault. A kernel copy that may not sleep gets EFAULT, as it does for an
absent page of a file; `futex(2)` brings the page back and tries again.

**When.** The `swapd` kernel thread starts at the first `swapon`. The page daemon
asks it for frames when clean file pages were not enough, and a fault that finds
no frame waits for one of its passes, at most four times. It goes round the
address spaces in turn. On x86-64 a page used since the last pass gets another
turn, unless the pass has already looked at 16384 pages. ARM64 entries carry no
such record here, so there the order alone decides.
`MADV_PAGEOUT` writes the caller's own range out at once.

**Off.** `swapoff` closes the area to new pages, brings each address space's
pages back, and removes the area when no slot is in use. If memory runs out, a
read fails, a signal arrives, or ten seconds pass without progress, it fails and
the area is on as before.

**Cost with no swap on.** One test in the fault path, and one in fork.

## Security

- Both calls need root (EPERM).
- A device is claimed while it is swap. It cannot be mounted, opened for writing,
  or made swap twice, and a mounted or open one is refused (EBUSY). So is each
  partition of the disk that holds the installed system.
- A slot is read only for the page that was written to it, into a frame that is
  mapped only after the whole page was read. No process can reach another's
  bytes through swap. The device itself keeps old pages, and only root can read it.

## Errors

| Case | errno |
|---|---|
| not root | EPERM |
| unknown flag, not a block device, a file on any filesystem, no valid header | EINVAL |
| a name that does not exist | ENOENT |
| mounted, open for writing, already swap, or on the installed system's disk | EBUSY |
| a loop device whose bytes are mounted or swap through another | EBUSY |
| `LOOP_CLR_FD`, or a new offset, limit, or block size, of a loop device that is swap | EBUSY |
| read-only device | EROFS |
| the header cannot be read | EIO |
| 32 areas are on | EPERM |
| no memory for the slots, or for the pages `swapoff` brings back | ENOMEM |
| `swapoff` of something that is not swap | EINVAL |
| `swapoff` interrupted by a signal | EINTR |
| `swapoff` made no progress for ten seconds | EBUSY |

## Differences from the plan and the reference system

- The plan put swap entries in the page tables. They are in a side table.
- Pages are chosen by going round in turn. There is no LRU list.
- `SwapCached` counts pages whose frame has not been given up yet. A page read
  back is not also kept in swap.
- A header that lists bad pages is refused with EINVAL.
- `SWAP_FLAG_DISCARD` discards the whole area once, at `swapon`, if the device
  can. Freed pages are not discarded one by one.
- A swap file is refused with EINVAL. Use a partition or a loop device. While the
  filesystem that holds a loop device's file is frozen, pages in that area cannot
  be written or read, and their processes wait for the thaw.
