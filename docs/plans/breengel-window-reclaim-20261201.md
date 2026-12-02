# breengel windows: buffers freed when the copy ends, churn read after op 6, the console's rows (DEV-141(2)(5), (6), DEV-144(2)(b))

Phase 2's second pass (main cf1496f15, `~/Library/Caches/fastr-rollout/2026-12-01/phase2-report-2.md`)
failed two breengel cases, and #3426's census boots left breengel's 816-byte and 2048-byte slab
growth to this item (DEV-144(2)(b)).

## Failure 5: windows/capture-across-destroy (class R, fixed)

"After 20 windows of 2 MiB were destroyed under captures, 2068 kB fewer are free; the buffers are
freed when the copy ends (docs/gui/breengel.md section 17.3)." #3426's boots read 2072, 1040 and
2128 kB for the same case: the last window's buffers, whole or in part, still held at the case's
reading, and back by the suite's after-reading.

### The cause, from the code

A window buffer is a GPU target (`gpu::window_targets::Target`). Its `Drop` ended the window's hold
on the core resource. With no other hold, `retire_if_unused` queued the device's RESOURCE_UNREF,
whose request keeps the backing frames (`virgl::resource_unref` sets `keep`) until the device answers
and `kgpu` reaps the answer. `Target::drop` discarded the unref's receipt. So DESTROY returned, and a
capture whose pin held the last reference returned, while the frames sat in a queued or unanswered
request. The case reads MemFree right after the last round, a window destroyed before its capture
began.

### The fix

`window_targets::release` lets go of buffer references. `Arc::into_inner` hands the last reference
to exactly one releasing holder, which ends the target (removes the owner's handle and the window's
hold) and waits, killably, for the unref's receipt: the one queued now, or the one reserved at
creation (`console::resource_with`) that the last device hold's end queues. The VirGL reap drops the
request, and with it the backing, under the core lock before `sync_ended` removes the receipt, so the
frames are free when the wait ends. A reference dropped instead of released keeps the old
queue-and-return behavior; that is how a replay's or a composite's transient reference ends.

DESTROY, RESIZE (the replaced buffers) and RELEASE_REMNANT release through it. CAPTURE ends its pin
with `Pin::finish` once the copy ends, successful or not.

Check: `tests/window_target_release_test.py`, red at 45e2444eb (3 of 3 orders returned with 512
frames held; the source check named destroy, capture, resize and release_remnant).

### The review of 450cfad8f: a capture that is not the last holder, signals, a failed reset

Two Majors, both closed check-first (73b1f8b2e red in 4 of 8 cases and both source checks; fixed
in e9fd5e742):

- **A capture ending inside DESTROY's unmapping.** DESTROY takes the window out of the registry,
  then unmaps its buffers holding their references. A capture whose copy ended in that interval
  was not the last holder, so `Arc::into_inner` gave the wait to DESTROY and the capture returned
  with the frames held. Each `Target` now carries a `Retire` record, allocated before its resource,
  that its readers share past their references: a let-go flag, which DESTROY, RESIZE and
  RELEASE_REMNANT set while they hold the registry, and the unref's receipt, which the holder that
  ends the buffer publishes. `Pin::finish` goes through `window_targets::finish_read`: the last
  holder ends the buffer and waits as before; any other reader of a let-go buffer waits on the
  published receipt.
- **The wait.** `wait_freed` no longer ends on a caught signal: the operation has already let go,
  and returning would report it with the frames held. The watchdog bounds it (an unanswered unref
  is marked hung and the device quarantined for reset; a reset that completes ends the requests
  from before it). A kill ends it with EINTR, which no caller sees. A reset that failed keeps the
  receipts (`Core::reset_failed`), since the device may still use the frames, so the wait ends
  there with EIO instead of waiting with no end.

### The review of 9593f4c20: another reader, the sleep, a receipt removed on a wedged device

Three Majors, each closed check-first:

- **A capture waiting for another reader.** A capture that was not the last holder waited for
  whichever holder was last, which could be a second capture whose copy to user memory does not
  end, with no unref queued for the watchdog to bound. `Retire` now also records that the
  operation that let go has released its reference (`window_targets::release` sets it after
  `end` has published any receipt). A capture that is not the last holder waits for that, then
  for a receipt published by then; if no receipt was published, the remaining holder is another reader,
  which as the last holder frees the frames itself. Check `tests/window_target_release_test.py`.
- **The sleep under a caught signal.** `wait_for` with `interruptible` false slept through
  `wait_event`, whose prepared sleep returns at once, before releasing the system call's
  preemption level, while a caught signal is pending; the loop then spun with the level held,
  so on one CPU `kgpu` did not run (the check: 0 runs in 100,000 passes). A non-interruptible `wait_for` now sleeps through
  `wait_event_killable`, which uses the existing `blocking_io::wait_prepared_killable`: it
  releases the level with the signal pending, and only a kill ends it. That also covers the
  other non-interruptible GPU waits (the display's acquire wait, and the wait after an
  interrupted composite). Check `tests/gpu_uninterrupted_wait_test.py`.
- **A receipt removed on a wedged device.** After a failed reset, `Core::queue_retirement`
  could not queue the unref, removed its receipt, and `Core::unsendable` kept the request and its
  backing for DMA safety; the wait then read the missing receipt as freed. While the device is
  wedged, `queue_retirement` now keeps the receipt with the request, so the wait ends with EIO.
  On a device whose reset was confirmed, or that did not wedge, the receipt goes as before.
  Check `tests/window_target_release_test.py`, whose stand-in core now refuses to queue while
  wedged and compiles production's `unsendable`.

The check's new cases: a second thread plays DESTROY and lets go of buffer a only once the
capture has returned or is waiting; a caught signal pending before the device answers; a kill; a
wedged device.

## Failure 6: windows/churn (class T)

"After 100 cycles 36 kB fewer are free; frames gained by allocation site: 4 at memory/anon_map.rs:165,
5 at memory/kmem.rs:164." The baseline b31413d1c read 0 kB; #3426's boots read 16 kB (4 anon pages).

The 9 pages are 5 + 4, and neither group is the window path's:

- **5 slab pages** (`KernelPages::take_page`): the slab layer (c89b1dfee, b75200e4c) keeps freed
  objects' pages in its CPUs' magazines, a cache test control op 6 RELEASE_CACHES gives back (#3421,
  DEV-139).
- **4 anon pages** (a user page's first touch): the case's own report buffer. `vec![0u8; 64 KiB]` is
  a calloc. Since e31394b91 libc's calloc returns a fresh mapping untouched instead of zeroing it with
  memset, so `frames_into(&mut sites[0])` took the buffer's pages between the two MemFree readings.

The three DEV-124(2) items: the commits that changed the observation are c89b1dfee and b75200e4c, and
e31394b91. The new behavior is correct: magazines are a cache their release gives back, and calloc
returns cleared memory (ISO C 7.22.3.2), which a fresh anonymous mapping already is. The old
assertion read MemFree with the magazines' pages counted and the case's own buffer touched inside the
measured span.

The rewrite asks for op 6 before both readings (EAGAIN fails the case), writes the report buffers
through before the baseline, and drops the 16 kB slack, so one retained frame fails.

Check: `tests/breengel_churn_reading_test.py`, red at 480a96d84 (3 of 4: the stand-in kernel read 36
kB with no frame retained, phase 2's figure; one retained frame passed; EAGAIN passed).

### The review of 450cfad8f: a frame offset elsewhere, and the warm-up's release

Two Majors, both closed check-first (79bd8b872 red in 2 of 6 scenarios; fixed in e6c31dc73):

- MemFree is system-wide, and the first acceptance boot's MemFree rose 4 kB across the cycles, so
  one retained 4 KiB frame there would have read as no change and passed. The case now also fails
  when the frames report shows any allocation site gaining frames between the readings. That names
  a retained frame at its site whatever another owner frees (the second acceptance boot's failure
  read "1 at memory/kmem.rs:164" that way).
- The warm-up's op 6 release discarded EAGAIN. It is now held to the readings' rule and fails the
  case.

## The remainder: the 816-byte class is the console's row records

#3426's census attributes the 816-byte growth to `render_thread`: 0 to 41 live blocks of 700 to 816
bytes (census2 boot), 41 to 41 when the console was already drawn at breengel's before-reading
(census boot). `Screen::update` recorded each row it drew as a new `Vec<grid::Cell>` of the grid's
columns (about 200 cells of 4 bytes) and freed the old one. The console's heap so depended on whether
the screen was drawn at a reading, and the redraws spread the class over 21 to 30 slabs for 43 live
objects.

`ShownRows` holds the cells of the screen's rows in one allocation made when the render thread starts, and a
redraw records its row in place. Check: `tests/console_shown_rows_test.py`, red at 9dbc48fda
("redrawing row 1 took 1 heap allocations").

The 2048-byte class: the census chains in that class are steady across breengel (the panic screen's
prepared command buffers, 8 and 3 blocks; the render thread's row table, 1), except one block each in
the GPU core's process table (`create_proc`, item A4's table growth) and the inode cache
(`pin_loaded_inode`). Its slab count rose with 2 more live blocks (20 to 28 slabs for 35 to 37
objects, census2 boot). No render-path owner of live 2048-byte blocks is left in the census for this
item to fix. claim-lint:ok: census_class.py over ~/Library/Caches/fastr-rollout/2026-12-01/heapmem/census-boot and census2-boot, 1025 to 2048 bytes.

## The first acceptance boot, and the tables a peak leaves behind

The first acceptance boot at 788d634cb (breengel alone, ARM64 QEMU, 12:16 to 12:30 PM ET, evidence in
`~/Library/Caches/fastr-rollout/2026-12-01/breengelwin/accept-boot/`) read 401 of 401 cases:
capture-across-destroy -4 kB and churn +4 kB. The 816-byte class ended at 4 slabs and 18 objects. But
memory/reclaimed read 52 pages short against 48: other +46, user_pages +6, page_tables +2, user_stacks -4.

#3426's census2 boot names live heap growth across breengel in the window and GPU path, beside the
console's rows: tables whose capacity grew to the suite's peak and stayed there. They are `insert_res`,
the GPU core's resources (+59392 B against -29696 B, one doubling); `queue_sync`, the core's sync
receipts and answers (+40960/-20480 B and +34816/-8704 B); and the window registry's `create`
(+31232 B). Each is a `gpu::rows::Rows`, a sorted `Vec` that did not shrink.

Tried and reverted (14fa41462, reverted in 14e8e825f): `Rows::release_spare`, which gave that
capacity back once a table's rows filled a quarter of it or less, at the removal sites whose table had
no reservation outstanding. The second acceptance boot at 9c3a11af2 (12:38 to 12:49 PM ET, evidence in
`breengelwin/accept2-boot/`) read memory/reclaimed 53 short with `other` +46 as before, churn failed
by one slab page (memory/kmem.rs:164), and capture-across-destroy read -8 kB. A table past a page lives
in a span arena, and on main freeing it leaves the span's pages mapped, so a shrink returns no frame,
while the shrunk table can take a fresh slab page. The bytes a table gives back inside a span count only
under #3426's slack rule (DEV-144(2)(a)); with that on main the release is worth measuring again.

What is left of breengel's shortfall belongs to other items: the console's suite model in the 32-byte
class and the render thread's copy of it (#3426), the daemons' user pages (blogd, item A4), and the
window and GPU tables' span bytes (#3426's slack rule).

## Open: the GPU process table's 2048-byte block (review of 450cfad8f, Major 5)

The review's census reading stands: `Core::create_proc` grows `procs` (a `gpu::rows::Rows`, a sorted
`Vec` of `(tgid, Proc)` rows) through `Rows::try_insert`, reached from `prepare_window_renderer_for`
when a window's process first uses the GPU, and `Core::reclaim` removes the row but keeps the
table's capacity. So the table holds the capacity of the suite's peak number of GPU processes. This
PR does not close it:

- Giving the capacity back when rows go is the same mechanism as the reverted `Rows::release_spare`,
  which the second acceptance boot measured on main: no frame back, one slab page more, churn red.
- A table that frees its storage as rows go (a node per row, or storage sized once at the bound of
  GPU processes) changes the GPU core's process table, a data structure: under DEV-39(2) that is a
  coordinator ruling, not a builder's detail.
- breengel's memory/reclaimed read 52 pages short against 48 at 788d634cb, across several owners.
  This block is at most one page of that; the rest is named above (#3426's counting, A4's daemon
  pages).

DEV-149(3) ruled this item Minor: the capacity is a high-water mark that `create_proc` reuses,
and giving it back returned no frame. It goes through DEV-139(3)'s owner mechanism only if
breengel still reads over its allowance after #3426 and A4 are on main.

## DEV-153(3): op 6's table copy kept a slab page

Phase 2's third pass at main 65d531d4a (phase2-report-3.md, FAILURES 1) read churn as "after 100
cycles MemFree changed by -4 kB; frames gained by allocation site: 1 at memory/kmem.rs:164", the
figure the reverted 14fa41462 read at 9c3a11af2. #3440's 638c707bb had put the same kind of copy into
test-control op 6: `gpu::release_table_spare()` ran before `kmem::release_slab_caches()`.

The mechanism, from the code. `Rows::release_spare` (kernel/src/gpu/rows.rs) allocates an exact
table and then frees the old one. Below a page the exact table is a slab object, and
`Kmem::alloc` (memory/magazine.rs) pops it from the calling CPU's loaded magazine: the last object
of that class freed on this CPU, wherever its page is. A churn cycle grows the table, which frees
its exact block into the magazine, and its transient objects of the same class can spill into a
fresh slab page and be freed after it. The copy then takes a round in that fresh page. The slab
release would have given the page back. The page the old exact block shared with other live
objects stays held, so the reading holds one page more with the same rows.

Check: `tests/gpu_table_release_slab_page_test.py` compiles slab_cache.rs, magazine.rs and rows.rs
unchanged, routes the test thread's small allocations through that slab layer on one registered
CPU, and replays op 6 in the order test_control.rs gives it. Red at 65d531d4a: 12 of 72 churns held
one page more after the second op 6 than after the first, every one with the transients freed in
allocation order, so the last freed round sat in the fresh page.

Fix: op 6 releases the slab caches, moves the GPU core's tables, then releases the slab caches
again. With the magazines empty the copy comes from `SlabCache::take`, which takes a partial slab
(one already holding live objects) before an empty or new one. The second release returns the
magazine the allocation built and anything the move freed. Either slab release being incomplete is
EAGAIN. tests/gpu_core_table_release_test.py (the 256-row peak given back) still passes.

The check was then widened to the core's own `release_spare` over a stand-in core whose 7 tables
(6 `Rows` and the backlog) copy into one size class, since a magazine refill after one copy can grow
a page the later copies take rounds from. It is red at 65d531d4a's order (10 of 96 churns hold one
or two more pages) and passes at this order: the refill's page holds copies at both readings alike.

### Acceptance boot: churn still fails (not closed)

One ARM64 QEMU boot at 89b20c961 (kernel and userspace as c4ef0a93a), processes, breengel and
gui-apps in the phase 2 order, 5:24 to 5:30 PM ET, evidence in
`~/Library/Caches/fastr-rollout/2026-12-01/churnslab/` (prediction.md written before it). Scored with
`scripts/suite-sequence.py score processes,breengel,gui-apps`: 1 of 3 suites passed.

- processes: 154 of 154, memory/reclaimed PASS (counted 38).
- breengel: 400 of 401, memory/reclaimed PASS (counted 47). windows/churn FAILED with the third
  pass's figure: "after 100 cycles MemFree changed by -4 kB; frames gained by allocation site: 1 at
  memory/kmem.rs:164".
- gui-apps: 74 of 74, memory/reclaimed FAIL, counted 55 against 48 (free_short 50; the third pass
  counted 42). Its owners moved other +43 and user_pages +8 (third pass: +35 and +5).

The prediction failed. The op 6 placement the check reproduces is a real defect, and its fix stays,
but it is not what holds churn's page: the boot reads the same page with it fixed. The case's report
names sites, not slab classes, and the boot's census has no row count for the core's answers table
(`done`), so the page's class and owner are not in the records. What would settle it is a slab-class
diff in the case's failure report (live objects and slabs per class, read beside each frames report),
which is a change to the userspace case. That is outside this kernel lane. One boot cannot say
whether gui-apps' 55 comes from this change: the change moves only where an exact table copy lands
and adds a slab release, and its user_pages growth is not slab memory.

### The review of 800bf3fb6: a retried op 6, churn's page, gui-apps

Three Majors.

- **An incomplete first drain (closed).** Op 6 copied the GPU core's tables even when its first
  slab release had left a magazine with a CPU (`Kmem::drain` misses a busy lock). The copy could
  take a round from that magazine and keep its page; op 6 answered EAGAIN, and the retry, finding
  the tables exact, skipped the copy and reported complete with the page held. The check now runs
  the reading's first op 6 with each class's depot lock held for its first slab release only:
  red at 9d0e7d9e7 (10 of 192 churns, each with that release incomplete). Fix 3e0f205bb: the copy
  runs only after a complete first release (`magazines && release_table_spare()`), so the retry
  drains first and then copies. 192 of 192 pass.
- **windows/churn still fails (open).** Unchanged from the acceptance boot above: the page's
  slab class and owner are not in the records. The 3e0f205bb change does not reach it: an
  incomplete op 6 fails the case with "the kernel's cache release (test control op 6) was not
  complete" (`settled_free_kb`), not with the -4 kB figure.
- **gui-apps memory/reclaimed, 55 against 48 (open).** The capture does not attribute it.
  Its user_pages +8 is not slab memory, so op 6 cannot move it. gui-apps' readings at nearby
  heads span 42 to 93 counted (ledger lines 548, 556, 579 and 582). DEV-152(2) already sends a
  gui-apps failure in the phase 2 order to a census boot whose owner fix is its own item.

### DEV-156: churn's slab-class report and the diagnostic boot

The churn case's failure report now names slab classes (check 22134c71d, red on the old case: 6
of 7 scenarios pass, the new one's message carries the site only; case 67b74ee80). Beside each
frames report the case reads `/proc/breenix/kmem`, the source the suite memory record reads, into a
buffer written before the baseline. On a failure the message adds each size class (and the
descriptor and magazine overhead pages) whose slabs, live objects (objects less magazine rounds)
or empty slabs moved across the 100 cycles. The pass condition and the per-site check are
unchanged.

One ARM64 QEMU boot at 67b74ee80, processes, breengel and gui-apps in the phase 2 order, 5:57 to
6:03 PM ET, evidence in `~/Library/Caches/fastr-rollout/2026-12-01/churnslab/r2/` (prediction.md
written before it). Scored with `scripts/suite-sequence.py score processes,breengel,gui-apps`:
2 of 3 suites passed.

- processes: 154 of 154, memory/reclaimed PASS (counted 27).
- breengel: 401 of 401. windows/churn PASSED (MemFree change 0 kB, no site gained a frame), so
  the boot did not name a class. memory/reclaimed FAILED, counted 63 against 48 (boot1 47).
- gui-apps: 74 of 74, memory/reclaimed PASS (counted 39).

The prediction failed on churn: the page held in the third pass and at 89b20c961 was not held here,
with no fix for it in between (3e0f205bb changes op 6 only when its first slab release is
incomplete, and an incomplete op 6 fails churn with its own message). Churn held the page in 2 of
the 3 boots with this tree's op 6 or the one before it (the third pass and boot1 held it; r2 did
not). The next failing run names its class.

The readings, component by component (`r2/compare.py` over the third pass, boot1 and this boot):

| suite | boot | counted | span live bytes | non-span heap frames | user_pages |
|---|---|---|---|---|---|
| breengel | third pass (65d531d4a) | 44 | +61,688 | +19 | +8 |
| breengel | boot1 (89b20c961) | 47 | +61,680 | +30 | +7 |
| breengel | r2 (67b74ee80) | 63 | +61,688 | +40 | +6 |
| gui-apps | third pass | 42 | +784 | +35 | +5 |
| gui-apps | boot1 | 55 | +12,952 | +43 | +8 |
| gui-apps | r2 | 39 | +12,952 | +30 | +5 |

(Non-span heap frames: heap_frames' change plus 512 per span net unmapped.) gui-apps' code is
the same in boot1 and r2, and so is the kernel except op 6's incomplete-release branch (3e0f205bb): the span arenas'
live bytes and slack moved identically, and the reading still differs by 16 counted pages, 13 of
them heap frames outside the spans (slab pages) and 3 user pages. That is within the allowance
(48), but it means one reading cannot attribute a change of that size to a commit: boot1's 55
was not the reorder's growth, since this boot has the reorder and reads 39, under the third
pass's 42. breengel's span live bytes are identical in 3 of 3 boots; its readings differ in
slab pages (+19, +30, +40) and in slack that grew inside spans that stayed mapped (uncredited:
5, 0, 6 pages). The records hold no per-class slab count at either reading, so which classes
hold breengel's extra pages is not in them.

### The review of 291c8bdff: both Majors stay open, for a coordinator call

No code changed this round, and no boot ran. Both Majors come down to how the slab layer places
retained objects, which is the E1 allocator's design or the reading's unit. Neither is a detail
this branch can settle under DEV-39(2).

The records do carry the slab layer's live bytes. `heap_live_bytes` is slab objects handed out
and not in a magazine, plus span blocks, vmap blocks and the reserve (`kmem::heap_stats`). So
slab live bytes are `heap_live_bytes` less the span arenas' `used_bytes` less `vmap_bytes`.
Slab pages are `heap_frames` less 512 per live span (`span_spans_mapped` less
`span_spans_unmapped`). `vmap_bytes` was 20,744,896 at 12 of the 12 readings below (before and after, 2 suites, 3 boots). The figures come
from each suite's first before and after record (`churnslab/r3/slablive.py`):

| suite | boot | slab live bytes, change | slab pages, change | counted |
|---|---|---|---|---|
| breengel | third pass (65d531d4a) | +13,696 | +19 | 44 |
| breengel | boot1 (89b20c961) | +21,344 | +30 | 47 |
| breengel | r2 (67b74ee80) | +21,344 | +40 | 63 |
| gui-apps | third pass | +22,512 | +35 | 42 |
| gui-apps | boot1 | +23,120 | +43 | 55 |
| gui-apps | r2 | +20,256 | +30 | 39 |

- **breengel memory/reclaimed, 63 against 48 (open).** boot1 and r2 retained the same slab
  bytes across breengel, +21,344, about 5 pages' worth. Those bytes held 30 pages in one boot
  and 40 in the other. The 16 counted pages between 47 and 63 are where the same retained
  objects landed, not more retention. After a complete op 6 the slab layer holds exactly the
  pages with a live object in them. A CPU's magazine hands out rounds in free order, whatever
  their page, so an object kept past the suite stays on a page its transient neighbours have
  left. The second slab release cannot give that page back. Bringing this reading under 48 needs
  one of two things. Either the slab layer places long-lived objects differently, which is the
  E1 magazine and partial-slab design. Or the reading counts slab memory in live bytes rather
  than pages, which is the unit of the shared reading in `libs/libbreenix/src/suite_memory.rs`. Both are coordinator calls.
- **windows/churn's page (open).** Churn's one diagnostic boot passed, so no class was named.
  DEV-156(3) allows no further boot without a fix in hand. Churn's check is system-wide:
  MemFree and the frames-by-site report are counts for the whole system, not for one process. So the held page can
  come from churn's own cycles, or from a long-lived object another process places on a new page
  during them. These are the same placement effect, one page in size. The code alone cannot
  tell them apart, and a fix chosen without the class would be a guess. The class report from
  67b74ee80 names the class the next time a run holds the page.

## DEV-158(2): slab objects count by live bytes (class T)

The coordinator's call on both Majors above: the reading's unit changes, not the allocator.
Checks first (5b2d7ea7f, red at 15a715ef8), then the kernel stamp (2509e8c33), the reading
and scorers (53d4b6294) and the churn case (ae1f30a82).

### Why whole slab pages no longer measure leaks (DEV-124(2))

- **What changed the observation.** The E1 slab layer keeps objects up to a page in
  one-page slabs, one size class per slab, and per-CPU magazines and depots hand objects out and
  take them back in free order, whatever their page (c89b1dfee, b75200e4c). A retained
  object therefore stays on whichever page its transient neighbours left, and op 6's second
  slab release cannot give that page back. #3440's table release (op 6's GPU table copy)
  removed the one retained table that had a fixed home, which left only that placement
  effect in the breengel readings.
- **Why the old count measures placement.** breengel retained +21,344 slab live bytes in
  boot1 and in r2, and the same bytes held 30 slab pages in one boot and 40 in the other
  (table above). A count by whole slab pages moves with the free order, not with the bytes
  retained.
- **Why the new count is exact for live objects.** A class's live objects are the objects its
  slabs have handed out less the rounds in each CPU's loaded and previous magazines and in
  its depot (`Kmem::class_live`). It reads them with the depot lock, the class's list
  lock and each CPU's magazine lock held, the CPUs' locks kept until the last CPU is read
  (each by `try_lock`; a busy one leaves the release incomplete), so no round moves between
  the counts. `retire()` moves detached magazines'
  rounds back into the slabs after they leave the depot's count and outside the depot
  lock; it counts itself in `Depot::retiring` meanwhile, and a stamp taken while it runs is
  refused. The stamp is taken inside
  `release_kept_spans`, just before the free count, and a slab page taken or given back
  between them (`SLAB_PAGE_OPS`, counted before the frame moves) leaves the release
  incomplete, so the stamp and the free count describe one state. The host check `a_reading_stamp_counts_a_class_by_its_live_objects`
  (tools/kmem-host-tests/tests/slab_magazine.rs) holds the count against rounds left in two
  magazines and the depot.

### Decisions

- **The reading (DEV-158(2)(a), (b)).** A class's slack is its slabs less
  `ceil(live / (4096 / size))`, each object taking its share of a slab (review of
  e0ba6976a, below). Its credit is `min(slack growth, max(0, slab growth))`, exact per
  class and rounded down only in the sum: a
  fragmented class's extra pages come off, live objects that fill slabs already held lower
  the slack and so count page for page, and objects freed inside slabs that stay earn
  no credit. Both records print a row per class, and the scorer recomputes rows, totals,
  class set, credit and bound.
- **The before floor.** The before side takes the closing release's slabs and the fewest
  live objects any held release stamped. Both choices are as strict as either stamp alone or
  stricter: a live allocator's objects at one release offset no leak (fixture scenario
  `toggle`).
- **Churn (DEV-158(2)(c)).** The class check applies to the 25 size classes (`CLASSES` in
  kernel/src/memory/slab_cache.rs), a superset of the window path's classes. The slab page
  source's frames may grow only by the size classes' new slabs, so a page from a named cache, a slab descriptor or a magazine (no class
  row) still fails. The anonymous, span and page-table sites stay exact. As revised by the
  review of e0ba6976a (below): the live bound applies to the classes together, the slab page
  source is compared with the classes' net slab change, MemFree may fall by no more than
  the reports' net frames, and the baseline reports are read after `free_before`'s last
  release and before its last MemFree sample, still outside the measured interval (the
  Minor from the review of 291c8bdff).

### The third pass under the new count (DEV-158(2)(f))

The new scorer reads the third pass's serial (`phase2c/boot1/serial.txt`, kernel 65d531d4a)
the same as the old: 18 of 19 suites, with 19 of 19 memory readings PASS and breengel failing
on churn only (`churnslab/r4/third-pass-newscorer.txt`, identical to `phase2c/score.txt`).
None of the 19 suites has per-class rows, since that kernel stamps no class, so the scorer
credits them nothing and the per-class count cannot be recomputed for any of them. The
records' aggregate slab live bytes give a lower bound on the new count (`r4/aggregate-estimate.py`:
one aggregate class's credit is at least the sum of per-class credits). The lower bounds are
console 13, directories 9, processes 29, signals 7, time 8, memory 10, threads 12, ipc 10,
terminals 8, networking 21, libc 13, rust-std 8, utilities 10, sdk 11, gpu 14, breengel 28,
ui-testing 12, gui-apps 13, files-io 8. None reaches 48, but a lower bound cannot show
that a suite passes.

### Acceptance boot 1 at 38f83bb17: two suites' readings did not settle

One ARM64 QEMU boot, processes, breengel and gui-apps in the phase 2 order, 6:52 to 7:05 PM
ET, evidence in `churnslab/r4/` (prediction.md written before it). Scored: 1 of 3 suites
passed. Every case passed (processes 154 of 154, breengel 401 of 401 with windows/churn
PASS, gui-apps 74 of 74), and gui-apps' reading passed with its class rows (counted 28,
slab credit 24, settled in 205 and 507 ms). processes' and breengel's four readings
(before and after each) each ended after 5 seconds with "the free count moved" by one
page between the last two complete releases (92537 to 92538, 92002 to 92003, 90749 to
90750, 90711 to 90712).

The cause, from the code: the free count a release records includes the runner's own
resident pages, and before each release the runner's allocator discards the pages around
its live slots (`alloc_cache::drain`, `discard_unused_pages` in libs/libbreenix-libc).
`settled` built each round's sample while the last was still alive, so the samples it
carried across a release sat in other slots at consecutive releases. This branch added a
per-class Vec to the sample (25 rows, a 2048-byte-class block). Where its two slots sit
on pages differently, the runner keeps one more page resident at alternate releases,
which depends on the runner's heap and fits two of three runners failing.

The fix (check f5450473a, red at 38f83bb17: the blocks held at release 3 differ from
release 2; fix eb809f446): `settled` carries `last` and `previous` and refreshes them in
place (`Sample::refresh`), so the round's new sample and `hold`'s copies live only
between releases; the timeout path takes its closing release before it copies the
stamps. The second boot tests this reading of the code.

### Acceptance boot 2 at e296a0d74: 3 of 3 suites pass

One ARM64 QEMU boot, the same three suites and launch, 7:22 to 7:28 PM ET, evidence in
`churnslab/r4/boot2/` (`r4/prediction2.md` written before it). Scored with
`scripts/suite-sequence.py score processes,breengel,gui-apps <serial> --arch aarch64`:
PASS, 3 of 3 suites.

- processes 154 of 154; breengel 401 of 401 with windows/churn PASS (MemFree change 0 kB);
  gui-apps 74 of 74.
- The six readings settled in 103 to 404 ms; 0 of 6 ended with the free count moving.
- Memory readings, each with 25 class rows per side (`r4/boot2-classrows.txt`):

| suite | free short | slab credit | counted | largest class slack growth |
|---|---|---|---|---|
| processes | 18 | 3 | 24 | +1 |
| breengel | 43 | 29 | 41 | +6 (2048-byte class) |
| gui-apps | 50 | 28 | 27 | +17 (64-byte class) |

breengel's 41 is over the predicted 20 to 40: its span slack fell by 15 pages, so live span
bytes count page for page (span credit -27, #3426's rule), beside a slab credit of 29 spread
over 11 classes. Its classes' slabs moved +33 and their slack +29; the largest live rise
is the 32-byte class's 70 objects (2,240 bytes).

### The review of e0ba6976a: 8 Majors, 7 fixed check-first, 1 rebutted

gpt-6.2-sol reviewed the T call as its adversary (DEV-158(3)). Each fix has its check in the
commit before it, red at e0ba6976a.

| # | Finding | Answer |
|---|---|---|
| 1 | 490 live 400-byte objects in 49 new slabs read 48: the tails were credited as slack | Fixed: a class's slack is its slabs less `ceil(live / (4096 / size))` in the kernel row, the runner and the scorer, so each object takes its share of a slab (check 9e2c4a8c3, fix 8bc8eab06) |
| 2 | 49 live pages across the 1024- and 2048-byte classes read 48: each class rounded its ends | Fixed: each class's credit is exact, in objects' room, and only the sum is rounded, down (same commits) |
| 3 | A 49-page leak in one class passes at 48 when another class returns a full slab | Rebutted: the returned slab earns no credit (`min(0, max(-1, 0))`), so the 48 is the free count's net fall, which main's verdict (`counted_shortfall` at 968850bea, `before.free - after.free - span_credit`) reads as 48 too; the reading measures the suite's net memory by design, and live slab objects still count page for page |
| 4 | Churn passes one leaked object that forces a slab, and one object per cycle split 34/33/33 | Fixed for the split: the live bound applies to the classes together (check 732a055de, fix d12e6ad8f). Rebutted for the single object: DEV-158(2)(c) sets "a bound that a per-cycle leak cannot meet", not 0, and (e) passes a single page fragment; one object once is under that bound by the ruling's design |
| 5 | Churn misses a named cache's page when one class gains two slabs and another returns one | Fixed: the slab page source's net change may not exceed the classes' net slab change (same commits) |
| 6 | Churn's baseline frames report, read before the final baseline releases, can hide a leak | Fixed: the baseline reports are read after `free_before`'s last op 6 and before its last MemFree sample, and MemFree may fall by no more than the reports' net frames, so a frame a report counted but no sample saw cannot offset a kept frame (same commits) |
| 7 | The stamp let each CPU's lock go before reading the next: one live object short | Fixed: `Kmem::class_live` keeps each CPU's lock it took until the last CPU is read (check 39b52521b, fix 7e0161cdc) |
| 8 | `give_page` freed the frame before counting it in `SLAB_PAGE_OPS` | Fixed: `KernelPages` counts the page, then fences, before the frame moves (same commits) |

## DEV-162(3): one aggregate slab credit, churn judged on its second half (class T)

gpt-6.2-sol's round 2 review of #3443 (at ea9c328fd) found counterexamples to both
DEV-160(2) rebuttals, a leak-free failure in the per-class bound, a sampling order that can
pass a leak or fail a clean run, a slot limit that refuses each stamp on a 257-entry table,
and a page-op counter that misses an operation in flight. DEV-162 answers each. Checks first,
each red at ea9c328fd: cbcdda147 (the reading), 5d4027483 (churn), 9e55266b5 (the stamp's
slots), 73caf888b (page operations in flight). Fixes: 7c49c055e (slots), 4bb5062f1 (page
operations), 90548d1db (the reading), 321f475d7 (churn) and 65aa0fef4 (the kmem kind rows
churn reads).

### DEV-124(2), as this round leaves it

- **What changed the observation.** Unchanged: the E1 slab layer's magazines hand objects
  out in free order, so a retained object's page follows its transient neighbours, and op 6
  cannot give that page back. A count by whole slab pages measures placement.
- **Why the old count measures placement, and why per-class credit did not fix it.** The
  per-class credit (DEV-158) summed each class's positive slack growth, so a fragment in one
  class offset a slab another class gave back and hid frames kept outside the slab layer
  (Major 3), and its per-class bound failed a leak-free redistribution (Major 2). The reading
  now credits the slab layer once, as a whole.
- **Why the new count is exact for live objects.** The stamp still reads each class's live
  objects with the depot, list and CPUs' magazine locks held. It now holds a guard for each
  registered CPU, at most 256, not each slot of the table (Major 7). A slab page operation is
  counted in flight from before its frame can move until it returns, and counted as moved
  only when a frame moved; the release reads the in-flight count first and the moved count
  second, before its stamp and after its free count, and retries up to
  `SLAB_STAMP_TRIES` (4) times before it reports itself incomplete (Major 8). A take that
  finds no frame does not count as moved and leaves the release complete.

### The reading: one credit, and its invariant

Let S be the size classes' net change in slabs, in pages, and L their net change in live
objects, as pages: an object gained counts `1 / (4096 / size)` of a slab (its share,
the slab's tail included), an object freed counts `size / 4096`. Each choice makes L as large
as the objects allow, so it rounds against the credit. The credit is

    slab_credit = floor(min(S - max(L, 0), cap)),  cap = classes x SLAB_SLACK_GROWTH_LIMIT_PAGES

and `counted = free_short - span_credit - slab_credit`, as before.

**Invariant.** Write `free_short = N + S`, N being the frames the suite kept outside the size
classes' slabs (named caches, descriptors, magazines and other sites count there, page for
page). Since `floor(x) <= x` and `min(a, b) <= a`, `slab_credit <= S - max(L, 0)`, so

    counted >= N + max(L, 0) - span_credit.

So a frame kept outside the slab layer counts in full whatever the slab layer did (in
particular whenever its net pages do not grow), live slab growth counts page for page, and
no more than `cap` pages of slack growth earn credit; slack beyond that counts as pages. A
leak-free run (N = 0, L <= 0) with slack growth under the cap reads `S - floor(S) = 0`. The
host check `suite_memory_slab_live_test.py` holds the bound over a grid of S, L and N.

### Churn: two halves, four points sampled one way

windows/churn keeps 10 warm-up and 100 measured cycles, run as two halves of 50, and samples
four points (warm-up, baseline, midpoint, end) by one function, `sample_point`: three
complete op 6 releases, then MemFree, the frames report, `/proc/breenix/kmem`, MemFree, both
reports again and MemFree, taken only when the three MemFree samples are equal and each
second report agrees with the first (the frames report in each site's frames, kmem in each
slab class's and kind's pages), up to 16 tries (the review of f6fb77e57, Major 6; the review
of e4a8b6b46, Major 2). Then one more complete op 6 and a kmem read, whose stamp the classes
are judged by (the review of e4a8b6b46, Major 1). The verdict:

- Each exact site (each site but the slab page source) ends with no more frames than the
  fewest it held at the warm-up, baseline or midpoint (Major 6's leak).
- MemFree falls by no more than the frames the reports gained net, the baseline's and the
  end's each against the MemFree read at its own point (Major 6's clean run).
- Against the baseline, no slab page kind (each named cache, the descriptors, the magazines,
  and the rest of the slab page source) gains a page (Major 5), and the classes together gain
  fewer than 50 live objects.
- In each half, from the baseline to the midpoint and from the midpoint to the end, no class
  and not the classes' gains summed gain more than 24 live objects, and no kind gains more
  than 24 pages, so one leaked object per cycle (50 in a half) fails unless one-time frees in
  both halves absorb it (Major 4's second witness; the review of f6fb77e57, Major 4). A
  class's first-half gain counts no more than the live objects it holds at the end (the
  review of e4a8b6b46, Major 3).
- The slab page source's rest is its frames less the classes' slabs and the kinds' pages
  from the kmem report read in the same point's bracket, not from op 6's stamp.

### The review's witnesses

Old is main's verdict at 968850bea; #3443 is ea9c328fd; new is this branch. Each "new"
answer is a host check that runs the production verdict; each check whose answer differs at
ea9c328fd is red there.

| Witness | Old | #3443 | New | Check |
|---|---|---|---|---|
| M1: 490 live 400-byte objects in 49 new slabs | FAIL 49 | FAIL 49 | FAIL 49 | suite_memory_slab_live_test |
| M2: leak-free 1024-byte redistribution, (16, 62) to (46, 61) | PASS | FAIL (class bound) | PASS, 0 counted | suite_memory_slab_live_test |
| M3 first: 196 objects in 50 new 1024-byte slabs, a full 2048-byte slab returned | FAIL 49 | PASS 48 | PASS 48 (by design: the suite's net memory is 48 pages) | suite_memory_slab_live_test |
| M3 second: 49 frames outside the slab layer, a fragment offsetting a returned slab | FAIL 49 | PASS 48 | FAIL 49 | suite_memory_slab_live_test |
| Slack 48 or 49 pages past the cap, no live growth | FAIL, FAIL (slab pages counted whole) | FAIL, FAIL (class bound) | PASS 48, FAIL 49 | suite_memory_slab_live_test |
| 49 frames outside the slab layer beside two slabs given back | PASS 47 | PASS 47 | FAIL 49 | suite_memory_slab_live_test |
| M4 first: one 192-byte object kept once | FAIL | PASS | PASS (by design: under DEV-158(2)(c)'s per-cycle bound) | breengel_churn_reading_test |
| M4 second: one object per cycle beside 63 baseline objects freed | FAIL | PASS | FAIL (second half +50) | breengel_churn_reading_test |
| M5: a named cache's page offset by another's and a class fragment | FAIL | PASS | FAIL (named cache +1) | breengel_churn_reading_test |
| M5, objects: a named cache's per-cycle leak offset by another's | FAIL | PASS | FAIL (named cache +100) | breengel_churn_reading_test |
| M6 leak: another owner's frame taken after the warm-up's report, given back, the leak in its place | PASS (its report follows its 3 baseline samples) | PASS | FAIL (the site above its fewest earlier) | breengel_churn_reading_test |
| M6 clean: a frame given back between a report and its MemFree sample | PASS | FAIL (0 <= -4) | PASS | breengel_churn_reading_test |
| M7: a 257-entry slot table with two registered CPUs | n/a (no stamp) | stamp refused | stamped, live 2 | slab_magazine.rs |
| M8: a page operation in flight at the release's start, given back or taken | n/a (no stamp) | release complete on a moved frame | the frame seen, release retried | slab_page_ops_order_test |
| M8: a take that finds no frame (busy or exhausted) | n/a (no stamp) | release incomplete (EAGAIN) | release complete | slab_page_ops_order_test |

The old column's M6 answers are from reading 968850bea's churn (each site exact, the
report read after all three baseline samples); the review gave its leak against e0ba6976a.

### Limits left

- A frame another owner held at the warm-up, baseline and midpoint and gave back in the same
  half that the cycles kept one at its site reads the same at each point; snapshots cannot
  tell the two frames apart.
- One-time frees of 26 or more baseline objects of one class in each half can absorb a
  per-cycle leak in that class below the slope bound, since the classes count net live
  objects.
- The frames census is not atomic against concurrent allocation (`frame_census`). A point
  is taken when two consecutive reads of both reports agree with MemFree equal at three
  samples; frame operations that leave both censuses wrong in the same way pass a point.
- The release waits for slab page operations in flight up to 65,536 spins across its tries;
  past that it is incomplete, and churn waits it out as before.
- A leak whose objects each pin a fresh slab counts by its live bytes, not by the pages it
  pins, until its slack passes the 750-page cap: 49 objects each alone on a new 1024-byte
  slab count 13 (the review of f6fb77e57's Major 1, a stated limit under DEV-166(2)).
- A clean run whose snapshots equal a leak's fails (DEV-166(3)'s tie rule): another owner
  filling free slots in held slabs, a redistribution past the cap, and another owner's frame
  taken after the warm-up's report each fail the reading or churn.

### Decisions and deviations (DEV-39(2))

- The credit drops DEV-162's outer `max(0, ...)`: with it, live objects filling slabs already
  held (L > S) or a frame kept outside the slab layer beside slabs given back (S < 0) earned a
  credit of 0 where the invariant needs a negative one. By that arithmetic, 49 live pages in
  slabs already held read 0 counted and a 49-page leak beside two slabs given back read 47;
  this credit reads 49 for both (claim-lint:ok: arithmetic; tests/suite_memory_slab_live_test.py
  scenarios "49 live pages in slabs already held" and "a non-slab leak beside slabs given back").
- L counts an object gained at `1 / (4096 / size)` of a slab and one freed at `size / 4096`,
  so each object is rounded against the credit.
- Churn holds each slab page kind to its baseline (no page gained), stricter than DEV-162's
  second-half slope for kinds, because a named cache's single page offset by another's is one
  page and a slope bound of 24 does not see it (Major 5). A legitimate one-time named-cache
  page during the cycles would fail the case; the acceptance boot below reads the kinds.
- Churn compares each exact site with the fewest frames it held at three earlier points, not
  with the baseline alone, so an owner's frame taken after the warm-up or given back before
  the midpoint cannot cover a kept frame (Major 6).
- A point reads MemFree, frames, kmem, MemFree, frames, kmem and MemFree, and is taken only
  when the MemFree samples are equal and the second reads agree with the first (up to 16
  tries), so the reports and MemFree describe one state (Major 6's clean run; the review of
  f6fb77e57, Major 6: a census counting one of a cancelling free and take, and a slab given
  back between the kmem and frames reads). DEV-162(3)(c) asks for one fixed order; this
  reads both reports twice in it, because one read of a census that is not atomic cannot
  show that it missed a frame operation.
- The slope bound applies to each half, not only the second as DEV-162(3)(b) has it, because
  63 one-time frees inside the second half netted a one-object-per-cycle leak to -13 there
  (the review of f6fb77e57, Major 4); the first half then shows it whole. Each half's bound
  is 24 objects or pages, under one per two cycles of the half.
- The rest of the slab page source subtracts the classes' slabs from the `slab_<size>
  slabs=` rows of the kmem report read in the point's bracket, not from op 6's stamp, which
  a slab given back after op 6 leaves a page apart from the frames report.
- Churn's kmem buffers are twice the report's bytes as read before the first point, at least
  16 KiB, because x86 sizes the span arena table from the raw MADT count and 257 arenas'
  rows alone pass 16 KiB (the review of f6fb77e57, Major 7).
- The release retries its stamp and free count up to 4 times when a slab page moved, then
  reports itself incomplete. An operation in flight at the check that has moved no page is
  waited out first, up to 65,536 spins across the tries (`SLAB_SETTLE_SPINS`), because a
  take in flight may yet find no frame (the review of f6fb77e57, Major 8).
- `/proc/breenix/kmem` gains a page row per slab page kind outside the classes
  (`slab_pages_descriptors`, `slab_pages_magazines`, `slab_pages_named_<name>`), which churn
  needs to hold each kind separately.
- A churn point waits out an incomplete op 6 release: it samples only after three complete
  releases in a row, up to 200 calls 5 ms apart, rather than failing on the first EAGAIN.
  Op 6 answers EAGAIN for states a later release clears, as the suite readings already
  allow, and each sample still follows complete releases (acceptance boot 1, below).

### Acceptance boot 1 at 7279987c2: churn failed on one incomplete release

One ARM64 QEMU boot of processes, breengel and gui-apps in one sequence, 10:26 to 10:32 PM ET,
built and launched by copies of churnslab/r4's `build.sh` and `run.sh`, evidence in
`slabslope/boot1/` (`slabslope/prediction.md` written before it). Scored with
`scripts/suite-sequence.py score processes,breengel,gui-apps <serial> --arch aarch64`: 2 of 3.
processes 154 of 154 and gui-apps 74 of 74 passed; breengel passed 400 of 401, failing
windows/churn after 128 ms: "the kernel's cache release (test control op 6) was not complete:
EAGAIN". The three memory readings passed with 25 class rows a side (counted 23, 44 and 27).

The cause, from the code: churn's `sample_point` failed on the first incomplete op 6, where
op 6 answers EAGAIN for any of five states a later release can clear (block cache, the
magazines, the GPU table copy, the slab release, the span release and its slab stamp), and
the suite readings retry it (breengel's after reading settled in 206 ms in that boot). The
code cannot say which state answered; the slab stamp's retry loop (4bb5062f1) is one. The
check 1f903d9df (red at 7279987c2: a clean run with one incomplete release fails) and the
fix e1e2ba1e3 make each point wait for three complete releases in a row, and add the kernel
counters `slab_stamp_retries=` and `slab_stamp_failed=` to the `span_release` row, which
churn reports, so the next boot says whether the stamp loop made a release incomplete.

### Acceptance boot 2 at e1e2ba1e3: 3 of 3 suites pass

The same three suites and launch, 10:42 to 10:47 PM ET, evidence in `slabslope/boot2/`
(`slabslope/prediction2.md` written before it). Scored the same way: PASS, 3 of 3 suites.

- processes 154 of 154; breengel 401 of 401 with windows/churn PASS (196 ms, MemFree change
  0 kB, `incomplete-releases=0`, `second-half-live-objects=1`); gui-apps 74 of 74.
- `slab-stamp-retries=0` and `slab-stamp-failed=0` up to churn's end: in this boot the stamp
  loop took no stamp again and made no release incomplete. With 0 incomplete releases at
  churn's points, this boot did not exercise the wait; the host check does.
- The six readings settled in 101 to 406 ms. Memory readings, each with 25 class rows a side:

| suite | free short | span credit | slab credit | counted | slab_pages_net | slab_live_pages_net |
|---|---|---|---|---|---|---|
| processes | 17 | -10 | 7 | 20 | 11 | 3.56 |
| breengel | 41 | -21 | 24 | 38 | 30 | 5.21 |
| gui-apps | 48 | -6 | 29 | 25 | 35 | 5.37 |

### The review of f6fb77e57 (#3454): 4 Majors fixed, 2 answered, 3 for a coordinator ruling

gpt-6.2-sol's review (https://github.com/ryanbreen/breenix/pull/3454#issuecomment-7334427059)
raised 8 Majors. Four are fixed, each check red at the head before its fix:

| Major | Check, red at | Fix |
|---|---|---|
| 4, first witness: the 63 baseline frees at cycle 75, in the second half, beside one object kept per cycle | 5a9618f4d, at f6fb77e57 (22 of 23) | 27b5fb0b7, each half bounded |
| 6: a slab given back between a point's kmem and frames reads (`rest +1`); a census counting one of a cancelling free and take | 96d008a9c, at 27b5fb0b7 (23 of 25) | fc4b0b99d, both reports read twice in one MemFree bracket |
| 7: 257 span arenas' kmem rows past churn's 16 KiB buffer | d8203a45c, at fc4b0b99d (25 of 26) | a0dbce5f1, buffers twice the report |
| 8: a take in flight at the release's check that finds no frame | 5e713aa5e, at a0dbce5f1 (6 of 7) | 12cee6a4a, the check waits it out |

Two are answered without a code change:

- **Major 1** (49 objects, each alone on a new 1024-byte slab, counted 13). The only
  snapshot measure that fails it charges each gained object a whole slab, up to its class's
  new slabs. Recomputed from the per-class rows of the two acceptance boots above
  (`slabslope-r2/recredit.py`), that charge fails both: boot 2 reads breengel 38 to 53 and
  gui-apps 25 to 54, boot 1 breengel 44 to 60 and gui-apps 27 to 55, against 48. Leak-free
  runs gain live objects across 21 to 38 newly held slabs. That is the placement DEV-158(1)
  ruled is not a leak, and DEV-162(3)(a) counts live slab growth by its bytes.
- **Major 4, second witness** (two objects kept on consecutive cycles, pinning one new
  128-byte slab). Two objects in total are inside DEV-158(2)(c)'s bound, as DEV-160(2)
  accepted for one, and the page they pin is the placement DEV-158(2)(c) stopped checking
  frame for frame.

Three conflict with another requirement of DEV-158 or DEV-162 on identical snapshots, so
closing any of them takes a coordinator ruling. The PR is a draft until one is made:

- **Major 2** (another owner fills 49 pages of free slots in slabs already held; counted
  49). S = 0 and L = +49 pages is the state of `a_live_leak_in_partly_filled_slabs_fails`,
  the DEV-158(2)(a) witness that a live leak in held slabs counts page for page. The signed
  credit fails both at 49. DEV-162(3)(a)'s outer `max(0, ...)` passes both at 0, as main's
  verdict at 968850bea does. The ruling must choose which one the reading passes.
- **Major 3** (799 slabs of leak-free fragmentation, 49 counted past the 750-page cap).
  The same class rows arise when 799 objects leak, each onto a new slab, while 799 baseline
  objects are freed inside full slabs. A credit with no cap hides that leak without bound,
  and 968850bea fails the clean case at 799. The cap is DEV-162(3)(a)'s.
- **Major 5** (another owner's page-table frame taken after the warm-up's frames report
  and held to the end). Its four snapshots equal those of the round 2 Major 6 leak in
  `a_leak_replacing_another_owners_frame_fails`, schedules (40, 40) and (80, 80), which
  DEV-162(3)(c) requires to fail. No cycle runs between the warm-up and the baseline, so
  the frame must arrive inside one `sample_point`. Passing it reopens that leak.

### DEV-166: the tie rule for Majors 2, 3 and 5, and the Minors

DEV-166(3) rules that when a leak and a clean run give identical snapshots, the verdict
fails: a false failure shows on a boot and is diagnosed from the code, and a passed leak is
silent. The signed credit, the 750-page cap and churn's warm-up minimum stay; DEV-162(3)(a)'s
outer `max(0, ...)` is withdrawn. One host test per Major builds the review's clean run and
its leak twin through the production verdicts, asserts the two are identical and asserts
both fail. In each of the 3 pairs the records are identical, so the tie rule applies to each
and no verdict changed:

| Major | Clean run | Leak twin | Test | Answer |
|---|---|---|---|---|
| 2 | another owner takes 196 free slots in 66 held 1024-byte slabs while the suite frees its 100 | the suite keeps those 196 | `held_slab_growth_ties_a_leak_and_fails`, runner and scorer (f18e6cfd8) | both FAIL at 49 |
| 3 | 1,200 objects go from 300 full 1024-byte slabs to 1,099 nonempty ones | 799 frees in full slabs beside 799 leaked objects, each alone on a new slab | `a_redistribution_past_the_cap_ties_a_leak_and_fails`, runner and scorer (f18e6cfd8) | both FAIL at 49 |
| 5 | another owner takes a page-table frame after the warm-up's report and holds it to the end | round 2's Major 6 schedules (40, 40) and (80, 80) | `another_owners_frame_held_from_the_warm_up_ties_a_leak_and_fails` (cd58604f9) | 3 of 3 FAIL at the page-table site |

The runner and scorer fixtures model each class as slabs of objects with owners
(`Occupancy`), and the reading sees only slabs and live objects. The churn stand-in records
each op 6 answer, MemFree sample and report the production case reads, and the clean run's
record equals each twin's. The slab fixtures now hold the kernel's 25 size classes, so the
cap they reach is the kernel's 750 (DEV-39(2): the fixture had 6 classes and a cap of 180,
which could not build the review's Major 3 record).

The Minors (DEV-166(4)):

- `give_page` counts its frame as moved only when `deallocate_slab_frame` answers
  `Returned`. Check 6bedbc0a7, red at 68fe555a2 (7 of 8: a return refused as
  `RefusedDoubleRelease` left the release incomplete); fix 907add3e0. The heap frame count
  is unchanged.
- The warm-up comment in `windows_churn` now says its releases wait out EAGAIN like each
  of the 4 points' (de2912248); 68fe555a2 had not corrected it.
- The fixture-realism Minor (named slab rows the kernel's two named caches cannot emit; the
  cap fixture's empty slabs reported as nonempty) is #3457.

For DEV-166(5) the acceptance boot reports what host tests cannot settle: churn records
the try each point took to read its reports twice alike (`point-tries-warm-up`, `-baseline`,
`-midpoint`, `-end`), and the `span_release` row of `/proc/breenix/kmem` prints the spins
reading releases waited for slab page operations in flight, in total and the most in one
release (`slab_settle_spins=`, `slab_settle_spins_max=`), which churn records as
`slab-settle-spins` and `slab-settle-spins-max` (de2912248).

### DEV-166(5) acceptance boot 1 at 71ce838ad: 2 of 3, churn PASS

71ce838ad merges origin/main cc5a546f8 (#3456) into 6096b8ed0. One ARM64 QEMU boot of
processes, breengel and gui-apps (slabtie/boot1), scored 2 of 3:

- processes 154 of 154 and gui-apps 74 of 74. The three memory readings PASS, counting 22,
  36 and 27 pages (slab credit 4, 25 and 29 against `slab_credit_cap=750`).
- windows/churn PASS in 232 ms: `incomplete-releases=0`, each of the 4 points held still on
  its 2nd try, `slab-stamp-retries=0`, `slab-stamp-failed=0`, `slab-settle-spins=0`,
  `slab-settle-spins-max=0`, `first-half-live-objects=1`, MemFree change +4 kB.
- breengel 400 of 401: `windows/two-buffer-capture-load` waited 75 ms in one ACQUIRE, past
  its bound of the longest capture (64 ms) plus 10 ms. Neither the case nor
  `kernel/src/window/` changed since e1e2ba1e3, whose boot read 18 ms, and this branch's
  only runtime change outside op 6 since then is `give_page`'s comparison of
  `deallocate_slab_frame`'s answer. Filed as #3459 with the evidence; the case and its bound
  are the window lane's.

The boot also showed a defect of de2912248: churn made 13 VALUE records and
`libbreenix::suite` prints 12 a case (`RECORDS_PER_CASE`), so `second-half-live-objects` was
dropped. Check 56ba3caed, red at 71ce838ad (27 of 28); fix 894f97d82 drops the
`buffer-allocs` VALUE (DEV-39(2): a passing run reads 200 by construction and a failing one
names its count, so that slot carries the least; its check is unchanged). DEV-166(5)'s one
repeat boot runs at the fix's head.

Major 1's limit, as DEV-166(2) accepts it: a leak whose objects each pin a fresh slab counts
by its live bytes, not by the pages it pins, until the slack it adds passes the 750-page
cap. 49 such 1024-byte objects count 13 (`slabslope-r2/recredit.py`).

### The review of e4a8b6b46: 3 Majors, each fixed check-first

gpt-6.2-sol's review of e4a8b6b46 raised 3 Majors, 3 of 3 in windows/churn. Each check is red at
the head before its fix, in `tests/breengel_churn_reading_test.py`:

| Major | Check, red at | Fix |
|---|---|---|
| 2: other processes' teardowns move the frames report's mapped counts and owner rows between two reads, while each site's frames, MemFree and the slab pages agree; the byte-for-byte compare spent all 16 tries | 529da0734, at e4a8b6b46 (28 of 29) | 5332a0e6f, a point's two frames reports compared by each site row's frames and location (`same_frame_sites`) |
| 3: a 512-byte class, empty at the baseline, holds 25 live objects at the midpoint and 0 at the end; the first half's bound of 24 failed it | d94ec034b, at 5332a0e6f (29 of 30) | 7eae480b0, a class's first-half gain counts no more than its live objects at the end |
| 1: 50 live 256-byte objects in 3 new slabs, kept after the end's op 6 stamp and before its reports; the reports showed the slabs, the stamp the case judged did not | bebfa9f72, at 7eae480b0 (30 of 31) | 51fc78456, each point's classes stamped by one more complete op 6 after its reports |

Why Major 3's bound holds against a leak: an object leaked in the first half is still live
at the end, so the first half's leaked objects number no more than the class's live objects
at the end. The f6fb77e57 review's Major 4 witness (one object per cycle beside 63 frees in
the second half) ends with 177 live objects in its class and still fails on its first
half's 50. With one-time frees only in the first half, the second half's bound is unchanged.

After 51fc78456 a clean run's points make 4 op 6 calls each (0-3, 4-7, 8-11, 12-15 in the
stand-in): 3 before the reports and 1 after. The stand-in's fixtures keyed to call numbers
moved to the same points (`transient_owner` gives its frame back after the seventh call, the
EAGAIN tests take calls 9 and 13 for the midpoint's and the end's three), and the clean
EAGAIN test adds calls 3 and 15, the warm-up's and the end's post-report releases.

Deviations (DEV-39(2)), each a test-shape detail with the architecture unchanged:

- DEV-162(3)(c)'s fixed order gains a step: after the reports and MemFree, one complete op 6
  and a kmem read for the stamp. The stamp before the reports cannot count objects kept
  after it that the reports show, and no stamp is taken without an op 6.
- DEV-166(1) accepted "agreeing double reads" for Major 6; the frames reports now agree in
  each site's frames and location rather than byte for byte, because those are what the
  verdict reads and teardowns elsewhere move the rest.
- The first-half bound of 27b5fb0b7 (DEV-166(1)) now caps each class's gain by its live
  objects at the end. That is stricter than DEV-162(3)(b)'s second half alone and passes
  only first-half gains the end stamp shows were not kept.

Host tests run once at 51fc78456: `tests/breengel_churn_reading_test.py` 31 of 31. The
suite-breengel bin builds for aarch64 and x86_64 with 0 warnings. No boot was run for this
round (DEV-30); whether each point's post-report op 6 completes within its 200 calls on a
guest is the acceptance boot's to show, and churn's `incomplete-releases` value counts any
it waited out.

## Acceptance result of 788d634cb (an earlier round)

The kernel and userspace trees at 788d634cb, the first acceptance boot's head
(Vigil 20261201T172631Z-qemu-93118). Scored with `scripts/suite-sequence.py score breengel <serial>
--arch aarch64`: FAIL. 401 of 401 cases pass (capture-across-destroy -4 kB, churn +4 kB), and
memory/reclaimed reads 52 pages short against an allowance of 48 (main cf1496f15 read 57 in phase 2).

## Deviations (DEV-39(2))

- The churn case's reading is the highest of 3 MemFree samples, each after a complete op 6, rather
  than one sample. A page the cycles retain lowers 3 of 3 samples, so the verdict stays exact; a
  passing allocation in another process (blogd's 250 ms snapshot read) lowers fewer.
- The release wait ends only on a kill (EINTR) or a failed reset (EIO), not on a caught signal
  (superseding the first round's killable-and-interruptible wait, which the review found let CAPTURE
  report success with the frames held). It is bounded by the GPU watchdog and reset, as a device
  request is.
- After a failed reset, DESTROY, RESIZE, CAPTURE and RELEASE_REMNANT return EIO after their own
  effect: the window is gone, the new buffers are published, or the copy is made, but the frames
  they let go of stay with a device that may still use them. RESIZE's EIO follows its RESIZED
  event, because the alternative, success, would report frames freed that are not.
- A capture of a let-go buffer that is not the last holder waits for the operation that let go
  (DESTROY or RESIZE unmapping it) and for any unref receipt published by then, but not for
  another reader still holding the buffer, which frees the frames itself when its copy ends
  (review of 9593f4c20: a reader's copy to user memory has no device bound, so waiting for it
  had no bound).
- On GK208, which reserves no unref at creation (`reserve_unref`), a buffer ended while device
  work still holds it publishes no receipt, so a capture of it does not wait for the device's
  answer. That backend is x86-metal only; the failure this item fixes is VirGL's.
- Op 6 holds preemption off from its first slab release until the GPU tables are copied, so no
  other thread refills this CPU's magazines in between. Interrupts stay enabled: `with_core`
  takes the GPU core's spin lock with them enabled, and masking them around that lock would
  change its discipline, which this item does not do. An
  interrupt handler that frees an object of the copy's class on this CPU inside that window can
  still place the copy in that object's page.
- The churn case's frames report is one read on each side, not three samples like MemFree: a page
  another process gains at its own site during that read fails the case. That is the stricter
  error, and the suite is quiet then.
- DEV-158(2)(a) asks for a per-class slack bound derived from the class's slab size. Slabs are
  one page in each of the 25 classes, so that gives a bound of one page, while the earlier census boots' class rows
  (`heapmem/census-boot`, each suite's first before and after row) show the 64-byte class's
  slack growing by 17 pages across gui-apps with no leak named there. The bound is 30 pages, the rounds
  one CPU's loaded and previous magazines hold at the starting magazine size (2 x 15), which is
  how many objects the magazines can scatter across fresh pages without a leak. Since
  DEV-162(3)(a) no class fails a reading on its own: the 30 pages are each class's share of
  the aggregate credit's cap.
- DEV-158(2)(c) names the window-path classes; churn checks the 25 size classes against the
  live-object bound (50, one object per two cycles), because the classes a window path
  touches are not listed in the code and a superset is at least as strict.
- DEV-158(2)(a) counts live bytes as objects times the class size; the reading counts each
  object as `1 / (4096 / size)` of a slab instead, because a slab's tail past its last
  object can hold no object, and counted as slack it credited a 400-byte class's full slabs
  (review of e0ba6976a, Major 1).
- DEV-158(2)(a) rounds live bytes up to pages per class; the verdict counts each class's
  slack exactly and rounds only the classes' summed credit, down, because rounding each class
  at each end lost up to a page of live growth per class (Major 2). The rows still print
  whole pages. Since DEV-162(3)(a) the credit is one aggregate over the classes, rounded
  down once (above).
- DEV-158(2)(c) bounds each class's live growth; churn bounds the classes' summed growth
  instead, because a per-class bound passed one object per cycle split over three classes
  (Major 4). The sum is at least as strict.
- DEV-158(2)(c) keeps churn's MemFree condition; it now also requires MemFree to fall by no
  more than the reports' net frames, because a frame a baseline report counted that no MemFree
  sample saw offset a kept frame at its site (Major 6). In the strict direction this fails
  the case when a frame present at a baseline read is given back before that sample.
- A reading stamp keeps each CPU's magazine lock until its last CPU is read. Each is still a
  `try_lock` taken under the depot and class locks the stamp already held, so the stamp
  waits for no lock it did not wait for before and the lock order is unchanged (Major 7).
  The guards sit in a fixed array of 256, the kernel's largest `MAX_CPUS`, indexed by
  registered CPU rather than by slot (DEV-162(3)(d)): a slot table of any length stamps, and
  only more than 256 registered CPUs refuse the stamp, which leaves the release incomplete
  rather than wrong.

