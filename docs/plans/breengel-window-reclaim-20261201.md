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

## Deviations (DEV-39(2))

- The churn case's reading is the highest of 3 MemFree samples, each after a complete op 6, rather
  than one sample. A page the cycles retain lowers 3 of 3 samples, so the verdict stays exact; a
  passing allocation in another process (blogd's 250 ms snapshot read) lowers fewer.
- The release wait is killable. A signal ends it with DESTROY's or CAPTURE's result unchanged, and
  the frames are freed when the device's answer is reaped, as before this change.

## Acceptance

One ARM64 QEMU boot of the breengel suite at the final head, scored with
`scripts/suite-sequence.py score breengel <serial> --arch aarch64`.
