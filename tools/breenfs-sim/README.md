# breenfs-sim

A host binary that runs the kernel's own BreenFS, VFS adapter, path cache, namei and buffer
cache source over a simulated virtio-blk device and a virtual clock, and reports bbench's disk
rows, exact counters and crash-consistency results in seconds. It exists so that a BreenFS
change can be priced and checked before any rig run.

```
scripts/breenfs-sim.sh quick [--variant NAME]   # reduced-scale rows, small crash set
scripts/breenfs-sim.sh full                     # full-scale rows, aging, full crash set, ENOSPC, faults
scripts/breenfs-sim.sh diff A.json B.json
scripts/breenfs-sim.sh crash --set small|full
scripts/breenfs-sim.sh calibration FULL.json --quick-secs S --full-secs S --out calibration.json
scripts/breenfs-sim.sh calibrate-sequential SITTING.json --out calibration.json
```

The rows start from the rig's root image for the calibrated commit, found in the bbench image
cache by its `build.json` (`BREENFS_SIM_IMAGE` names another image, `BREENFS_SIM_IMAGE_COMMIT`
another commit).

## What is simulated, and what is executed

| Part | How |
|---|---|
| BreenFS, VFS adapter, path cache, namei, buffer cache, page-cache entry points | The kernel source, compiled for the host (`src/main.rs` `#[path]` modules, the same wiring as `tools/vfs-host-tests`) and timed natively |
| Syscall layer | `src/sim/world.rs` mirrors `sys_open_from`, write, read (`regular_read.rs`), close, unlinkat, newfstatat, getdents64, fsync and the filesystem part of mmap over the real namei and `user_path::copy_path` |
| Device | `src/sim/disk.rs`: virtio-blk with WRITE and FLUSH only and a volatile cache; each call is booked on one device timeline with the costs in `src/sim/costs.rs` |
| Clock | `src/sim/engine.rs`: a foreground and a commit-worker timeline in one host thread. Native time accrues to the line that runs; device calls, the copy into the simulated disk and the observer's own cost are taken off it |
| Commit worker | `World::service` runs the worker's passes when its epoch moves (after a wake IPI) or its deadline falls due. A pass a foreground drives in place of the worker moves to the worker line |
| Mount-lock contention | A foreground mount-lock attempt inside a worker hold waits for the hold's end plus a hand-off |
| Modeled constants | Only what the host does not execute: syscall entry and exit, descriptor install and close, cross-CPU wake and resume, and the device. Each has one physical meaning and a source in `costs.rs`; they are not fitted to rows |

## Crash mode

ACE-style workloads (up to three core operations: create, append, unaligned overwrite, rename,
link, unlink, truncate, a background publication, each optionally followed by an fsync) run on a
64 MiB volume with each write and flush recorded. At each flush boundary the replay builds the
durable image plus a bounded family of the writes issued since (the empty and the full set, each
subset when there are at most 5 or 8 writes, otherwise prefixes, single omissions and singles)
and torn variants. Each image must pass `breenfs-check --full`, mount with the real recovery
code, accept a new file and its fsync, and equal one whole operation's state: no later than the
last operation started, no earlier than the last change, before its fsync, to each file whose
fsync was acknowledged. `BREENFS_SIM_CRASH_SELFTEST=1` runs the negative control (a device that
loses its last completed flush), which must fail.

Two groups of workloads write in place: five write a file's own bytes again before and after a
commit, and six writers that take turns write pages of their files again and make small files
before, during, and after one commit. There each recovered page must be one whole version, no
older than the last one an fsync confirmed.

Nine workloads start on a volume that is full to its end: a delete and the write that takes its
room, writes in place, a file cut and grown again, a hole, a write that has no room, and names.
Each recovered volume must take a write in place, a delete, and then a new file. The report
lists what was refused in `refused_when_full`. `crash --set disk-full` runs these alone.

Four workloads remove, cut, and grow again a file of 1200 extents, which takes several commits.
`crash --set torn` runs these alone.

`full` also fills a volume to ENOSPC with data and with files, and runs the named fault sites
(space allocation, sync receipt, cold node read, inode copy, dirty page, commit node), each in a
child process because a refused infallible allocation aborts.

## Variants

`--variant NAME` applies `variants/NAME.patch` (against the repository root) to a copy of
`kernel`, `libs` and `tools`, builds it in its own target directory under the cache
(`BREENFS_SIM_CACHE`), runs `quick` on both and prints `diff`. `variants/d8.patch` switches on
deferred admission.

## Environment

- `BREENFS_SIM_IO_LOG=FILE`: each device request of the first sample, one JSON line each.
- `BREENFS_SIM_DUMP=DIR`: the kernel-format counter text of each case.
- `BREENFS_SIM_TRACE=1`: the reservation ledger once per 1000 operations.
- `BREENFS_SIM_JOURNAL=0`: fresh simulator fixtures use v1 and fsync uses checkpoints on
  supplied images. The default uses the journal on journalled images. For journal runs
  with an older v1 image, make a copy and run `breenfs-convert` on it before passing
  it to the simulator.
- `BREENFS_SIM_FSYNCS=N`: fsync calls per round instead of 32. The rig's paired rounds take 8
  samples of bbench's 1,000 calls before small-files.
- Set `BREENFS_SIM_SEQUENTIAL_PROFILE=1` to use the current isolated sequential
  profile. The model charges flushes by data volume and accounts for memory held
  by checkpoint copies until publication ends.
- `BREENFS_SIM_DIRTY_LIMIT_MULTIPLIER=N` changes the hard dirty limit and the
  write part size, which is half that limit. `BREENFS_SIM_BACKGROUND_DIVISOR=N`
  changes the background trigger.
  `BREENFS_SIM_OVERLAP=0` runs the worker serially, charging publication delay
  elsewhere on the same foreground timeline, so compare whole-row latency in that control.
- Set `BREENFS_SIM_MMAP_TRANSFER=1` in `sitting --cases file-map` to measure
  the transfer path alongside direct lazy publication. The simulator reports
  the filesystem time and counts direct publications.
- Set `BREENFS_SIM_CHECKPOINT_DIRECT=1` with the sequential profile to estimate
  the gain if each eligible checkpoint run gets direct-map backing. The rig
  accounts for allocator fallback when a contiguous block is unavailable.

Calibration results and their explanations are in `calibration.json`; design notes and
deviations are in `docs/plans/breenfs-v2/NOTES.md`.

## Reproduce the sequential calibration

Set `BREENFS_SIM_IMAGE` to the staged root image whose SHA-256 matches
`sequential_write.rig_image_sha256` in `calibration.json`. From the repository
root, run one full sequential sample with the stock checkpoint model.

```sh
BREENFS_SIM_SEQUENTIAL_PROFILE=1 scripts/breenfs-sim.sh sitting \
  --cases sequential --rounds 1 --round-size 1 --json sequential.json
scripts/breenfs-sim.sh calibrate-sequential sequential.json --out tools/breenfs-sim/calibration.json
```

The isolated section checks exact publication and flush counts and a 25%
band for admission wait, the final fsync and total write time. The top-level
pass aggregates the isolated section with the historical mixed-workload
checks covered by the gate. Mmap is reported as an observation per DEV-299(3d).
