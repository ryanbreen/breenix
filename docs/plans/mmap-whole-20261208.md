# memory.driver-mmap: the whole call, user to user (2026-12-08)

Ruling DEV-310(5); process DEV-295(5). The earlier round (PR #3629, closed) ranked the
instrumented `sys_mmap` body. It left part of the row's time outside that body. This round
traces the whole call the bench times, and its parts sum to that time. It then measures the
row's noise on main and changes the largest attributed cost.

## What the row times

`userland/bbench` case `file-map` (`src/main.rs`) times one call:
`Instant::now()`, then `bu_sys::bench::Mapping::new` (libc `mmap` of the 64 MiB fixture,
`PROT_READ`, `MAP_PRIVATE`), then `Instant::now()` again. That difference is `map_ns`, the
`memory.driver-mmap` row. The touch pass (`touch_ns`, one 8-byte read per 4 KiB page) and the
`munmap` in `Mapping`'s drop come after the second clock read, so they are outside `map_ns`.
The Linux guest runs the same binary and the same loop.

On Breenix `Instant::now()` is a `clock_gettime` system call
(`libs/libbreenix-libc`). So the window runs from the first clock call's body through its
return to EL0, the `mmap` system call, and the second clock call's entry up to its timer read.

## The trace

A profile-kernel-only ring (`kernel/src/profile/calltrace.rs`, dump version 5) records a
32-byte event at each of these points:

- the syscall handler's entry and exit;
- the profile scope's entry and exit;
- the body's entry and exit;
- the return path's last point before the register restore (`note_return`);
- fault and IRQ scope entry and exit;
- a calibration pair at each mmap entry;
- numbered marks inside `sys_mmap` and BreenFS's `try_publish_lazy_private`.

A production kernel compiles the ring out (`cfg(feature = "profile")`).
`scripts/profile/calltrace_report.py` finds each traced 64 MiB `mmap` and the same thread's
clock calls on either side. It splits the window from the first clock body's exit to the
second clock body's entry at those points, and compares the window with the sample's
receipt `map_ns`. Each sample's window has to be free of IRQs, faults and migration to
count.

### Profile 1: `2981bef25`, 30 samples (30 clean)

The profile run held the bench lock once and used 30 warm samples of `file-map`. The window
mean is 2,453 ns against a receipt `map_ns` mean of 2,497 ns. The median difference between
receipt and window is 42 ns, which is the timer read inside each clock body. The parts sum
to the measured call within 2%.

| Segment | Mean ns | Share |
|---|---:|---:|
| clock 1 return to EL0 (braking, custody, signal check, reschedule check, TTBR0) | 96 | 3.9% |
| ERET, EL0 to the mmap SVC, frame save | 167 | 6.8% |
| mmap entry (calibration 17, scope 25, decode 17) | 59 | 2.4% |
| descriptor check (process manager, descriptor table) | 93 | 3.8% |
| length check, POSIX shared-memory check | 94 | 3.9% |
| `file_mapping` (process manager, descriptor snapshot) | 242 | 9.9% |
| flag checks, address-space reference | 46 | 1.9% |
| filesystem publication guard taken | 422 | 17.2% |
| mapping lock taken | 40 | 1.6% |
| limits, VMA room, placement | 225 | 9.2% |
| file binding registration (`file_map::bind`) | 143 | 5.8% |
| VMA insertion | 111 | 4.5% |
| mapping lock and publication guard released | 304 | 12.4% |
| return, request references released | 215 | 8.8% |
| mmap return to EL0 | 70 | 2.9% |
| ERET, EL0 to the clock SVC, frame save | 101 | 4.1% |
| clock 2 entry and decode | 25 | 1.0% |
| **Window** | **2,453** | 100% |

### Profile 2: `25bb6133c`, 30 samples (29 clean)

Nine more marks split the publication guard, and two more split sys_mmap's return. Each
record costs about 47 ns in the body's context. The calibration pair runs warm and reads
less. So the 12 extra records raise the window to a mean of 3,020 ns. The receipt mean is
3,046 ns, and the median of receipt minus window is 1 ns.

| Segment | Mean ns | Share |
|---|---:|---:|
| kernel entry, exit and EL0 (both clock halves, mmap entry and return, both ERETs) | 570 | 19% |
| descriptor check | 102 | 3.4% |
| length and POSIX shared-memory check | 116 | 3.9% |
| `file_mapping` | 239 | 7.9% |
| flag checks, address-space reference | 55 | 1.8% |
| publication: writable and node checks | 98 | 3.2% |
| publication: mapping binding gate taken | 233 | 7.7% |
| publication: filesystem state lock taken | 60 | 2.0% |
| publication: front-end and refresh lookups | 75 | 2.5% |
| publication: inode lookup and checks | 126 | 4.2% |
| publication: node lookup | 72 | 2.4% |
| publication: `resync_unbound` | 26 | 0.9% |
| publication: bind closure called | 138 | 4.6% |
| mapping lock taken | 43 | 1.4% |
| limits, VMA room, placement | 234 | 7.8% |
| `file_map::bind` | 159 | 5.3% |
| VMA insertion | 131 | 4.3% |
| mapping lock released, `pin_mapping` | 119 | 3.9% |
| publication: filesystem state lock released | 30 | 1.0% |
| publication: binding gate released | 155 | 5.1% |
| return to `sys_mmap` | 23 | 0.8% |
| descriptor snapshot and node reference released | 201 | 6.7% |
| address-space reference released, return | 14 | 0.5% |
| **Window** | **3,020** | 100% |

Grouped by work:

| Work | Mean ns | Share |
|---|---:|---:|
| BreenFS lazy publication (checks, binding gate, state lock, lookups, releases) | 1,132 | 37% |
| kernel entry, exit and EL0 | 570 | 19% |
| descriptor handling (three process-manager lookups, snapshot release) | 658 | 22% |
| the mapping itself (mapping lock, placement, bind, VMA insertion) | 567 | 19% |

The largest group is the BreenFS lazy publication. Within it the largest piece is exec's
binding gate: 233 ns to take it and 155 ns to release it, 388 ns together. The gate is a
`spin::RwLock` on the file's `MapShared`. Its release masks interrupts, takes the wait
queue's lock, fences and reads the owed-wake count, whether or not a thread waits.

Profile overhead inflates each lock acquisition by a tally and each mark by one record.
The unprofiled call is about 1.7-2.1 us in the noise run below, against 2.45 us in
profile 1.

### What the earlier round's 36-50% was

The earlier round measured the body against `map_ns`. The rest of the gap is:

- the two clock half-calls the window contains (about 120 ns in profile 1);
- the mmap call's kernel entry and exit plus both EL0 transitions (about 400 ns);
- the request references that `sys_mmap` releases after its body's last mark (about 200 ns).

On Linux, `clock_gettime` runs in the vDSO, so its `map_ns` holds one system call where
Breenix's holds two half-calls and one more kernel entry and exit.

## Noise: main against main

Main `00e8d0eaa` ran against itself for 5 pairs, with rounds of 8 and the `file-map` case
only. The halves are recorded in Vigil as `mmwhole-noise-a-00e8d0eaa-20261208` and
`mmwhole-noise-b-00e8d0eaa-20261208`, each with its `-breenix` and `-linux` series.

| Row | Half A paired median [95% CI] | Half B paired median [95% CI] | Result |
|---|---:|---:|---|
| `memory.driver-mmap` | 1.527 [1.333, 1.627] | 1.660 [1.587, 1.709] | no change |
| `memory.driver-map-touch` | 0.5473 [0.5292, 0.5765] | 0.5509 [0.5245, 0.5675] | no change |
| `memory.driver-touch` | 0.5467 [0.5287, 0.5758] | 0.5503 [0.5239, 0.5668] | no change |

Identical trees moved the mmap row's paired median by 0.13 (8%) between sittings. The two
intervals overlap. Each interval is 0.12 to 0.29 wide. A change has to move the row by
about 0.15, roughly 180 ns of the call, before two sittings of this size can separate it.

### The sequential case disturbs Breenix's following rounds

The earlier round's sittings ran `file-map` and `sequential` together. Their receipts show a
pattern. Breenix rounds that follow a Linux round were about twice as slow as Breenix rounds
that follow a Breenix round, in both `map_ns` (round ratios 2.5-3.3 against 1.4-1.7) and
`touch_ns`. Linux rounds were not affected. The pattern depends on which system leads a
pair, so the paired median depends on the pair count's parity. The interval that
results is wide: the earlier round's mmap row ran 1.500-2.854.

The `file-map`-only noise run shows no lead-order effect. The likely cause is the other
guest's 1 GiB `sequential` writes leaving host memory or cache state that the paused Breenix
guest pays for when it resumes. This round has not shown that cause directly.

Deviation from the brief, in one sentence: the 8-pair comparison ran the three memory rows in a
`file-map`-only sitting and `disk.sequential-read` in a `sequential`-only sitting, so the
sequential case does not widen the memory rows' intervals.

## The change tried: lazy private publication without the binding gate (reverted)

Commit `1cbcf3801` made this change. `4106f511d` reverts it, because the paired proof below
shows no change on the mmap row (8 of 8 pairs per half).

Exec (`fs/vfs/exec.rs`) is the gate's only writer. It takes the gate exclusive while it copies
an image, so that no new binding can change what it copies or invalidate its decisions:

- `read_image` clears set-ID bits when `may_change_exec_image` is true. That check counts
  bindings with `shared && may_write` and dirty cache pages.
- mmap's text-busy refusal (`refuse_text_busy`) refuses only `shared && may_write`, and
  `deny_write` rises from 0 only under the exclusive gate.

The gate has two readers. `map_file`, mmap's transfer path, takes it shared and keeps it.
BreenFS's `try_publish_lazy_private` takes it shared, and the change dropped that. `sys_mmap`
calls the lazy path only when `flags & 3 == MAP_PRIVATE`. `bind_pending` sets a binding's
`shared` from the same flags, so `may_change_exec_image` skips a lazy binding and
`refuse_text_busy` passes it. Only the fault path for a shared writable binding marks a cache
page dirty (`set_dirty(index, true)` sits under `if shared && prot.contains(WRITE)`). A private
store copies the page first. The filesystem state lock kept covering the publication. The
change's test `lazy_publication_outside_the_gate_binds_private_only` in
`tests/file_map_binding_gate_structure.rs` pinned these three facts, and it went with the revert.
<!-- claim-lint:ok: tests/file_map_binding_gate_structure.rs at 1cbcf3801 pinned these three facts (3 of 3 passed). -->

The gate's writer and readers are the three call sites `git grep` finds for
`block_mapping_bindings` and `allow_mapping_binding` (`fs/vfs/exec.rs`, `syscall/mmap.rs`,
`fs/breenfs/vfs.rs`).

The earlier round tried the same change (`3ba00165b`) inside a combined candidate whose
paired intervals were 1.4 wide. This round measures it alone.

### Profile 3: `53bc0029a` (the change merged with main `eec8511f8`), 30 samples (30 clean)

Removing the gate also removed mark 12, one record. The window's median is 3,312 ns, against
2,958 ns in profile 2, and its mean is 3,835 ns. The receipt minus window median is 41 ns.
The 15-minute load during this hold was higher than during profile 2's hold. Segments the
change does not touch rose with it. The table gives medians in ns from both profiles.

| Work | Profile 2 | Profile 3 |
|---|---:|---:|
| publication take side (checks through the state lock held) | 292 | 271 |
| publication release side (state lock, gate, backend return) | 167 | 42 |
| kernel entry, exit and EL0 | 583 | 625 |
| descriptor handling | 625 | 833 |
| the mapping itself | 667 | 792 |
| **Window** | **2,958** | **3,312** |

The two segments the change targets fell by about 146 ns. The release side accounts for
most of it, because there the change removed the wait queue's lock, the interrupt mask and
the owed-wake fence. The take side kept most of its cost, most likely because the first touch of the file's
mapping state moved from the gate to later steps.

### Paired comparison, 8 pairs

Before is main `eec8511f8` in a detached worktree. After is `53bc0029a`. Each half had its
own Linux run, rounds of 8, and Linux leading odd pairs. The memory rows ran in a `file-map`
sitting and `disk.sequential-read` in a `sequential` sitting. Each sitting had its own hold of
the bench lock, and every half completed 64 of 64 samples per guest and 8 of 8 pairs. All
eight series are recorded in Vigil as `mmwhole-base-fm-eec8511f8-20261208`,
`mmwhole-head-fm-53bc0029a-20261208`, `mmwhole-base-seq-eec8511f8-20261208` and
`mmwhole-head-seq-53bc0029a-20261208`, each with its `-breenix` and `-linux` series.

| Row | Main paired median [95% CI] | Head paired median [95% CI] | Result |
|---|---:|---:|---|
| `memory.driver-mmap` | 1.584 [1.392, 2.431] | 1.41 [1.225, 1.703] | no change |
| `memory.driver-map-touch` | 0.522 [0.4543, 0.5656] | 0.5327 [0.4892, 0.5773] | no change |
| `memory.driver-touch` | 0.521 [0.4535, 0.5648] | 0.532 [0.4885, 0.5769] | no change |
| `disk.sequential-read` | 1.011 [0.9457, 1.083] | 1.041 [0.9496, 1.114] | no change |

Breenix's own median `map_ns` was 2,167 ns on main and 2,042 ns on the head. That 125 ns
matches the profile's 146 ns, and it is below what the rig resolves on this row. The main
half's interval reaches 2.431 because pairs 2 and 3 ran at 1.92 and 2.43. The head's 8 of 8 pairs ran
between 1.23 and 1.70. The intervals overlap, so the change is reverted (`4106f511d`).

## What would move the row

No single step in profile 2 costs more than 240 ns on average, and the rig separates about
180 ns. A change to this row has to remove several steps at once. The candidates, with
profile 2's means:

- one descriptor lookup instead of three process-manager passes, and no descriptor
  snapshot to release (about 660 ns together);
- the gate removal measured here (about 146 ns);
- a vDSO-style user-space clock. On Linux the clock half-calls cost no kernel entry. On
  Breenix the window holds about 120 ns of clock half-calls, and the bench's
  `Instant::now()` costs one more kernel entry and exit. This would change the measuring
  method, so it is a decision beyond this brief.

## Deviations from the brief

- The whole-call attribution took two profile holds of the lock, not one. The first (profile 1)
  closed the window within 2%. The second split its largest segment. A third hold profiled
  the change.
- The stamped builds (`build-breenix`) ran outside the lock at `nice -n 15`. The profile
  kernel's compile, the profile boots and the rig runs ran inside it.
- The 8-pair comparison ran in two sittings by case, as the noise section describes.

## Checks

- Builds: the profile and production ARM64 kernels and the x86-64 `qemu-uefi` build show no
  new warnings. The one warning is the toolchain's `core` future-incompatibility advisory,
  which main shows too.
- `cargo test --test file_map_binding_gate_structure` at `1cbcf3801`: 3 passed.
- `cargo test --test fs_backend_boundary_structure`: 23 passed, 1 failed. The failure,
  `getdents_collects_a_batch_in_one_backend_traversal`, fails the same way on main
  `00e8d0eaa`, without the change.
- `python3 -m unittest scripts/profile/test_calltrace_report.py scripts/profile/test_bprof_report.py`:
  12 passed.

claim-lint lines:

```
claim-lint: scripts/claim-lint.py                               -> exit 0
claim-lint: scripts/claim-lint.py --commit-msg (2981bef25)      -> exit 0
claim-lint: scripts/claim-lint.py --commit-msg (25bb6133c)      -> exit 0
claim-lint: scripts/claim-lint.py --commit-msg (1cbcf3801)      -> exit 0
claim-lint: scripts/claim-lint.py --commit-msg (4106f511d)      -> exit 0
claim-lint: scripts/claim-lint.py --commit-msg (this document)  -> exit 0
claim-lint: scripts/claim-lint.py --files (PR body)             -> exit 0
```
