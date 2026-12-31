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

**Areas and slots** (`areas.rs`, `slots.rs`). An area is one block device,
partition, or regular file with a valid header. A file is one through a loop
device, which `swapon` makes for it, so all that follows of loop devices is true
of it. A slot is one page of an area, with a reference count.
A slot is in use while a process's page, a write, or a read refers to it, and it
is not given out again until the last of them goes. A new page goes to the open
area of the highest priority, and areas of one priority take turns.

**Where a page is** (`shadow.rs`). Each page table has a side table from page to
slot, under the page-table lock, with four levels of 512 places. The time a page
takes to come or go does not depend on how many others there are or how far apart
they lie. The hardware entry of a swapped page is an ordinary absent entry, so no
walker of either architecture needs a new rule.
Fork, `munmap`, `MADV_DONTNEED`, exec, and exit handle the side table where they
handle the mappings.

**Out.** Under the mapping lock held alone, a batch of at most 32 pages is
unmapped, recorded, and flushed from the TLBs. The locks are then dropped and
the pages written. A slot names its page's frame until the write has reached the
device, so a page wanted back early comes from memory. After a failed write the
page stays in its frame and the area takes no more pages, whatever a later
`swapoff` that fails does. A device that had no memory for the write, as a loop
device on a file can, is asked again when memory comes free, 200 ms later at the
latest, and until then new pages go to the other areas.

**In.** A fault on a swapped page takes a reference to the slot, drops the
locks, reads the page into a new frame, and maps it if the entry is still the
same. A read error is SIGBUS, and maps no page, unless another fault has brought
the page back. A read that the device had no memory for is made again when memory
comes free, 200 ms later at the latest, for at most 30 seconds. A swap-in that finds no frame waits as any other
fault does (**When**), and the fault then looks again. It counts as a major fault.
A kernel copy that may not sleep gets EFAULT, as it does for an absent page of a file;
`futex(2)` brings the page back and tries again, with the deadline it had. So does
`clone(2)` with `CLONE_CHILD_SETTID` when the page for the ID is in swap.

**Memory for the way.** A page often goes and comes when there is no memory, and
the way can need some: a loop device's worker looks up blocks of its file. `swapd`,
a read from swap, and the loop worker while it serves swap run under
`task::park::Paging`. So does a commit of a BreenFS filesystem that swap goes
through: the loop worker syncs its file after each 1 MiB of swap's writes, and with
the swap file there that sync waits for the commit. The same holds for one that has
the filesystem of the swap file in a file of its own, and so on down
(`block::loops::serves_swap`). A commit of any other filesystem gets nothing that is
set aside, and waits for ordinary memory. A commit copies the data that it writes in
pieces of at most 1 MiB, and frees each once it is written, so its data and the least
metadata take 1.2 MiB, however much any program wrote to that filesystem since the
last commit. The rest of its metadata stays in memory until it is durable, and grows
with the number of separate extents, files, and names that changed. On the host, a
commit took this much in all:

| What changed since the last commit | Memory |
|---|---|
| 16 MiB in one piece | 1.2 MiB |
| 16 MiB in separate pages of 4 KiB in one file | 2.7 MiB |
| 200 MiB in separate pages of 4 KiB in one file | 2.8 MiB |
| 4096 new files | 4.2 MiB |
| 16384 new files | 10.6 MiB |
| a page in each of 256 files spread over 16384 | 9.5 MiB |

A request of any of these that is refused is made
once more with the frames below the zones' `min` mark, of which no other request
takes more than an interrupt handler's half, and the heap's emergency reserve
(`Ctx::Paging`). Such a request for a page or less takes one page at most, and what
is left of that page serves only these requests until the page goes back. A read of
an ext2 file goes straight into the caller's buffer.

`min` is a 1024th of memory and at least 0.5 MiB. On a machine with 1 GB or less
that is no more than one piece of a commit's data. While an area is on a loop
device, 4 MiB more are set aside, whatever the size of the machine. These go to a
request at once when no other frames are left, as looking for pages to evict first
would find none for each of them:

| Memory | Set aside with no swap file | With one |
|---|---|---|
| 512 MB | 0.5 MiB | 4.5 MiB |
| 1 GB | 1 MiB | 5 MiB |
| 2 GB | 2 MiB | 6 MiB |
| 32 GB | 32 MiB | 36 MiB |

A commit can need more than that, as the first table shows. Each time one is
refused, twice as much as before is set aside until it is through, up to 64 MiB and
a 16th of memory. What comes free is then kept for the commit, and no other request
takes it first. When it is refused again after memory could have come free, it also
asks `oomd` for a process to end (**When memory runs out**), and goes on with the
memory of that one. It has given back what it had by then, so `oomd` can find a free
frame and end none. From the next refusal on, the commit therefore insists, and a
process ends unless one has since the last request, or more memory is free than there
was at that one, be it one frame. The commit then tries with that memory first. It
does so 16 times in a row at most, or frames that come and go could hold it up for
good. A limit: after those, a process ends even if enough memory has come free since
the last try. The replay of what was written during the last commit, which comes
before the next one, does the same. If each process is exempt, the commit waits until
one ends or gives memory back.

**When.** The `swapd` kernel thread starts at the first `swapon`. The page daemon
asks it for frames of the zones that are short when clean file pages were not
enough, and a fault that finds no frame, for a new page, a copy-on-write copy, or
a page to read from a file or from swap, waits for one of its passes, at most four
times in all. So does a fault whose filesystem or disk has no memory for the read
of a file's page. `swapd` goes round the
address spaces in turn; a process made during a round has its turn in the next. On
x86-64 a page used since the last pass gets another
turn, unless the pass has already looked at 16384 pages. ARM64 entries carry no
such record here, so there the order alone decides. A pass ends after 1048576
pages and processes, and the next goes on from there.
`MADV_PAGEOUT` writes the caller's own range out at once, and maps the pages
again that the device had no memory for. A kill ends it between batches. With or
without swap, it also starts the writeback of the dirty pages of shared file
mappings in the range, as `msync(MS_ASYNC)` does. Those pages stay in memory. When
part of the range is not mapped, the rest is done and the call gives ENOMEM.

**System calls.** A system call that the kernel had no memory for is made again only
when it is known to have changed nothing (`memory/refused_call.rs`). The table in
`syscall/again.rs` has an answer for each call:

- it changes nothing, as `stat`, or asks for its memory before its first change, as
  `open`, `pipe`, `fork`, `execve`, and `mmap`: the whole call is made again. On a
  path where that does not hold, as for an open that may have made a file, it says so
  itself (`oom::only_once`).
- it moves data or waits, as `read`, `write`, `sendmsg`, `accept`, and `poll`: it
  waits inside, at the place of the request and before it has moved anything
  (`oom::with_memory`), and is never made anew. Once it has moved something, it
  answers with that. A write with `O_DIRECT`, `O_SYNC`, or `O_DSYNC` promises that
  its bytes are on the disk, so there a flush without memory is the call's error.
- all others give ENOMEM, as `mprotect`, `rename`, `ioctl`, and the calls for System V
  IPC. A new call is one of these until somebody has looked at it.

A kernel built for tests counts the changes a call makes, to files, descriptors,
names, queues, and children, and stops when a call that has made one is made again.

The allocator only notes in the thread that it refused a request, since it cannot
know what its caller holds. One function waits, where the thread holds nothing: for
the page daemon and one pass of `swapd`, at most a second, and for memory that comes
free, as from a process that has just ended, at most 200 ms. It does so four times at
most. A wait in which memory came free, which others can have taken, does not count
for the first 30 seconds. Frames that were free when the wait began, and were not
enough, are not such memory. After that the call gives ENOMEM. When no memory is on
its way, with nothing to reclaim or to swap, no process that ends, and no fault that has
just asked for one to be ended, it looks once more after 10 ms and gives ENOMEM then.

It is an ordinary interruptible wait: a signal with a handler ends it, and the call
restarts or gives EINTR as signal(7) says for that call, and a stop and a tracer work
as in any other wait. So an interrupt handler, a holder of a lock, and a thread that
moves pages to swap never wait there. No process is ended for a system call, and none
of these waits:

- a refusal by a limit: of a memory group, `RLIMIT_AS`, or another resource limit;
- a request for more than an eighth of memory at once;
- `swapoff` that finds no room for the pages of its area.

A time limit of the call, as of `poll`, goes on during the wait.

A call can still give ENOMEM while other processes fill all of memory and swap. With
swap in a file, `proc-dev/calls-in-full-memory` finds this often. The cause is open.

**When memory runs out.** A fault that `swapd` could not help, or that has no swap to
wait for, asks the kernel thread `oomd` to end a process (`memory/oom.rs`). It waits
first for memory that is on its way: of a process that has just ended, from `swapd`,
or from the page daemon, until that has found no page to free and has let go of the
files and directories that only the path cache holds. Then it sends SIGKILL to the
process with the most points (`memory/oom_score.rs`): its pages in memory, in swap,
and as page tables, and `/proc/PID/oom_score_adj` thousandths of all memory and swap. The first process and
those with an adjustment of -1000 are exempt, with all that share their memory.
`/proc/PID/oom_score` shows the number that Linux 7.0 shows for the same sizes. The
kernel log names the process that asked and the one that was killed, and `oom_kill`
in `/proc/vmstat` counts them. The next process is chosen when the first has given
its memory back, or after five seconds. A system call that finds no memory waits
for it (**System calls**), and ends no process.

A turn of `oomd` ends no process while a frame is free. A fault can need more than
one, for a page table, for example, and then asks again. In the last four of its 16
turns it insists, and says with how many free frames it tried. A process is ended
then only when a try has failed for which as many frames were free as are now. When
more are free, or a process that was ended has given its memory back, the fault tries
again first. Frames that come and go, but are never more than before, can put this
off 16 times. The fault does not give up meanwhile.

A fault that got no memory after these turns, with nobody left to end, ends its own
program with SIGKILL, for example when every process is exempt. That holds for a page
of the stack and for a copy of a shared page too. The first process goes on to
insist instead, since the system ends with it. When nobody is left to end, each turn
waits up to 200 ms for memory. A login shell has no exemption, as on Linux:
when it has the most points, it is ended, and the programs in the foreground of its
terminal get SIGHUP.

**Off.** `swapoff` closes the area to new pages, brings each address space's
pages back, and removes the area when no slot is in use. A page that several
processes have is read once, into one frame that they share copy-on-write, so
`swapoff` needs no more frames than the area has pages. While it runs, a fork
first brings back the caller's pages in that area, so processes that fork cannot
keep it on. For a file it returns after the file is closed, so its filesystem can be
unmounted next. If memory runs out, a read fails, a signal arrives, or ten seconds
pass without progress, it fails and the area is on as before, without the frames
it had read pages into.

**Cost with no swap on.** One test in the fault path, and one in fork.

## Security

- Both calls need root (EPERM).
- A device is claimed while it is swap. It cannot be mounted, opened for writing,
  or made swap twice, and a mounted or open one is refused (EBUSY). So is each
  partition of the disk that holds the installed system. The whole disk opens
  beside a partition that is swap, and refuses each write to that
  ([a disk and its partitions](partitions.md)).
- A slot is read only for the page that was written to it, into a frame that is
  mapped only after the whole page was read, with the permissions the page has at
  that time. No process can reach another's bytes through swap.
- The device keeps old pages. Only root can read a device node. A swap file, and
  the file behind a loop device, must be root's, with no permission for the group
  or others (EACCES; Linux only warns).
  An open made before the permissions were taken away still reads it, so make the
  file with mode 0600.
- No other loop device has any of an area's bytes: `swapon` is refused while one
  does, or while one that did is still closing the file, and an attachment, a move, or a growth that would give it some is refused
  while the area is on.
- No descriptor opened earlier can write to an area. `swapon` is refused while
  any but the loop device's own can write the file: one that was opened before
  the file was root's, or a copy of the one it was attached with. After that only
  root can open the file, and root's writes are refused too.
- A swap file keeps its names while it is one, so `swapoff` finds it by its path:
  unlink(2), and rename(2) of another file over it, are EPERM. It can be renamed
  itself. It is neither written nor cut (ETXTBSY).

## Errors

| Case | errno |
|---|---|
| not root | EPERM |
| unknown flag, no valid header, neither a block device nor a regular file | EINVAL |
| a file with a hole anywhere before its end, or on a filesystem without a disk, as tmpfs | EINVAL |
| a file that was removed before `swapon` got to it | ENOENT |
| unlink(2) of an active swap file, or rename(2) over it | EPERM |
| a write to an active swap file, or a change of its length | ETXTBSY |
| a file on a read-only filesystem | EROFS |
| a file that a program has open for writing, or that is mounted or swap through a loop device | EBUSY |
| a running program's file | ETXTBSY |
| a name that does not exist | ENOENT |
| mounted, open for writing, already swap, or on the installed system's disk | EBUSY |
| a loop device while another device has some of the same bytes | EBUSY |
| a loop device while another descriptor can write its file | EBUSY |
| a loop device on a file that is not root's, or that the group or others may use | EACCES |
| a loop device that is given, moved to, or grows into bytes of an area | EBUSY |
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
- `SwapCached` counts pages that the device has and a frame has too. Those are
  the ones `swapoff` has read back for several processes: any other page read
  back leaves swap, and one whose write has not ended, or failed, is not on the
  device.
- A header that lists bad pages is refused with EINVAL.
- `SWAP_FLAG_DISCARD` discards the whole area once, at `swapon`, if the device
  can. Freed pages are not discarded one by one, so the policy for those alone
  (`swapon --discard=pages`) is accepted and has no effect.
- A swap file is on a loop device of its own while it is swap, which `losetup`
  and `lsblk` show, and which goes with `swapoff`. `/proc/swaps` names the file,
  of the type `file`. While the
  filesystem that holds a loop device's file is frozen, pages in that area cannot
  be written or read, and their processes wait for the thaw. `swapd` waits too if
  it was writing one, and with it each fault that waits for a pass.
