# ARM64 disk.create writeback regression

Breenix's E6 round 1 ran at 0.885385 s for 10,000 creates, or 21.26× its
paired Linux row. After #3341 removed the flat block-cache index, create
still took about 1.44 s. The historical stat and walk ranges overlap.

## Split kernel and userland

The two disk-only runs use the same `713577c8` kernel ELF, Linux benchmark
source, rig shape, fresh 8 GiB image geometry, and case order
(`--cases fsync,small-files,walk,sequential`). For the second run, build the
userland and hosted toolchain staging at #3328's first parent, `86ea55b1`,
then use the same BreenFS formatter as the main E6 leg. The E6 image has
the aarch64 E6 generation marker. The earlier image uses the preceding
targets and libc. The rig verifies the inputs and the guest bbench upload
by SHA-256. The common kernel digest starts with `160c2fa52e9b`.
The E6 root and bbench digests start with `036775b95e8a` and
`e75cb8a7694f`. The rebuilt pre-#3328 inputs start with `7a2941073ca9`
and `774adeb085b9`.

| Disk-only run | Breenix create median and range | Linux median | Ratio |
| --- | ---: | ---: | ---: |
| `disk-create-e6-20261128` | 1.472 s (1.279–1.488) | 0.041288 s | 35.65× |
| `disk-create-pre3328-20261128` | 1.496 s (1.258–1.504) | 0.041710 s | 35.87× |
| `disk-create-suspect-20261128` | 0.912 s (0.896–0.988) | 0.041074 s | 22.20× |

Both guests completed five samples per disk row in each run. The two
userlands give overlapping create ranges. The change under test reduces
create by 38% with disjoint ranges. The stat and walk ranges overlap
between the main E6 and diagnostic legs. Both guests' series for each
run are in Vigil.

## Fault and control

The timer in `userland/bbench/src/io_work.rs:69–75` encloses 10,000
`fs::write` calls with 128-byte payloads. BreenFS charges the dirty
page for each write against the mount budget. Admission requests
publication above half the budget and can wait for publication at the
full budget (`kernel/src/fs/breenfs/vfs.rs:3535–3552`).

On main, `kernel/src/fs/breenfs/vfs.rs:2556` drains each file through
`DirtyPages::write_runs`. `kernel/src/fs/breenfs/dirty.rs:189–191`
reserves 1 MiB for each run before examining how many pages are adjacent.
E1-9 (#3324) moved allocations above 512 KiB to vmap
(`kernel/src/memory/kmem_core.rs:469,490–503`). Each 1 MiB allocation
takes and maps 256 frames (`kernel/src/memory/large.rs:433–435`).
Dropping it unmaps and flushes the range before returning the frames on
ARM64 (`kernel/src/memory/kva.rs:420–443,475–501`). The reserve was
already present before E1-9 and became expensive after its routing change.
The saved E1-9 series measured five create samples on each side.

| E1-9 | Saved Breenix series ID | Create median and range |
| --- | --- | ---: |
| Before | `e1-9-before-c071520d-20261128-breenix` | 0.945 s (0.898–0.987) |
| After | `e1-9-after-504e59f1-20261128-breenix` | 1.434 s (1.394–1.465) |

| Candidate | Create-path source reading |
| --- | --- |
| E3-5 (#3322) | Initializes a readahead field when opening a descriptor. Its workers fill read or mmap windows. The benchmark writes new files and issues no read or fadvise in its create loop. |
| #3323 | Retains verified runs across BreenFS read and fill retries. The first partial write to a new inode has no existing extent to read or reuse. |
| Rest of #3330 | Cache snapshots retain their payload sizes and now report allocation failure. The update-only read is used by ext2. The writable-mount and advisory-lock registries are outside these creates. Cache staging remains in both control legs. |
| E2.7 (#3321) | Enables IRQs in the x86 syscall dispatcher and changes the x86 PCI queue locks. The ARM64 syscall park baseline remains false. |

The candidate A/B changes only dirty-run buffer construction. It uses the
same E6 image and bbench binaries as the first run and repeats the same
disk case order. The prediction was a lower create median after removing
the vmap work from each single-page drain. The local-only diagnostic
kernel was built at `49a804a06`. Its image and bbench hashes match the
E6 leg's stamps.

## Fix and check

Pass single pages directly to the existing writer, clipped to EOF. Coalesce
adjacent pages into a fallible buffer sized to the run. The extent length
limit stays at 256 pages, and publication uses the existing filesystem
writer and durability sequence.

DEV-39(2) detail. Size the buffer to the run before EOF because the
256-page format limit caps extent length and does not require a maximum-sized
scratch allocation for shorter runs.

The deterministic check creates and writes eight distinct 128-byte files,
closes them, then drives the production sync path through a host-backed
BreenFS mount. It counts requests above the 512 KiB span limit on the
publication thread and verifies the file bytes after sync.

The check-first commit `02857fc19` records eight vmap-sized allocations
for eight creates on the old code. The multi-page host check measures the
largest allocation while draining two adjacent pages and verifies that the
writer receives their bytes in one run.

## Create recovery

Create now sits within round 1's spread. The saved full rig at `35e9cce0`
(`disk-create-after-20261128-breenix`) measured a 0.929 s median and
0.925–0.993 s range. Round 1 (`e6-4-after-89310a49-20261128-breenix`)
measured 0.885 s with a 0.863–0.947 s range. Both series have five samples.
