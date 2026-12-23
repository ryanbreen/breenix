# Effort suites

As of 2026-10-18 (S23), x86-64 requires evidence from x86-metal using the metal boot loop.
The main path measures ARM64 QEMU, Parallels and VMware. Earlier x86 QEMU gate
and landing requirements below are superseded by [the execution policy](../x86-execution-policy.md);
legacy QEMU scripts require the operator's `BREENIX_ALLOW_X86_QEMU=1`.
`breenix-runs run x86` is retired for execution; that variable permits only `--dry-run` planning.

An effort suite is a userspace program, `/sbin/suite-<id>`, that the production kernel runs
as PID 1 to show how far one POSIX area works: it runs a list of cases, prints one serial
line per case and draws a scored panel on screen. Vigil reads the manifests here and the
serial lines a suite boot prints.

## Required ARM64 sweep checks

Include one strict QEMU boot in each ARM64 sweep alongside the userspace
suites. Use the sweep's ext2 image and build the test kernel last, since the
default build writes the same binary.

```sh
cargo build --release --features boot_tests --target aarch64-breenix-kernel.json \
    -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64
docker/qemu/run-aarch64-boot-test-strict.sh 1
```

Keep the boot ID, serial and strict verdict with the sweep. Require the gate
to pass independently of the registry result. It also checks the busy-CPU
reclaim oracle and requires 6 of 6 pinned-placement fields to read 0 in each
sample with no first-hold marker.

## Manifest: `docs/suites/<id>.json`

```json
{
  "id": "files-io",
  "title": "Files & I/O",
  "area": "Files & I/O",
  "summary": "One plain sentence: what passing every case demonstrates.",
  "binary": "/sbin/suite-files-io",
  "categories": [
    { "id": "open", "title": "open / creat flags",
      "cases": [ { "id": "creat-excl", "title": "O_CREAT|O_EXCL fails with EEXIST on an existing file" } ] }
  ]
}
```

`area` is the POSIX area name Vigil's syscall page uses. Suite, category and case ids are
lowercase words of `a-z` and `0-9` joined by `-`. The binary runs exactly the manifest's
categories and cases, in the same order and with the same titles. `tests/suite_manifests.rs`
checks every manifest's shape and ids, and checks it against the table the suite runs: it
parses the suite's source, `userspace/programs/src/suite_<id>.rs` with `-` in the id written
as `_`, and reads the `static` that `main` calls `.run()` on, so comments, disabled code and
calls outside that table do not count.

A case may declare a `targets` list of guest architectures (`aarch64` and
`x86_64`). The guest registration uses a matching `cfg(target_arch = "...")`.
Scorers and the deadline helper count only cases registered for the guest's
architecture. Cases without `targets` run on both architectures.

A suite may declare `minimumGuestMemory` with a positive integer `mib`
and a nonempty `derivation`. The interactive ARM64 QEMU launcher uses
the largest declared minimum among the selected suites. It uses 512 MiB
when the selection has no declaration.

A case may also have optional `expect` and `expectEnd` strings: non-empty visual
guidance of at most 300 characters each. `expect` describes only the judged picture;
`expectEnd` overrides it for an `end` checkpoint whose displayed content differs.
These are documentation for screen review; the suite runner and scorers do not read
them. Other unknown case keys remain invalid. The exporter resolves the checkpoint
to one `expect` sentence and records the documentation commit, without changing the
candidate's evidence identity or PNGs.

Coordinates start at the picture's top left; rectangle end coordinates are exclusive.
An intent picture excludes its checkerboard and white border. Small GPU viewing
patches sit at the screen origin on charcoal (#181512) only in the end screen;
that surround is omitted from their intent descriptions. Overlays cover earlier
shapes, so their geometric bounds do not promise a uniformly filled rectangle.
Text origins do not promise an ink pixel. The mechanically supported form is
`the text 'Wi é A', white (#FFFFFF), starting near x=8, y=40, font size 16`, with
the picture background named separately as `on navy (#0A141E) background`.
Antialiased coverage need not reach its source colour; gradient endpoints and
mosaic origin colours are named as exact pixels only when the expectation formula
and visibility make them exact. Colour values describe displayed RGB, with capture
alpha forced to 255. Prose comes from the cases' expectation code, constants and
references; captures are not the source of an expectation.

### Planned categories

A category whose `cases` list is empty is planned: an effort names it before its cases exist,
and its cases arrive with the lane that implements it. The binary leaves planned categories out
and runs the others exactly as above, so a boot does not report an empty category. A manifest
in which each category is planned is a skeleton (`server`, `filesystem` and `toolchain`
today; `users` has cases for its `kernel-checks` categories only): it has no suite source, binary or install entry yet, `scripts/suite-sequence.py`
refuses it in a `--suite` list, and `all` leaves it out with "no cases yet". An effort
milestone measured by a planned category is not complete, including when its other categories pass.
Full-suite scoring refuses acceptance while a manifest category has no cases; targeted runs of populated
categories remain available for development. A milestone acceptance boot uses
`metal-run boot --suite users --milestone users/kernel-checks`: the scorer resolves the category set from
that boot commit's `docs/efforts/path.json` and refuses missing or empty measured categories. It checks the full
boot record order, counts, memory and fatal output, then requires the measured cases to pass. Other categories'
case failures remain in the serial evidence and do not complete their milestones. This is a milestone verdict,
not a full-suite PASS. `all` leaves partially populated suites out with "planned categories have no cases";
run those suites explicitly with their milestone selector. See [effort measures](../efforts/README.md#measures). <!-- claim-lint:ok: `all` is the flag's name; scripts/suite-sequence.py (resolve) implements this paragraph and tests/suite_sequence_test.py exercises it. -->

### Host-run categories

A category marked `"hostRunner": true` is scored by a host tool. The guest suite's table omits it.
`tests/suite_manifests.rs` compares the binary's table with the other populated categories and asks
the host tool to check the category's cases (`--check-manifest`). A guest verdict expects no
case records for the category, `--milestone` refuses to score it, and `all` leaves the suite out.
`scripts/metal/server-suite` scores the users suite's `operator` category against a persistent
boot and puts its records in that boot's store and `milestone-verdict.json`. The filesystem
suite's `power-cut` category uses the cold readback described below. <!-- claim-lint:ok: `all` is the flag's name; scripts/suite-sequence.py (resolve) and tests/suite_sequence_test.py (test_all_leaves_out_suites_with_host_run_categories). -->

A suite whose cases read clocks, measure time or exercise concurrency adds
`"timingSensitive": true`, including smoke for its monotonic-clock case.
`tests/suite_manifests.rs` checks this classification as well as manifest shape.
Boot tooling records host load at start and verdict without waiting for it to fall
on either host, as "Shared host slots" in `docs/boot-path.md` describes. The
`timingSensitive` flag classifies the workload; it does not request a default wait.

## Watching a category or one case

Use `scripts/boot-interactive.sh --mode suite --suite ID --case CATEGORY/CASE`
on ARM64 QEMU, or `./run.sh --parallels|--vmware --suite ID --case CATEGORY/CASE`.
Use `--case CATEGORY` to run that category, including its complete manifest case list.
The selection lives in the shared suite runner, so each suite takes it the same way.
It runs only the selected cases, with the same isolation, limits, measurements and display
as a full run; any setup belongs to that case. The panel shows only that case and
identifies the run as one case. The three launchers hold its final panel for
`BREENIX_SUITE_HOLD` seconds (default 5) after a two-second render delay.
An unknown ID runs no case and prints an ERROR listing the suite's category/case IDs.

One-case START and DONE records carry `only=CATEGORY/CASE`, for example:

```text
SUITE smoke START cases=1 only=process/getpid
SUITE smoke CASE process/getpid PASS ms=0
SUITE smoke DONE passed=1 failed=0 skipped=0 total=1 only=process/getpid
```

An unknown case ends with `passed=0 failed=1 skipped=0 total=1 only=CATEGORY/CASE`.
A one-case run stops before a suite sequence's next suite and is not full-suite
evidence, even for a suite with one case: the launcher's explicit selection checks the
selected case's records, and the full-suite scorers reject a START or DONE that ends
in `only=`. Whole-suite host disk checks are skipped for a watched case because they
depend on other cases. The launchers do not register one-case boots with Vigil, whose
scorer would count them as suite boots.

## Serial lines

The suite's stdout, one line each, in this shape:

```text
SUITE <id> START cases=<total>
SUITE <id> CASE <category>/<case> PASS ms=<n>
SUITE <id> CASE <category>/<case> FAIL ms=<n> msg=<short plain reason, no newlines>
SUITE <id> CASE <category>/<case> SKIP msg=<why>
SUITE <id> DONE passed=<p> failed=<f> skipped=<s> total=<n>
```

If setup fails, the process emits one `SUITE <id> SETUP FAIL reason=<escaped reason>`
line and exits before START or any CASE. The ARM64 QEMU watcher and native VM
waiter report the failure when they receive the complete line.

A paced BreenGL START appends ` pace_ms=<positive unsigned 32-bit milliseconds>`
after any `only=` selection. It identifies a watch profile; CASE measurements and
DONE acceptance stay the same. Other suites do not accept or apply this field.

A full run booted as PID 1 also prints its memory record around the cases ("Memory record",
below).

Each record is one write that starts with a newline, so it always begins its own line even
when other output on the same serial port (the x86-64 scheduler's COM1 breadcrumbs) left a
line unfinished; a reader takes the lines that start with `SUITE <id> ` and ignores blank
lines.

Each case runs in a forked child whose stdout and stderr go to `/dev/null` to keep
case output out of the suite record stream. The runner writes the VALUE and WAIT
records below to serial while the case runs. A case that crashes or runs past the
suite's time limit is a FAIL whose message says so. The default is 10 seconds, with a named
25-second allowance for `time/clocks/rate-counter` to bound the RTC measurement
and a named 30-second allowance for `toolchain/linker/links-reference-objects` to
link and run 30 programs in sequence on the R240. The 10-second watchdog stopped
that case after 24 fresh executable loads in `20261122T102349Z-metal` and after 28
in `20261122T104653Z-metal`. `toolchain/c-core/corpus-three-producers` has a
45-second allowance to compile and link the 22 inputs on the guest in sequence
and run each producer's executable. `toolchain/c-core/hello-over-ssh` has a
60-second allowance for the 45-second listener lease plus fixture setup,
receipt verification and cleanup. The suite also reports a FAIL for a case it cannot
start in a child. The suite goes on after a case fails. The suite waits on a case by
polling, not sleeping, so a monotonic clock that stops is reported as a FAIL too. If the
suite itself stops, the missing CASE lines show where.

### Live measurements: VALUE, WAIT and PULSES

While a case runs it may print three more records, so a reader such as Vigil can show the
numbers behind a result and count down a wait as it happens:

```text
SUITE <id> VALUE <category>/<case> <name>=<number><unit> [expect=<low>..<high><unit>]
SUITE <id> WAIT <category>/<case> until=<ms> for=<ms> result=<name>
SUITE <id> PULSES <category>/<case> every=<us> limit=<us> at=<us>,<us>,...
```

VALUE reports a quantity the case measured and asserts on: a clock reading, a drift in
ppm, how late a sleep ended, a timer's period, an overrun count. `<name>` is lowercase
words of `a-z` and `0-9` joined by `-`; `<number>` is a decimal integer, optionally
negative, optionally with a fraction (`-12`, `340`, `0.5`); `<unit>` is lowercase letters
written straight after it (`us`, `ms`, `ppm`, `hz`, `s`), or nothing for a count. The
optional `expect=` gives the inclusive range the case accepts, in the same unit. WAIT says
the case has started waiting `for` milliseconds on a sleep or a timer, ending at `until`,
CLOCK_MONOTONIC milliseconds (the time since boot); a reader that has no clock of the
guest's counts down `for` from when the line arrived. `result` names the VALUE that says
how the wait ended: the wait is over when the case reports a VALUE of that name, and a
VALUE of any other name reported meanwhile leaves it running. PULSES gives the times a
periodic timer fired, each in microseconds after the case armed it, the programmed period
`every` and how late an expiry may come, `limit`; it carries at most 32 times. None of the
records is a result: the CASE line that follows decides the case.

<!-- claim-lint:ok: libs/libbreenix/src/suite.rs sets RECORDS_PER_CASE to 12 and emit_record drops records after that cap. -->
They are written like the other records, one write starting with a newline. A case prints
them through `value(name, number, unit, expect)`, `wait_for(ms, result)` and
`pulses(every_us, limit_us, at_us)` in `breenix_suite::suite`,
which write to a close-on-exec copy of the suite's stdout the case keeps before its own
output goes to `/dev/null`; a program the case execs cannot print them. They name the
running case, appear between its suite's START and DONE, and are bounded: a case reports
the few quantities it asserts on, never one per loop iteration, and the runner drops any
past `RECORDS_PER_CASE` (12) in one case process. Readers that know only START, CASE and
DONE skip them; `scripts/suite-verdict.py` accepts them when they are well formed and name
a manifest case, and does not count them.

The suite's own panel shows them too. Under the category groups, a live strip shows the
clocks as they tick (CLOCK_MONOTONIC to the millisecond, CLOCK_REALTIME as UTC wall time
with a bar sweeping each second), the running case's latest WAIT as a countdown that drains
in real time and then shows the VALUE the WAIT names once the case reports it (how late the
wait ended, say), and the case's latest VALUEs in large digits on gauges: the `expect` range
as a band and the value as a needle, green inside and red outside, with an arrow when it is
off the scale. A case that reports PULSES is also drawn as a pulse train: each expiry at the
time it was observed, against ticks at the programmed period, green when it came no earlier
than its tick and no more than `limit` after it, red otherwise. The strip takes the height the
groups leave, draws larger digits when there is room and leaves out what does not fit on a
small framebuffer; the category bars and the score are unchanged. The case sends each
record to the runner as well, down a close-on-exec, non-blocking pipe, and the runner draws
the strip about 15 times a second while it polls for the case to exit, flushing only the
strip. Nothing is drawn in the case's process, and no tolerance depends on the display. A
disk whose `/etc/breenix/suite-live` reads `off` gets the panel without the strip and no
pipe.

After every case the runner compares CLOCK_REALTIME with CLOCK_MONOTONIC: when CLOCK_REALTIME
has moved more than 100 ms against it since the case started, the runner sets it back and
fails the case saying so, whether the case passed, failed or was killed for running too
long. A case that sets the clock still puts it back itself.

A case can bound its own waits by `case_ms_left()`, the time left before it is killed. When
a case ends, any process it left behind has been reparented to the suite, which runs as
PID 1; the suite kills them all with `kill(-1, SIGKILL)` and reaps them before the next case,
so no case sees another's processes. A case whose processes outlive SIGKILL is a FAIL.

### Memory record

A suite has to give back the memory it used: a suite that leaves memory allocated once its
processes are gone fails like one with a failing case. A full run booted as PID 1 (a boot of
one suite, or each suite of a sequence) prints its memory record
(`breenix_suite::suite::memory_record`):

```text
SUITE <id> MEMORY before free=<pages> heap_free_kb=<kB> <owner>=<pages> ... receipts=<n> settle_ms=<ms>
SUITE <id> MEMORY after free=<pages> heap_free_kb=<kB> <owner>=<pages> ... receipts=<n> settle_ms=<ms>
SUITE <id> MEMORY reclaimed=PASS|FAIL free_before=<pages> free_after=<pages> allowance=<pages>
```

- `MEMORY before` comes after START and before the first case. After DONE, the runner kills
  and reaps any process left (each case's were swept after it), then prints `MEMORY after`
  and the `reclaimed` verdict, before `SUITE_SEQUENCE READY`.
- Before launching GUI Apps, init waits for its SSH boot oracle and server-side
  connection handlers to finish and for the finite ARM64 boot counter helper to be
  reaped. A GUI Apps memory failure prints the paired resident samples as
  `SUITE_MEMORY_PID gui-apps <before|after>` records. Each row has `pid`, `name`,
  `user_pages`, `user_stacks` and `page_tables`. The header reports row truncation or
  skipped address spaces. The runner yields and retries a busy census after taking the
  aggregate sample. On failure it reports an unavailable side with its final `errno`,
  or `reason=not-sampled` if no census attempt was made. Compare the PID changes
  with the aggregate MEMORY owner changes. A shared frame can appear under more than one
  PID, and the aggregate can include tracked frames with no user mapping.
- What the runner keeps for its final panel exists before `MEMORY before`, so both samples
  count it: a framebuffer suite's mapping of the display, and the GPU suite's view, a GPU
  context and its 2560x1600 scanout target (4013 pages).
- `free` is MemFree in 4 KiB pages as the reading's op 6 release recorded it (below), and
  `heap_free_kb` is `/proc/meminfo`'s KernelHeapFree.
  The owners are the `owner` rows of `/proc/breenix/frames`: allocated frames by what holds
  them, from the source of the code that allocated them. `user_stacks` are the stack pages
  exec and process creation map, `user_pages` the other pages mapped into processes (program,
  heap, anonymous and shared memory, copy-on-write copies), `page_tables` process and kernel
  page tables, `page_cache` the file pages the per-inode cache holds (`memory::file_map`),
  `kernel_stacks` kernel and per-CPU stacks, `buffers` device, DMA and display buffers, and
  `other` the rest, the kernel heap's growth among it.
- Boot's own work is not the suite's. On x86-64 the boot thread goes on after the first
  program starts: it starts the console executor and, on bare metal, the tick census, which runs
  a 0.5-second window on one CPU after another (5.6 seconds together for the R240's 4 CPUs in boot
  20261021T024142Z-metal), so a suite that starts at once would count their kernel stacks. Each sample first waits, up to 30 seconds, until `/proc/breenix/frames`
  reports `boot settled=1` (`kernel/src/boot/settled.rs`; ARM64's boot thread enters the first
  program itself, so it reports 1 from the start).
- Reclamation is deferred: an exited process's tables and the image an exec replaced go back
  through reclaim receipts, and an exited thread's kernel stack from an idle CPU. So each
  sample then waits, up to 5 seconds, until no receipt is outstanding and MemFree has held
  still for 100 ms. `receipts` is what was still queued when it stopped waiting, and
  `settle_ms` how long the sample waited, both waits together. The proc row
  `reclaim outstanding` reports the row-owned receipt count, including reaped tombstones, receipts awaiting
  publication and receipts temporarily removed from the queues by a drain.
- A cache's clean contents are not the suite's. Before each reading the runner releases its own
  allocation cache and asks the kernel, through test control op 6 `RELEASE_CACHES`, to drop
  the block cache's clean, unpinned entries and then give back the slab layer's cached objects
  (DEV-139). ext2 reads go through that cache as 512-byte device sectors, which it keeps as slab
  objects within its RAM/32 bound, so they count in `other`: the console suite's getty and chvt
  cases left 610 to 635 pages of them. Released, their slab pages stay in the CPUs' magazines and
  the depot until those go back to the slabs (79 pages short with the release alone). Last, the
  op gives back each span arena's kept empty 2 MiB span (DEV-141(3)): an arena keeps one by
  design, so a suite whose peak needed one more span on a CPU left it kept, 512 pages, with
  about 100 KiB more live (processes and gui-apps). An arena's only span goes too when it is
  empty: kept through the before reading, it is 2 MiB a leak can fill without mapping a frame
  (the review of #3426). A span holding a live block stays. The page caches are not touched,
  so both readings hold them alike. Live kernel objects still count.
- Span blocks count by their bytes (DEV-144(2)). A span is mapped whole, so the free count
  alone sees span blocks a span at a time: a suite whose long-lived blocks land in a span no
  arena held at the before reading would read 512 pages short (527 for 6 KiB live in one boot),
  and a leak that fills a span already mapped would move no free page. So the complete release
  has each arena record its slack, its spans' pages less `ceil(used_bytes / 4096)`, in the same
  lock hold, then records MemFree's figure after its flush, and `/proc/breenix/kmem` prints
  them (`span_release last= complete= free_pages=` and a
  `span_slack_<arena> epoch= spans= used_bytes= slack=` row per arena). That free count is the
  reading's `free`: read later from `/proc/meminfo`, it could hold a span mapped after the
  release and given back by the next one, which moves neither release's stamps. A release
  during which anyone else mapped or unmapped a span is not complete. The MEMORY lines carry the
  total as `span_slack=`, each side prints `SUITE_MEMORY_DETAIL <id> <when> slack arena=<name>
  spans=<n> used_bytes=<bytes> slack=<pages>` per arena, and before its verdict the runner prints
  `SUITE_MEMORY_DETAIL <id> verdict free_short= span_slack_before= span_slack_after=
  counted_short=`. The verdict passes when `counted_short` is within the allowance: the fall
  in free pages less the span credit, which is the arenas' summed slack growth but no more than
  the span pages each newly mapped, summed (one credit for the span layer, as for the slab
  classes). A fresh span's unused pages come off; live bytes filling mapped spans count page
  for page; blocks freed inside a span that stays mapped give back no frame, so they earn no
  credit against a leak outside the spans; a block moved from one arena's mapped span to
  another's counts no page. It fails the reading, naming the arena, when
  one arena's slack grew by more than one span (`SPAN_SLACK_GROWTH_LIMIT_PAGES`, 512).
  The runner takes a reading only when two complete releases in a row and a further one record
  the same free count and the same spans in each arena, and the reading takes that further
  release's stamps: a block allocated from a mapped span after the reading's release would
  otherwise be missed. Block bytes inside a mapped span are not compared, because they move no
  frame and kernel threads that run through a suite (the console's render thread among them)
  move them between releases; compared, neither of the console suite's 2 readings held still
  (DEV-149(2)). When the wait ends, the error names what moved: the free count, an arena's
  spans, or the closing release that was not complete. The verdict counts the before reading
  at each arena's floor, the fewest block bytes among the releases it held still across, and
  the after reading at its closing release; the before side's detail rows and `span_slack`
  print the floor. A live allocator's block held at the before reading's closing release and
  not at another of its releases then offsets no leak in its arena: counted at the closing
  release, it let 49 pages count as 46 and pass (the review of dbb163603).
  `scripts/suite-verdict.py` recomputes each row, each side's total, the arena set, the credit,
  the bound and the verdict. A record whose MEMORY lines carry `span_slack` fails a scorer
  given no slack rows (`memory_details` gives a caller them), so the GT710 tools pass theirs.
- Slab objects count by their bytes (DEV-158(2)). Kernel heap objects up to a page live in
  one-page slabs, one size class per slab (c89b1dfee, b75200e4c), and the free count sees a
  slab whole: a page holding one live object reads as a page, whichever page the magazines
  handed that object out from. On nearly identical trees breengel's span live bytes moved by
  the same +61,688 bytes in three boots while its slab pages moved by +19, +30 and +40, so it
  read 44, 47 and 63. So the complete release also stamps, just before its free count, each
  size class's slabs, live objects (handed out by the slabs and in no magazine, read with the
  class's depot and slab locks held and each CPU's magazine lock taken with `try_lock`) and
  empty slabs (`slab_stamp_<size> epoch= slabs= live= empty= slack=` rows of
  `/proc/breenix/kmem`). A class's slack is its slabs less `ceil(live * size / 4096)`. A
  busy lock, a retire between the depot's count and the slabs, or a slab page taken or given
  back between the stamp and the free count makes the release incomplete: a slab page
  operation counts itself in flight before its frame can move and as moved only when a frame
  moved, and the release retries its stamp and free count up to 4 times when one moved a
  frame, first waiting out an operation still in flight (a take may yet find no frame) for
  up to 65,536 spins across its tries. The MEMORY lines
  carry the total as `slab_slack=`, each side prints `SUITE_MEMORY_DETAIL <id> <when> slab
  class=<size> slabs=<n> live=<objects> empty=<n> slack=<pages>` per class, and the verdict
  detail adds `slab_slack_before= slab_slack_after= slab_credit= slab_pages_net=
  slab_live_pages_net= slab_credit_cap=`. The slab credit is one aggregate over the classes
  (DEV-162(3)(a)): S, their net change in slabs, less max(L, 0), L their net change in live
  objects as pages (an object gained takes its share of a slab, one freed gives back its
  bytes, so L rounds against the credit), at most the classes' count times
  `SLAB_SLACK_GROWTH_LIMIT_PAGES` (30: the rounds one CPU's loaded and previous magazines
  hold at the starting size), rounded down. It can be below 0. The counted shortfall is
  therefore at least the frames kept outside the classes' slabs and the cache infrastructure
  below, plus max(L, 0). Live slab objects count page for
  page, and slack past the cap counts as pages. No class fails a reading on its own; a
  differing class set does. The before reading counts each class at the closing release's
  slabs and its fewest live objects among the releases it held still across. The named
  caches, descriptors and magazines have no class row and count page for page. So the release
  packs the slab descriptors into as few pages as hold them (DEV-351, `SlabCache::pack`), and is
  incomplete while a pack could still empty one. A slab takes its descriptor from whichever
  descriptor page has room when it is made, so the descriptors of slabs that stay were spread
  over the pages of slabs a suite made and gave back: breengel run alone on the R240 ended with
  13 to 17 more descriptor and magazine pages than it began with, for 52 to 56 more slabs,
  whose descriptors fit in one page. The scorer
  recomputes the rows, the totals, the class set and the credit.
- The complete release also stamps the table pages installed in the fixed kernel VA
  windows and the stacks of the global page daemon and readahead worker. Kernel VA
  unmap returns the backing frames and keeps the tables installed for reuse. Each
  of those two cache services starts at most one resident worker. The runner emits
  `SUITE_MEMORY_DETAIL <id> <when> cache kva_tables=<pages> pagedaemon=<pages>
  readahead=<pages>` for each settled reading. The verdict credits their signed net
  change. The scorer verifies the rows against page-table and kernel-stack
  ownership. User page tables, mapping backing pages, per-mount workers, file
  cache frames and other allocations still count through the usual ownership and
  allocator rules. Captures without cache stamps get zero cache credit.
- Both readings print the heap's shape as `SUITE_MEMORY_DETAIL <id> before|after kmem` lines:
  `heap_live_bytes`, `heap_frames`, the spans mapped and unmapped, the vmap blocks, and a
  `span_arena_<cpu>` or `span_arena_shared` row per arena with its spans, `kept` (whether one of
  them is its kept empty span) and `used_bytes`.
- A daemon that lives through both readings is the suite's memory, so a daemon's resident
  set must not grow with what a suite asks of it: smbfsd writes each page of its two 64 KiB
  I/O buffers before its first request, so they are resident at both readings (gui-apps' SMB
  cases had taken the read-write mount's smbfsd from 15 to 48 user pages as large requests
  wrote more of them). A release the sampler cannot see complete, such as giving the pages
  back before each wait, could hold them at one reading and not the other.
- A reading is taken only after a complete release. The op returns EAGAIN when the block
  cache kept an entry (in use, in flight or dirty; it asks a dirty entry's holder for a commit),
  a busy slab lock left rounds or an empty slab behind, or a busy arena or span-window lock
  left a kept span. A later release could give those
  back and offset a leak: 20 pages kept at the before reading would let a 49-page leak read
  29 short and pass. The settle loop releases at each step and holds still only after two
  complete releases in a row. A release still refused or incomplete when the 5-second wait
  ends makes that side a `SUITE <id> ERROR memory ...` line, so the verdict is FAIL. A failing
  record's detail adds `/proc/breenix/kmem`'s lines.
- The verdict is PASS when `free_after` is at most `allowance` pages below `free_before`.
  The allowance is `MEMORY_RECLAIM_ALLOWANCE_PAGES` in `libs/libbreenix/src/suite_memory.rs`,
  set from the measurement below; only the operator loosens it.
- `scripts/suite-verdict.py`, and through it `suite-sequence.py score`, the launchers and the
  metal driver's scoring, fails a full run whose memory record is missing, out of place, or
  contradicts its own figures, or says `reclaimed=FAIL`. Under G35(3), both it and
  `scripts/metal/gt710-suite` also refuse a record whose allowance differs from
  `MEMORY_RECLAIM_ALLOWANCE_PAGES`, read from `libs/libbreenix/src/suite_memory.rs`;
  the retained build definition includes that source. The constant remains 48.
  The launchers wait for the record
  before they stop the VM. A record that cannot be read is a `SUITE <id> ERROR memory ...`
  line and `reclaimed=FAIL`. A one-case run (`--case`) is not full-suite evidence and has no
  memory record.

The allowance comes from leak-free boots: two of the fifteen suites, and one of the memory
suite alone (2026-10-19):

| Boot | Suites short of `free_before` | Why |
|---|---|---|
| ARM64 QEMU, 4 CPUs, 512 MiB, fifteen suites | 15 of 15 by 5 to 7 pages | The runner's own pages: its heap, and copies of its pages that a forked case wrote |
| R240 (a diagnostic build of this branch), fifteen suites | 12 of 15 by 5 to 7 pages | As above |
| | terminals and networking by 37 pages | Each started a kernel worker on first use (`kptyhup` for PTY hangups, `ktcptimerd` for TCP timers), whose 32-page stack stays for the rest of the boot |
| | console 42 pages over | Kernel stacks freed during it came back |
| ARM64 QEMU, memory suite alone | 38 pages | The runner's own pages: booted alone it draws its live panel, and its heap grows with it |

ARM64's kernel stacks are not taken from the frame ledger, so its workers do not show. The
allowance, 48 pages, is the largest deficit, 38 pages, with headroom; a process image left
behind is 300 pages or more.

Both workers now start with boot, beside the other kernel threads, so no suite counts their
stacks (#2233). On the R240, `ktcptimerd`'s stack on top of the runner's own pages had put
the sdk suite, whose C and Rust apps open TCP sockets, 63 pages short. On x86-64 a thread that
terminated while a reclaim pass was running could also lose its place in the count the idle
loop reclaims by, and keep its 32-page kernel stack past the second sample; a pass now adds
back what it leaves instead of overwriting the count.
The runner's own pages included its allocation cache: Breenix's `malloc` maps each block and
keeps up to 16 freed blocks of each size class up to 2 KiB (at most 128 pages), so they grew as
the runner drew its panel and formatted its records. Each sample now first unmaps that cache
(`__breenix_malloc_release_cached` in the C library), so both samples count what the runner
uses and not free blocks it holds for reuse. The users suite at 105 cases had been 53 pages
short with the cache counted and was 9 pages short with it released (ARM64 QEMU, 2026-10-21).

Issue #2729 identified another owner: the PID-1 runner's page tables. Its `malloc` maps
each block separately. Before live unmap reclaimed empty tables, one page-table frame
per visited 2 MiB window stayed until the runner exited. The runner outlives the suite's
memory record, so these frames remained even after the allocation cache was unmapped
and deferred reclaim receipts drained. Retained BreenGL records showed 29-35 table pages
per run. The same empty-table lifetime applied on both architectures; the shared unmap
path now frees a table no surviving mapping uses, after unlink and walk-cache invalidation.
The mmap hint also moves back over a freed range so later allocations can reuse it.
Neither the 48-page allowance nor the sampling boundary changes.

BreenGL emits a table census at four ownership boundaries:

```text
BREENGEL TABLES before|finale|retired|after runner_pte_kb=<kB> processes=<n> all_pte_kb=<kB> top_pte=<pid>:<name>:<kB>,...
```

`runner_pte_kb` is the PID-1 runner's `VmPTE` from `/proc/self/status`, in KiB.
`processes` counts the live processes read, `all_pte_kb` sums their VmPTE, and
`top_pte` lists the largest min(3, processes) owners in descending KiB order.
The producer emits `unavailable` when the runner field cannot be read or when the
process census fails; a partial census is not reported as a complete sum.
The GT 710 scorer and the ownership-report parser reject unavailable or malformed
censuses (G35b), even when the separate MEMORY verdict passes.
Subtract before from after and divide by 4 to express table growth in 4 KiB frames.
The all-process growth identifies the process-owned share of the global `page_tables`
delta; the remainder belongs to kernel tables. These records supplement the
`SUITE breengel MEMORY` samples and verdict without changing the 48-page allowance.

## Writing a suite

A suite is a static table and a `main` that runs it, using `breenix_suite::suite`.
The `breenix-suite` package holds the harness and its independent graphics expectations;
`libbreenix` supplies syscalls without depending on the CPU reference renderer (ruling B44):

```rust
use breenix_suite::suite::{case, category, check, skip, suite, CaseResult, Suite};

static SUITE: Suite = suite("smoke", "Smoke", &[
    category("process", "Process and time", &[
        case("getpid", "getpid returns a positive PID", getpid),
    ]),
]);

fn getpid() -> CaseResult {
    let pid = libbreenix::process::getpid()?;
    check(pid.raw() > 0, "getpid returned 0")
}

fn main() { SUITE.run() }
```

A case returns `Ok(())` to pass, and may report what it measures with `value` and
`wait_for` (see above). `?` on a libbreenix error or a string fails it with that
message; `fail(msg)` and `check(condition, msg)` fail it. The runner has no skip helper: a
case whose measurement prerequisite is missing fails with the measured prerequisite, using
the shared decisions in `breenix_suite::suite::prerequisites` (processor count, priority
inheritance, the E2BIG argument count and stack limit, an invalid semaphore value, idle
processor time and delayed block allocation). Their messages fit the runner's 160-byte
limit, and cached readback does not substitute for disk evidence. The runner still reports
a `CaseError::Skip` as a SKIP record, which fails suite acceptance: the host requires
skipped=0, failed=0 and passed=total=the manifest case count.
`scripts/boot-interactive.sh --cpus N` boots ARM64 QEMU with 1 to 8 processors to exercise
the processor prerequisites; processes/scheduling/idle-cpu needs four.

Add the binary to `userspace/programs/Cargo.toml` as `suite-<id>` and to `STD_BINARIES` in
`userspace/programs/build.sh`; `scripts/create_ext2_disk.sh` installs `suite-*` in `/sbin`.

## Booting a suite

- ARM64 QEMU: `scripts/boot-interactive.sh --mode suite --suite <id>` (fw_cfg
  `opt/breenix/mode=suite`, `opt/breenix/suite=<id>`).
- Parallels and VMware: `./run.sh --parallels|--vmware --suite <id>`.
- x86-metal: `metal-run boot --mode suite --suite <id>` on the boot host, which stages the suite's fixtures
  onto the delivered RAM-disk root and scores the boot with this manifest
  ([the metal boot loop](../metal/README.md), "RAM-disk userspace").
<!-- claim-lint:ok: `all` is the flag's name, resolved by scripts/suite-sequence.py. -->
- The first three also take a list, `--suite <id>,<id>,...`, or `--suite all`, and run the
  suites one after another in one boot ("Several suites in one boot", below).
<!-- claim-lint:ok: scripts/suite-verdict.py checks the manifest case order and DONE counts; docker/qemu/run-x86-gate.sh saves QMP screens. -->
- Legacy x86-64 QEMU gate (outside the S23 landing path):
  `BREENIX_BOOT_SUITE=<id> docker/qemu/run-x86-gate.sh` requires an operator override.
  `breenix-runs` retains only historical `run x86 --dry-run` planning and stored evidence recovery.
  The legacy gate scores
  the boot with `scripts/suite-verdict.py`: one START with the manifest's case count, a CASE
  line for every manifest case in order, a DONE that agrees with them and has `failed=0`,
  `skipped=0` and `passed=total` equal to the manifest's case count, and
  no fatal kernel output. With `BREENIX_QMP_SOCKET=<path>` QEMU also opens a QMP socket for
  screendumps, and the gate saves the final screen as `screen.png` next to the boot's serial
  logs (breenix-runs keeps boot N's as `screen-N.png`).

The last two write `/etc/breenix/boot-target` (one line, `suite <id>`) onto a copy of the
ext2 disk with `scripts/write-boot-target.sh`, which also checks that the copy's
`/sbin/suite-<id>` is the binary just built. On both architectures the kernel takes the
fw_cfg mode first (`opt/breenix/mode=suite` with `opt/breenix/suite=<id>`; on x86-64 QEMU too),
then that file, else the default `/sbin/init`. A suite binary that is missing or not a
loadable ELF for the kernel's architecture runs `/sbin/init` instead, and so does one that
then fails to start.

## Several suites in one boot

A boot can run a list of suites in turn, so a machine whose boots each cost minutes of
firmware, delivery and build time runs the list for one boot's overhead:

```bash
scripts/boot-interactive.sh --mode suite --suite directories,processes,time
./run.sh --parallels --suite all
python3 ~/.local/share/breenix-metal/metal-run boot --mode suite --suite directories,memory,files-io
```

<!-- claim-lint:ok: `all` is the flag's name; scripts/suite-sequence.py (resolve) implements this paragraph and
tests/suite_sequence_test.py exercises it. -->
`scripts/suite-sequence.py resolve` turns the argument into the list, checked before the
boot: known, distinct suite ids, each with a manifest. `all` is every suite of
`docs/efforts/path.json` the target runs (on x86-metal every main-path effort's), in path order,
leaving out those with no manifest yet or planned categories and, on a target without a 3D GPU (ARM64
QEMU without `--gpu-gl`), those whose manifest says `"needs3dGpu": true`.
On x86-metal, `all` also explicitly leaves out `gpu` while the native backend is not `ADMITTED`;
the resolver prints that reason and directs the caller to `--suite gpu`.
The native card satisfies the hardware selection check, so a named GPU suite remains runnable for
admission diagnostics and category development. Lift the aggregate exclusion only after native CAPS
reports `ADMITTED` at milestone 8.7. Two suites cannot
share a boot anywhere but at one end, and their manifests say so with `"sequence"`:
`console` (`"first"`) needs the kernel's own console on screen, and nothing gives the
console back once a suite has taken the display; `files-io` (`"last"`) has host disk checks,
read from the disk after the boot, so nothing may write after it.
`tests/suite_manifests.rs` requires `"sequence": "last"` of any manifest with `diskChecks`.
A list that puts either elsewhere is refused with that reason, and `all` orders them so.
One-case runs (`--case`) take a single suite.

The launcher writes the list to `/etc/breenix/suite-sequence` on the boot's disk
(`scripts/write-boot-target.sh IMAGE FIRST PID1_ELF LIST`) and boots the first suite as PID 1.
Each suite prints exactly the lines it prints in a boot of its own, from its START to its
DONE, so `scripts/suite-verdict.py`, the launchers' watchers and Vigil read each suite as
they read a single-suite boot. The runner (`breenix_suite::suite::sequence`) adds these records:

```text
SUITE_SEQUENCE BEGIN suites=<id>,<id>,... baseline=<entries> memfree=<kB> heapfree=<kB>
SUITE_SEQUENCE RESET <id> removed=<n> changed=<n>[ paths=<path>,...] appended=<n>[ logs=<path>,...][ retained=<n>] tcp=<n> tcpwait=<ms> memfree=<kB> heapfree=<kB>
SUITE_SEQUENCE RESET <id> FAIL <why>
SUITE_SEQUENCE RESET_KEEP <id> <bundle-path>
SUITE_SEQUENCE FRAMES <id> <a line of /proc/breenix/frames>
SUITE_SEQUENCE READY <id>
SUITE_SEQUENCE STALLED <id> cases=<reported>/<total>
SUITE_SEQUENCE FAIL exec <id>
SUITE_SEQUENCE DONE suites=<n>
```

Host launchers collect a requested sequence through `SUITE_SEQUENCE DONE`, a dead
guest, or a progress/serial stall. A failed case, failed suite, watchdog `STALLED`,
or failed reset does not end collection. Scoring follows the end of that boot.
If a boot dies partway through, the launcher boots again with only the suites
without their own complete `DONE` or `STALLED` record, preserving their order.
A failed `DONE` still retires that suite. A retry that retires no suite stops and
names the suite it could not get past and the remaining list. Operator cancellation
also stops collection. A suite whose binary could not start remains unreached,
even if the runner subsequently prints sequence DONE.

Each attempt keeps its serial and gets one Vigil boot record with the ordered suite list.
A suite that never starts gets no figure. Ctrl+C, quitting QEMU, closing its window, or
a launcher killed by a signal cancels the run without resuming. Ctrl+C waits for the
launcher to stop and clean up its VM.
<!-- claim-lint:ok: S35; host cancellation replays in tests/suite_resume_test.py and tests/suite_watcher_test.py. -->

Mac launchers reuse the
built artifacts on retries and place retry serials in separate `-resume-N`
directories beside the initial serial. QEMU keeps a boot's writable image beside
its serial. Metal's detached collector
pins the commit and submits each retry through `metal-run` and its ordinary lease
and build path; its sequence log follows the initial boot's log.

Each suite starts from the state its own boot gives it:

- **Processes and descriptors.** Once a suite's DONE is out (and its panel drawn), the runner
  kills each process but PID 1 and reaps it, closes each descriptor but 0, 1 and 2, sets
  each signal back to its default action, unblocks them and disarms its timer, then
  execs the next suite: PID 1 again, with a fresh address space and the environment the
  kernel gave the first. Processes that outlive SIGKILL are reported as a RESET FAIL of the
  next suite.
- **Files and IPC names.** Before its START the first suite records the root filesystem in
  `/etc/breenix/suite-baseline`: each path's type, permission bits, owner and size, with a
  content hash for symlinks and for files of at most 64 KiB and the modification time for
  larger files; `/proc` and `/dev` are left out, but for the POSIX shared memory and message
  queue names in `/dev/shm` and `/dev/mqueue`. The kernel starts users through
  `/sbin/init suite`, whose boot work empties `/tmp` and `/run` and reconciles `/etc`;
  when users runs later in a boot whose first suite is PID 1 itself, the first suite does
  that boot work before it records the baseline, so users starts as its own boot starts it.
  Before each later suite's START the runner
  removes whatever earlier suites created and prints RESET. A recorded path that is missing
  or otherwise differs (a fixture an earlier suite changed) cannot be put back, since no copy was
  kept: RESET names it, and that suite is scored NOT-ISOLATED, its own verdict alongside.
  Growth of pre-existing regular files under `/var/log/` is running state under coordinator
  ruling U27 for #2693 when the recorded content prefix, mode, uid and gid match.
  With an empty baseline, such as the staged `auth.log`, the prefix check covers 0 bytes:
  only the path, regular-file type and metadata constrain the new contents. This does not
  authenticate the new records or preserve records added after the baseline.
  RESET reports these files as appended, with their count and up to eight paths separately,
  and leaves them in place. Other differences remain changes.
  <!-- claim-lint:ok: `reset()` in `libs/libbreenix/src/suite_sequence.rs` records `Comparison::Appended` without writing the file; `libs/libbreenix/src/layout.tsv` declares the empty auth.log fixture. -->
  When publishing a `result=disk-only:...` evidence record for a completed UI bundle,
  the publisher creates an empty `retention.disk-only` file beside the synced bundle.
  The reset keeps a regular `/var/uitest/<suite>/<category>/<case>/retention.bundle` with
  its marker and the directories needed to reach them. RESET reports the kept bundle
  count as `retained` when positive, with one RESET_KEEP line per kept bundle.
  Unmarked case directories and other new paths under `/var/uitest` follow ordinary
  cleanup. The stopped-image scorer selects bundles from the disk-only serial records.
  Fixtures the launcher stages (the SDK suite's host results) are on the disk before the
  baseline, so they stay.
- **Network.** An earlier suite's TCP connections outlive its processes: TIME_WAIT keeps a
  connection, and its port, for 60 seconds. After the file reset the runner waits until
  `/proc/net/tcp` (the first four columns of Linux's format: slot, local and remote address,
  state) lists no listener or connection, up to 70 seconds, and RESET reports how many were
  left (`tcp`) and how long it waited (`tcpwait`). A connection still listed makes the suite
  NOT-ISOLATED.
- **What carries over.** PID numbers, the page cache and kernel memory persist across suites,
  as in any boot that runs programs one after another. BEGIN and RESET report the free memory
  and kernel heap `/proc/meminfo` shows as each suite starts (`MemFree`, `KernelHeapFree`),
  and the FRAMES lines after each come from `/proc/breenix/frames`: the frames in use, those
  lost to the allocator, the allocated frames per allocating source line (with how many a
  process page table maps or are external leaves), what became of exited processes' page
  tables, and the reclaim receipts still queued. Once the runner has reaped a suite its frames
  are back: in one ARM64 QEMU boot of the fifteen suites at 512 MiB, MemFree was 357176 kB as
  the first started and between 356332 and 356992 kB as each later one did, and the frames in
  use at each start were PID 1's own image (one root and its tables, stack, TLS, program and
  heap pages).

A suite whose runner stops starting or finishing cases for 90 seconds (below the launchers'
120-second stall watchdog, above the 25-second case allowance plus its kill and sweep) is
ended by the runner's own watchdog, SIGALRM from ITIMER_REAL in PID 1: it prints STALLED
with the cases reported so far and hands off to the next suite from the signal handler,
using system calls only. Case processes start with SIGALRM back at its default action, and a
SIGALRM that arrives before the watchdog's time (a case may signal PID 1) is not the
watchdog. If the kernel itself stops, no code in the boot can move to the next suite: the
launcher's stall watchdog ends the boot. Unreached suites are NOT-RUN in that boot's
record and are requested again in the next boot.

Each suite has a DONE deadline (`--gate-timeout` on ARM64 QEMU, Parallels
and VMware; 420 s on x86-metal), reset at suite boundaries, never by case progress.
The independent 120 s inactivity watchdog can stop a boot earlier. Metal's saved
attempt ceiling is fixed at power-on and includes the requested suites' deadlines.
The sequence is finished at `SUITE_SEQUENCE DONE`; the last suite keeps its final panel. `scripts/suite-sequence.py score LIST SERIAL [--disk IMAGE]` then scores each
suite from its own part of the serial (from where it begins to where the next begins, so a
later kernel panic fails only the suite it happened in) and prints one line per suite:

| Status | Meaning |
|---|---|
| PASS / FAIL | `scripts/suite-verdict.py`'s verdict for the suite; the last suite's disk checks too |
| STALLED | The runner's watchdog, or the end of the boot, stopped it; the cases it reported are kept |
| NOT-RUN | It did not print START: an earlier suite stopped the boot, or its binary could not start |
| NOT-ISOLATED | Its RESET named changed files it could not restore or a TCP connection still open; reported log appends are running state; its own verdict follows |

The boot passes when each suite passes. The ARM64 QEMU, Parallels and VMware launchers print
the table's lines after the boot, even one stopped part way; x86-metal writes them to the
boot record's `suite-verdict.txt` and names the suites in `run.json` (`suites`; `suite` only
for a boot of one). `scripts/vigil-record.sh` passes a Mac boot's ordered list to Vigil,
which records the boot and its per-suite results over that boot's serial. The retired x86 QEMU
gate runs one suite per boot.

### Desktop suites in a sequence

Design review check for [#2877](https://github.com/ryanbreen/breenix/issues/2877):
trace the following orderings through entry, baseline preparation, runner completion
or stall, service and mount teardown, and the next exec. These are acceptance
requirements for the implementation, not a claim of sequence support in this revision.

| Ordering | Required ownership and evidence |
|---|---|
| `gui-apps,time,files-io` | The kernel starts init as PID 1; init records the baseline before services; the GUI runner is a member; init hands off to time as PID 1. |
| `time,gui-apps,files-io` | Time's PID 1 execs init; init resets against the original baseline before services; the GUI runner is a member; init hands off to files-io as PID 1. |

For both traces, require one `SUITE_SEQUENCE READY gui-apps` from init after teardown,
the existing memory and global-sweep contracts, and a stall path that cannot exec a
suite from the child. Check the decisions for clock, network and mounts separately
from RESET's file comparison. The implementation's deterministic checks must force
both orderings, including a stalled member and a live SMB mount, before hardware
acceptance. Keep files-io last and its disk checks intact.

**Entry and baseline ownership.** PID 1 init owns the gui-apps sequence entry in
both orderings. When gui-apps is later in the list, `suite_sequence::hand_off`
must exec `/sbin/init sequence gui-apps`, forwarding the host-key selection, instead
of execing `/sbin/suite-gui-apps` directly. When gui-apps is first, the kernel boots
`/sbin/init` as PID 1 and init enters the same sequence lifecycle. The kernel's
existing gui-apps selection and argv construction are in `kernel/src/main.rs`
(`read_x86_production_init` and `launch_x86_production_init`); this must remain an init launch.
The sequence mode must validate its id and membership before starting services.

Init calls the owner's sequence preparation before any service or boot-check
helper starts: record the baseline at index 0, or RESET against that original
baseline at a later index, including TCP drain, memory and FRAMES records.
Do not replace the baseline with a snapshot of the running desktop. Cold-boot
filesystem preparation belongs before the first baseline. A mid-sequence
`init sequence` skips `etc_reconcile::prepare`, including its `/tmp` and `/run`
cleanup, and does not repeat boot-only reconciliation and boot scripts. Required
service runtime records are created after RESET; an existing boot identity is not
replaced. A path changed by service startup is still subject to the next RESET's
comparison, rather than being silently adopted into the baseline.

**Runner membership.** Init starts the normal daemon supervisor and waits for
the existing shares and initial-clock barriers, then spawns the GUI runner as a
sequence member. The member does not call `sequence::prepare`, reset files,
emit READY, call `sequence::finish`, or exec another suite. It keeps its scoped
subreaper, descendant cleanup, case deadlines, memory checks and final panel,
reports its result and exits. Init remains the sole reaper of the runner while
supervising services. Later suites are execed by PID 1, so their full memory
recording, global sweep and PID-1-only stall handler remain applicable.

<!-- claim-lint:ok: #2877's proposed watchdog ownership contract; suite_sequence.rs currently restricts on_alarm to PID 1. -->
Membership needs a stall action distinct from the current PID-1-only `on_alarm`:
the member's watchdog reports `STALLED` with its case count and exits nonzero.
It must not return silently because it is not PID 1, or call `hand_off`. Only case
progress advances the stall deadline; supervisor ticks are not progress. Separate
the owner's baseline/reset preparation from arming a case-progress alarm: while
the member runs, its watchdog owns that deadline and init must not run a competing
case timer. Init retains the bounded service startup and teardown checks in its
normal supervisor loop; a timeout there is a failure, never permission to exec
past live services or mounts. Ordinary PID 1 suites retain their `on_alarm`
hand-off path. Keep the existing stall and teardown limits, and retain a failure
if cleanup cannot finish within them.

**Quiescence and hand-off.** A completed, failed or stalled runner enters the
same init-owned transition: stop service consumers in dependency order without
restarts; unmount the shares while their SMB daemons can still service detach;
then drain and reap the remaining daemons and service output, keeping the logger
until its producers stop. A `shares` service in `done` state is not evidence of
unmount: `/sbin/mount -a` exits after starting independent `smbfsd` processes.
Init owns the mount inventory and the detach results, not the GUI member.

Use the supervisor's ordered stop/drain machinery (`init_services.rs`,
`shutdown_tick`), with a quiesce completion result for sequence mode instead of
its final reboot/poweroff syscall. Do not call `poweroff()` to advance a sequence.
Services must be stopped and desktop shares unmounted before PID 1's global
sweep and hand-off. Refused or incomplete teardown is an explicit sequence failure
and prevents hand-off; it cannot be converted to success by killing a daemon and
leaving its mount behind. After quiescence init emits exactly one
`SUITE_SEQUENCE READY gui-apps`, then invokes the owner's hand-off: global kill
and reap, descriptor/signal/timer cleanup and exec of the next suite as PID 1.
The member emits no READY. A failed or stalled result remains failed or stalled
even when init can clean up and advance.

**Machine state outside RESET.** The file comparison is not a machine rollback.
These decisions are part of desktop sequence isolation:

| State init leaves | Decision |
|---|---|
| Realtime clock step, slew and RTC update | Keep the synchronized clock as boot-wide state; do not step it back. Wait for a successful post-step `ntp-state` synchronization before starting cases (`ntp-stepped` alone precedes the syscall). Stop NTP during teardown so no live service adjusts time in the next suite. RESET does not restore the clock or RTC, and file cleanup does not undo a step. |
| Network configuration and connections | Keep boot-wide link, address, routes and resolver configuration. Stop service clients and close their sockets; retain the existing TCP drain and its NOT-ISOLATED verdict for leftover connections. RESET does not undo network configuration, UDP traffic or remote peer state. Configuration files still undergo the ordinary baseline comparison. |
| SMB/UFS mounts and remote share contents | Snapshot the pre-service mount inventory and track mounts created by this desktop entry. Detach those mounts and verify the inventory is back before the sweep. Preserve the boot's static mounts; an unexpected dynamic mount or a refused detach fails isolation and prevents the filesystem walk or hand-off. Neither baseline recording nor RESET may traverse a live SMB/UFS tree, or hide it by adding a skipped subtree. The baseline owns the underlying local mount-point directories, not remote files; application fixtures own cleanup of their remote files. |

The source boundaries for these decisions are `suite_sequence.rs` (`prepare`,
`on_alarm`, `hand_off`, `walk`, `reset`), `suite.rs` (sequence participation and
scoped runner completion), and `init.rs` (boot preparation and
`run_desktop_suite`). The clock barrier is in `run_desktop_suite`; the step and
RTC writes are in `userspace/programs/src/ntp_client.rs`. This design does not
claim RESET already handles those machine states.

<!-- claim-lint:ok: #2877 specifies future acceptance; `all` is the resolver flag in scripts/suite-sequence.py, not a completed test result. -->
**Ordering and admission.** Give gui-apps no `sequence` placement constraint:
it needs neither `first` nor `last`. Keep files-io last, with its five post-boot
`/tmp` disk checks; neither a later RESET nor another init cleanup may follow it.
`scripts/suite-sequence.py` scores disk checks only for the last suite, so moving
files-io earlier would also lose scoring. Leave gui-apps' aggregate marker and
`test_metal_all_excludes_gui_apps_under_construction` in place during design and
implementation. Remove the marker and update that guard together only when the
PID 1 ownership repair lands. Acceptance is one final-head `all` sequence including
gui-apps, after deterministic reproduction of both orderings; this design-only
unit runs no boot.

## The panel

As cases run, the suite draws libgfx's diagnostics panel in its scored form on the
framebuffer: the title, the overall score (passed of total, a percentage and a bar), one
progress bar per category and each case marked pending, running, pass, fail or skip. A
category with more cases than fit shows a window of them that follows the run (the running
case, then failures, then its neighbours) and a row counting the rest. The suite takes the
display back before every update, so a case that took it cannot leave the panel stale.
When every case has run it prints the DONE line, leaves the final panel up and idles; it
never exits. On x86-64 the production kernel gives the display owner the bootloader's
framebuffer (and stops drawing its own log there), so the panel uses that framebuffer.

## Files & I/O

`files-io` has 219 syscall and descriptor cases. Stream stdio cases are deferred until
there is a musl-built helper; libbreenix-libc supplies Rust's runtime ABI and has no
stdio implementation. Synchronization cases call the kernel's fsync/fdatasync ABI,
so an unimplemented syscall fails with ENOSYS rather than passing a libc stub.
The sync category runs before mmap: the raw-disk mapping holders must not
be written back by a later global sync, which could hide an fsync/fdatasync defect.
The poll-select category covers regular files, pipes and FIFOs; sockets belong to
the networking effort. Blocking helpers observe the caller parked through procfs
before publishing data or sending a signal. Filesystem statistics exercise the
kernel statfs/fstatfs ABI that supplies statvfs/fstatvfs.

The suite uses the runner's default 10-second case deadline, including helper children;
there is no shorter fork/exec deadline. This is a hang limit, not a performance target.
A timeout reports a failure to finish, not the result of a POSIX assertion. Allow 1800
seconds on x86 for 219 cases, their kill/reap allowance, boot and panel overhead:

```bash
BREENIX_BOOT_SUITE=files-io BREENIX_GATE_TIMEOUT=1800 docker/qemu/run-x86-gate.sh 1
# From tools/breenix-runs (also captures the final panel through QMP):
swift run breenix-runs run x86 --boots 1 --suite files-io --gate-timeout 1800 --sha <pushed-sha>
```

Suite helpers are ordinary userspace binaries named with the `_test` suffix, built via
`STD_BINARIES` and installed in `/usr/libexec/breenix`. Image creation installs them for default
and suite boots, so changing boot mode does not require a second userspace image; default boot does not execute them. Files & I/O uses
`/usr/libexec/breenix/files-io-exec_test` for descriptor lifetime across exec. Helpers
must return their result to the case and must not print suite serial records.

## Directories & links

`directories` measures the directories effort in `docs/efforts/path.json`. Its
106 cases cover eight categories, one per suite milestone: `mkdir-rmdir`,
`readdir`, `links`, `symlinks`, `rename`, `cwd`, `permissions` and `timestamps`.
The boot-path `userspace-fs` and system-interface milestones are separate measures.

Each case creates its own PID-specific tree on the writable root filesystem and
uses the shared runner's default 10-second deadline. Unsupported operations fail;
there are no skips. Reads reopen filesystem paths, and metadata assertions issue
fresh stat calls. Permission cases clear supplementary groups and drop real UID/GID before checking access bits.
Directory streams are thin unbuffered getdents64/lseek adapters: replay goes back
to the kernel, without a cached entry list. No lexical ordering is assumed.
Cookies are acquired and replayed within the same rewind epoch; POSIX leaves
reusing a pre-rewind telldir cookie unspecified. Timestamp assertions allow ext2's
whole-second resolution. Baseline failures measure kernel gaps and are expected. Linux ABI/policy and ext2
link-count cases are named explicitly; they are implementation checks.

```bash
scripts/boot-interactive.sh --mode suite --suite directories
./run.sh --parallels --suite directories
./run.sh --vmware --suite directories
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode full --boots 1 --suite directories --gate-timeout 1800 --sha <pushed-sha>
```

## Processes

`processes` measures the processes effort in `docs/efforts/path.json`: one category per
suite milestone, `fork`, `exec`, `wait`, `groups-sessions`, `credentials`, `limits` and
`scheduling`. The `wait` category begins with the twelve cases of the former `waitpid`
suite, moved unchanged (same iterations, checks and limits); that suite is retired.

Cases call the kernel by its Linux numbers and assert on the raw return, so an
unimplemented call fails with ENOSYS. On x86-64 they use the SYSCALL instruction, for those
calls and for the handlers' rt_sigreturn, so the cases run the kernel's SYSCALL entry and
return path. Library-level interfaces are made as a C library makes them: getrlimit and setrlimit through prlimit64, nice through
getpriority/setpriority, getpgrp as getpgid(0), and fork as clone(SIGCHLD) on ARM64.
Each case uses the runner's default 10-second deadline. Every wait on another process
inside a case is bounded at 3 seconds (6 for an exec) and stops 1.5 seconds before the
deadline, so a failing case still cleans up and reports its own reason. Every process a
case starts is killed when the case ends, and the runner kills and reaps any that remain
before the next case. Cases that need another user switch to a user ID of their own after
starting; the suite itself runs as root.

Where POSIX leaves a value to the system, cases read it rather than assume Linux's: ARG_MAX
is what a C library's `sysconf(_SC_ARG_MAX)` reports on this ABI, getgroups may list the
groups in any order and may include the effective group ID, and an orphan's new parent need
only be a live system process. The three `exec/script*` cases measure `#!` interpreter
scripts, an extension every Unix system provides but POSIX execve does not require (it may
fail with ENOEXEC); their titles say so.

The exec cases run `/usr/libexec/breenix/processes-exec_test`, which reports its argv,
environment and the process state exec kept (IDs, process group, signal dispositions,
mask, pending set, descriptors, limits, nice value, working directory, umask, alarm)
on a descriptor named on its command line. Set-ID cases run a copy of it chowned and
chmodded in a per-case directory under `/tmp`.

```bash
scripts/boot-interactive.sh --mode suite --suite processes
./run.sh --parallels --suite processes
./run.sh --vmware --suite processes
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode suite --boots 1 --suite processes --gate-timeout 1800 --sha <pushed-sha>
```

## Signals

`signals` measures the signals effort in `docs/efforts/path.json`: one category per suite
milestone, `dispositions`, `masks`, `handlers`, `waits`, `altstack`, `realtime` and
`job-control`. Interval timers and alarm are in `waits`; kill's targets and permission
rules and the signal state fork and exec keep are in `dispositions` and `masks`.

Cases call the kernel by its Linux numbers and assert on the raw return, so an
unimplemented call fails with ENOSYS. On x86-64 they use the SYSCALL instruction, for those
calls and for the handlers' rt_sigreturn, so the cases run the kernel's SYSCALL entry and
return path. Library-level interfaces are made as a C library makes them: sigqueue through rt_sigqueueinfo, sigwaitinfo and sigtimedwait through
rt_sigtimedwait, pthread_kill through tgkill, raise as kill(getpid()), and on ARM64 pause
through ppoll and alarm through setitimer. Handlers are installed with the
`struct sigaction` libbreenix passes to rt_sigaction; `dispositions/sigaction-layout`
checks that call against the Linux ABI's layout (handler, flags, restorer, mask) on its own,
so a layout mismatch fails that case rather than every handler case. Realtime signals are
the kernel's 32 to 64, before a C library reserves any for itself. Where POSIX leaves a
behaviour to the implementation, the case title begins `Linux policy:` and the case measures
what Linux does: a standard signal sent repeatedly while blocked is delivered once
(`masks/not-queued`), and a realtime signal sent by kill is queued (`realtime/kill-queued`).
The queuing POSIX requires, for sigqueue to a signal with SA_SIGINFO set, is measured on its
own (`realtime/queued`, `fifo`, `sigwaitinfo`). `realtime/eagain` sets the queue limit
through Linux's RLIMIT_SIGPENDING.

Each case uses the runner's default 10-second deadline. Waits on other processes are
bounded at 3 seconds (6 for an exec) and stop 1.5 seconds before the deadline; a wait for a
signal that may never come (sigsuspend, pause, sigwaitinfo) is ended by a watchdog child
sending SIGHUP after 3 to 6 seconds, and the case fails when that signal is what ended the
wait, so a lost signal is reported as such. Children that must be blocked before they are
signalled are observed through `/proc/<pid>/status`.

The two register cases hold known values in registers with inline asm and check them in a
loop with no system call in it: the general registers, and all 128 bits of v0-v31 or
xmm0-xmm15. The asm raises a flag once the values are loaded and lowers it before they are
released, and a case needs ten handlers to have run while the flag was up, within five
seconds. The handler overwrites the registers. The x86-64 userspace target is built without
SSE, so compiled code there never uses the xmm registers.
Permission cases switch to user IDs 4242 and 4343 in children; the suite itself runs as
root. Two cases need two processors (`handlers/spinning-target` and
`job-control/stop-threads`). They read the count from /proc/cpuinfo, fail when it cannot be
read, and emit a suite-rejecting SKIP below two (#1615). Before measuring, each shows
that its two workers run on different processors at once: a thousand handoffs through shared memory, which two that
take turns on one processor cannot make in the time allowed. None assumes more than two.

The exec cases run `/usr/libexec/breenix/signals-exec_test`, which reports the mask,
pending set, ignored and caught signals and alternate stack exec kept on a descriptor named
on its command line, or says there that it runs and then unblocks a signal.

```bash
scripts/boot-interactive.sh --mode suite --suite signals
./run.sh --parallels --suite signals
./run.sh --vmware --suite signals
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode full --boots 1 --suite signals --gate-timeout 420 --sha <pushed-sha>
```

## Time & timers

`time` measures the time effort in `docs/efforts/path.json`: one category per suite
milestone, `clocks`, `sleep`, `timers` and `itimers`. The system-interface milestone is a
separate measure.

Cases call the kernel by its Linux numbers and assert on the raw return, so an
unimplemented call fails with ENOSYS. On x86-64 they use the SYSCALL instruction. Library-level interfaces are made as a C library makes them: time() as
the time call on x86-64 and from CLOCK_REALTIME on ARM64, which has no time call, and alarm
through setitimer on ARM64. Signals from timers are taken with sigtimedwait while blocked,
or counted by a handler; the timers' sigevent and the siginfo they deliver use the Linux
ABI's layout. Calls that return 0 when they succeed must return exactly 0.

Every sleep and timer is checked on both sides: it may never end early, and it may end late
by at most two timer ticks and 20 ms. The tick differs per architecture: x86-64 ticks at
200 Hz (5 ms) and ARM64 at 1000 Hz (1 ms), so the bound is 30 ms on x86-64 and 22 ms on
ARM64. `sleep/nanosleep-short` holds the median of twenty 1 ms sleeps to one tick and 1 ms,
and `clocks/coarse-tick` checks that CLOCK_MONOTONIC_COARSE reports and advances in steps
of the tick. Rates are measured over 2 to 3 seconds: CLOCK_REALTIME against
CLOCK_MONOTONIC (100 ppm), CLOCK_MONOTONIC against the processor's own counter (1000 ppm;
ARM64's CNTVCT_EL0 at CNTFRQ_EL0, x86-64's TSC calibrated against bounded RTC edges) and CLOCK_REALTIME against the RTC read
through Linux's `/dev/rtc0` RTC_RD_TIME (2000 ppm). CPU-time clocks and timers are
checked to stand still while the caller sleeps and to advance while it computes. A CPU-time
timer is timed in the CPU time it counts, measured across the computing: a POSIX CPU-time
timer by its own clock, ITIMER_VIRTUAL by getrusage's user time and ITIMER_PROF by its user
and system time. It must fire once that CPU time has grown by what getitimer or
timer_gettime said was left when the computing began, and late by at most two ticks and
20 ms of it; the sleep before it makes system calls that ITIMER_PROF and the process
CPU-time clock rightly count, and ITIMER_VIRTUAL, which counts only user mode, may lose no
more than two ticks and 2 ms to that sleep. While the thread CPU-time timer runs, a second
thread computes, so a timer that counted the process's time would fire too soon.
`itimers/virtual-interval` counts expiries of a 20 ms ITIMER_VIRTUAL against the user CPU
time getrusage measured: never more than one per 20 ms of it, and no fewer than the time
less two ticks and 20 ms allows.

Periodic timers are checked expiry by expiry: the k-th must come no earlier than k periods
after arming and late by at most two ticks and 20 ms, and the case reports each expiry's
time as a PULSES record. An interrupted sleep must end once the interrupting signal is sent,
by a child at a set CLOCK_MONOTONIC time, and late by at most the same bound, with the
handler run once. An alarm's death is timed from when the dying process armed it, which it
reports down a pipe. `itimers/alarm-replace` watches past the replaced alarm's deadline.

Cases that set CLOCK_REALTIME put it back before they end, advanced by the time that
passed. `clocks/settime-eperm` sets it as user 4242 in a child. `clocks/monotonic-cpus`
needs two processors: it reads the count from /proc/cpuinfo, emits a suite-rejecting
SKIP below two (#1615), and first shows the two threads run at once with a thousand handoffs before comparing their
readings. It assumes no more than two.

Where POSIX leaves a behaviour to the implementation, the case title begins
`Linux policy:` and measures what Linux does: `clocks/monotonic-fine`, `clocks/efault`,
`clocks/coarse-tick`, `sleep/nanosleep-efault`, `sleep/nanosleep-sa-restart` (nanosleep is
never restarted), `itimers/alarm-shares-real` and `itimers/exec-cpu` (exec keeps the CPU
interval timers). `clocks/rate-rtc` reads the RTC through Linux's ABI and its title says so.
POSIX itself requires what the fork and exec cases check: fork clears the child's alarm
and interval timers and gives it none of the parent's timers, exec keeps the time left
until an alarm, and exec deletes the caller's timers.

Each case uses the runner's default 10-second deadline. Waits on other processes are
bounded at 3 seconds (6 for an exec) and stop 1.5 seconds before the deadline. Children
that must be asleep before they are stopped or before the clock is set are observed through
`/proc/<pid>/status`.

The exec cases run `/usr/libexec/breenix/time-exec_test`, which reports the interval
timers exec kept and whether a timer ID still names a timer, on a descriptor named on its
command line, and can then stay alive a given time.

Each case reports what it asserts on as VALUE records (how late a sleep or timer ended,
drift in ppm, overruns, CPU time) and each wait of 100 ms or more as a WAIT record naming
the VALUE that ends it.

`clocks/counter-cpus` reads the processor's counter from user mode on every online
processor: one thread per processor in /proc/cpuinfo pins itself there with
sched_setaffinity, reads the counter twice, and checks with getcpu before and after that it
ran on that processor. The two ARM64 trap cases check the counter access user mode is
denied: reading CNTPCT_EL0, CNTV_CTL_EL0 or CNTP_CTL_EL0 kills a process with SIGILL, and a
SIGILL handler sees each trapped read with ILL_ILLOPC at the instruction's address, steps
past it through the ucontext's pc and resumes, while CNTVCT_EL0 and CNTFRQ_EL0 read without
a trap. On x86-64 they check that privileged RDMSR timer reads deliver SIGSEGV/SI_KERNEL,
while RDTSC remains available in user mode. `clocks/monotonic-steady` stops its 100000 reads when its time is nearly up and
fails saying how long each read took, rather than being killed.

```bash
scripts/boot-interactive.sh --mode suite --suite time
./run.sh --parallels --suite time
./run.sh --vmware --suite time
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode full --boots 1 --suite time --gate-timeout 420 --sha <pushed-sha>
```

## Memory

`memory` measures the memory effort in `docs/efforts/path.json`: one category per suite
milestone, `anonymous`, `protection`, `shared`, `brk` and `locking`. The system-interface
milestone is a separate measure.

Cases call the kernel by its Linux numbers and assert on the raw return, so an
unimplemented call fails with ENOSYS. On x86-64 they use the SYSCALL instruction.
Library-level interfaces are made as a C library makes them: sbrk from brk (it fails when
brk leaves the break below the one asked for), posix_madvise through madvise with the
POSIX advice values, and setrlimit through prlimit64. brk and sbrk left POSIX in Issue 6;
the `brk` cases measure what SUSv2 specified for them, including that memory the break
grows over reads as zero. SUSv2 leaves the contents of memory given back and regrown
unspecified, so `brk/regrow-zero` is a Linux policy case.

Faults are taken in the case's own process. A SA_SIGINFO handler records the signal,
si_code and si_addr of each SIGSEGV, SIGBUS and SIGILL in the faulting thread's own record,
and resumes only from three probes at known addresses: a one-byte load, a one-byte store and
a call, each returning a value that says it faulted. A fault anywhere else restores the
default action and kills the case. Every expected fault is checked for its signal, si_code
and si_addr; a SIGBUS past the end of a file may carry BUS_ADRERR or BUS_OBJERR.
`protection/handler-retry` instead has the handler make the page of the byte being written
writable and return, as a garbage collector's write barrier does, and counts the faults; a
fault that is not SEGV_ACCERR at that byte fails the case. The exec cases call into the
mapping and expect SEGV_ACCERR at the call's target. They take their code from a file mapping, so no user-mode cache
maintenance is involved, except `protection/exec-jit`, which writes the code itself and
makes it coherent as a C library's `__clear_cache` does (on ARM64, DC CVAU and IC IVAU from
user mode, which Linux allows).

Children report to the case through pipes and exit codes, never through the memory under
test, and every wait on one is bounded at 3 seconds and stops 1.5 seconds before the
deadline. Files live under `/tmp`, named after the case's process ID, and are removed when
the case ends.

Two cases need two processors (`anonymous/unmap-cpus` and `protection/tlb-cpus`). They read
the count from /proc/cpuinfo, fail when it cannot be read, emit a suite-rejecting SKIP
below two (#1615) and start one worker thread per processor beyond the first, at most three; none assumes four. The case's
thread pins itself to processor 0 and worker i to processor i + 1 with sched_setaffinity,
and each confirms with getcpu that it runs there. Before measuring, the case and all its
workers make a thousand rounds of handoffs within 750 ms, each worker checking its processor
at every handoff: threads taking turns on one processor hand off at most once per 1 ms
timer tick, so they would need at least 1000 ms. Then, for 50 rounds, the workers read (or write) a page in a loop while the case
unmaps it (or makes it read-only). Each worker has accessed the page at least 100 times
that round before the call, so its processor has the translation in use; an access begun
after the call returned must fault with SEGV_MAPERR (or SEGV_ACCERR) at the byte touched,
one that succeeds is counted as stale, and any other fault fails the case.

Where POSIX leaves a behaviour to the implementation, the case title begins `Linux policy:`
and measures what Linux does: the rest of a mapping's last page is usable
(`anonymous/partial-page`), a free hint is used exactly (`anonymous/hint-free`), memory is
committed only when touched (`anonymous/sparse`), PROT_EXEC is required to run code
(`protection/exec-denied`), touching a mapping past a truncated end raises SIGBUS
(`shared/eof-truncated`), a pipe cannot be mapped (`shared/pipe-enodev`), regrown break
memory reads as zero (`brk/regrow-zero`), a 1 TiB break increase is refused (`brk/huge`),
RLIMIT_DATA also limits private writable mappings (`brk/rlimit-data-mmap`), mlock rounds an
unaligned address to its page and refuses an unprivileged caller past RLIMIT_MEMLOCK (EPERM
at 0, ENOMEM above it), msync of an anonymous mapping succeeds, and posix_madvise refuses
an unaligned address. Cases titled
`Linux ABI:` measure interfaces POSIX does not define: MAP_FIXED_NOREPLACE, unknown
mprotect bits, brk returning the exact break, MADV_DONTNEED, mincore and user-mode cache
maintenance on ARM64.

Resident pages are read from VmRSS in `/proc/<pid>/status`, locked memory from VmLck there,
and free memory from MemFree in `/proc/meminfo`, all as Linux reports them. A mapping's own
resident pages are measured as the drop in VmRSS across munmap of just that mapping, which
holds whether the kernel maps pages when they are touched or at once. `shared/file-msync-read`
shows that MS_SYNC wrote the stores by the disk blocks of a sparse file: fstat's st_blocks
counts blocks on disk, while read() returns cached pages before any sync; it emits a suite-rejecting SKIP if the
stores alone gave the file its blocks (#1614). Each case reports what it asserts on as VALUE records: bytes mapped,
resident pages, fault counts, stale accesses, the time a first touch or a copy-on-write
fault takes per page, and the longest munmap or mprotect while other processors used the
page.

```bash
scripts/boot-interactive.sh --mode suite --suite memory
./run.sh --parallels --suite memory
./run.sh --vmware --suite memory
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode full --boots 1 --suite memory --gate-timeout 420 --sha <pushed-sha>
```

## Threads

`threads` measures the threads effort in `docs/efforts/path.json`: one category per suite
milestone, `lifecycle`, `mutex`, `cond`, `rwlock-barrier`, `tls`, `signals` and
`scheduling`. The system-interface milestone is a separate measure.

Threads are measured through the interface a portable C program uses: cases call Breenix's
own C library, `libs/libbreenix-libc`, for every pthread, sched and signal function they
test, not Rust's std::thread. A function the library does not define fails each case that
needs it with `the C library has no <name>`: `userspace/programs/build.rs` reads libc.a's
symbol index and sets `libc_has = "<name>"` for the thread, sched and signal functions it
has, and the suite calls the library's function under that cfg. Cases titled `Linux ABI:`
call the kernel underneath by its Linux numbers (futex, tgkill, rt_sigprocmask,
sched_setscheduler), so a gap in the kernel is told apart from one in the library. The
suite uses raw system calls otherwise only to arrange a case: installing handlers, reading
the clocks and pending sets, pinning threads and setting the clock.

Each case runs its threads in a process of its own below the case's (a trial), which puts
its result on a shared page; the case waits for it with a bound and kills the trial when it
ends. A thread that never returns from a lock or a wait therefore fails the case with the
step it was in, rather than running the case out of time. The case kills and reaps the
trial before it reads the trial's result. Cases whose process must die (a stack
overflow, exit from a thread, a signal's default action) start it the same way and read its
wait status. Every wait is bounded and stops 1.5 seconds before the case's 10-second
deadline.

`lifecycle/exit-tid-word` checks that the threads of a killed process write nothing into
memory after the process is reaped. In each of up to 12 rounds a process makes two threads,
each with its exit-cleared thread-ID word (CLONE_CHILD_CLEARTID, which pthread_join waits on)
in a page of its own, waits until both have started and ends its main thread with exit_group;
50 ms later the case kills and reaps it, maps 32 fresh pages at once, fills them with a
pattern, waits 50 ms and checks every byte. It stops at the first round in which a byte
changed.

Timed waits (pthread_mutex_timedlock, pthread_cond_timedwait, the rwlock timed locks and
FUTEX_WAIT) are checked as the time suite checks sleeps: never before the deadline and late
by at most two timer ticks and 20 ms. A thread blocked on a lock, a condition or a barrier
must come back within 100 ms of its release; that is a liveness bound, not a performance
target. Cases that set CLOCK_REALTIME put it back before they end.

The cases titled `-cpus` need two processors. They read the count from /proc/cpuinfo, fail
when it cannot be read, emit a suite-rejecting SKIP below two (#1615) and start one
thread per processor, at most four; none assumes four. Each thread pins itself to its own processor with sched_setaffinity and the
threads make a thousand rendezvous within 750 ms before they measure, which threads taking
turns on one processor cannot do. The scheduling cases that compare SCHED_FIFO threads pin
both to processor 0; `mutex/prio-inherit` also needs two processors, so its threads can take
their priorities on processor 1 before they move to processor 0.

Where POSIX leaves a behaviour to the implementation, the case title begins `Linux policy:`
and measures what Linux does: pthread_join of the caller returns EDEADLK and of a detached
thread EINVAL (current POSIX makes both undefined behaviour), detached threads that ended give back their
memory, a thread gets the stack size it asked for and no more (POSIX makes it a minimum), so
`lifecycle/guard-overflow` faults within the stack and guard it asked for, a thread started
normally is SCHED_OTHER with priority 0, a new attribute object is
PTHREAD_INHERIT_SCHED, an unprivileged pthread_setschedparam to SCHED_FIFO with RLIMIT_RTPRIO
at 0 returns EPERM,
and sched_yield hands one processor between two SCHED_OTHER threads. The zero-filled
PTHREAD_MUTEX_INITIALIZER and PTHREAD_COND_INITIALIZER are the Linux ABI's, and so is the
thread pointer `tls/thread-pointer` checks (TPIDR_EL0 on ARM64, the FS base on x86-64), which
compiler TLS is built on. POSIX leaves the
order of destructor calls unspecified, so the destructor cases check rounds and counts, not
the order of keys. Priority inheritance is an option: `mutex/prio-inherit` emits a suite-rejecting SKIP when
sysconf(_SC_THREAD_PRIO_INHERIT) says it is not offered (#1616). Robust mutexes are in the base
standard and are not skipped.

Each case reports what it asserts on as VALUE records: how late a timed wait ended, how
soon a woken thread came back, contention and increment counts, barrier cycles, items
through a queue, destructor calls and the time handoffs took; and each timed wait of 100 ms
or more as a WAIT record naming the VALUE that ends it.

```bash
scripts/boot-interactive.sh --mode suite --suite threads
./run.sh --parallels --suite threads
./run.sh --vmware --suite threads
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode full --boots 1 --suite threads --gate-timeout 420 --sha <pushed-sha>
```

## IPC

`ipc` measures the IPC effort in `docs/efforts/path.json`: one category per suite
milestone, `fifos`, `mq`, `semaphores`, `shm` and `sysv`. The system-interface milestone is
a separate measure.

IPC is measured through the interface a portable C program uses. A function Breenix's own
C library, `libs/libbreenix-libc`, defines is called there: `userspace/programs/build.rs`
reads libc.a's symbol index and sets `libc_has = "<name>"` for the IPC functions it has. A
function the library lacks that Linux implements as a system call is made by its Linux
number, as a C library makes it: mkfifo through mknodat, mq_open and mq_unlink without the
name's leading slash, mq_send and mq_receive through mq_timedsend and mq_timedreceive with no
deadline, mq_getattr and mq_setattr through mq_getsetattr, mq_close through close, and msgget,
msgsnd, msgrcv, msgctl, semget, semop, semtimedop, semctl, shmget, shmat, shmdt and shmctl
directly, so a kernel that lacks one fails the case with ENOSYS. A function a C library
builds from other calls (sem_init and the other sem_* functions, shm_open, shm_unlink and
ftok) fails each case that needs it with `the C library has no <name>` while the library
lacks it. The suite uses raw system calls otherwise only to arrange a case: forking and
reaping, signals, clocks, switching user and pinning to a processor. System V structures
use the Linux ABI's 64-bit layouts (ipc64_perm, msqid64_ds, semid64_ds, shmid64_ds).

Each case uses the runner's default 10-second deadline. Processes a case starts report
through a shared page and their exit status. Every wait on one is bounded and stops 1.5
seconds before the deadline: most are bounded at 3 seconds, the poll and select wake cases at
4, the FIFO transfer and atomic-writes reads and `contention-cpus` at 6, and `mutex-cpus` at
8. A process that must be blocked before it is
released (in an open, a read, a write, a poll or select, mq_send or mq_receive, sem_wait,
msgrcv or semop) is observed through `/proc/<pid>/status`, and must come back within 100 ms
of its release; that is a liveness bound, not a performance target. Timed waits
(mq_timedsend, mq_timedreceive, sem_timedwait, semtimedop) are checked as the time suite
checks sleeps: never before the deadline and late by at most two timer ticks and 20 ms.
Every FIFO, queue, semaphore, object and System V identifier a case makes is named after
the case's process ID and removed when the case ends, by the process that made it; the case
then looks it up, and fails if it is still there. Each one is also written to
`/tmp/ipc-made` as it is made: a case the runner kills runs no destructors, so the next case
removes everything that file lists before it starts.
Permission cases make their objects as root and switch to user 4242 in a child.

FIFO atomicity is checked at 512 bytes, the POSIX minimum of PIPE_BUF, so it holds on any
conforming system. In `fifos/atomic-writes` four writers open the FIFO and wait at a release
gate; each then writes as many records as fill the FIFO, and the reader drains it only once
at least two writers are seen blocked on the full FIFO. `fifos/write-eagain-full` fills the FIFO with 512-byte writes and then
single bytes, and checks that a refused 512-byte O_NONBLOCK write left nothing behind.
`mq/prio-max` sends at priority 31 (the POSIX minimum of MQ_PRIO_MAX is 32) and then needs
sysconf(_SC_MQ_PRIO_MAX); the SEM_VALUE_MAX cases need sysconf(_SC_SEM_VALUE_MAX).
`mq/notify-*` take the notification signal with sigtimedwait while it is blocked and check
its si_code (SI_MESGQ) and si_value. `sysv/semctl-erange` sets a value of 65536, more than
the unsigned short a semaphore value is. `sysv/semtimedop` is titled `Linux ABI:`: Linux
fails a semtimedop whose timeout passes with EAGAIN. `sysv/ftok` checks that different ids
give different keys as a policy: POSIX says only that they should. `sysv/shmdt` and
`sysv/shm-rdonly` store in a child that has a SA_SIGINFO SIGSEGV handler installed only once
its setup has finished, and pass only when that store faults with si_addr the address
stored to.

The two cases titled `-cpus` (`semaphores/contention-cpus` and `semaphores/mutex-cpus`) need
two processors. They read the count from /proc/cpuinfo, fail when it cannot be read,
emit a suite-rejecting SKIP below two (#1615) and start one process per processor,
at most four; none assumes four. Each pins
itself to its own processor with sched_setaffinity, checks with getcpu that it runs there,
and the processes make a thousand rounds of a spinning barrier within 750 ms before they
measure, which processes taking turns on one processor cannot do. `contention-cpus` has half
of them post 20000 times each on one process-shared semaphore while the rest wait for every
post. The producers start only once every consumer is seen blocked in sem_wait, and never
have more than SEM_VALUE_MAX posts outstanding (32767, or a smaller limit sysconf reports);
a waiter still blocked once the posts are made fails the case as a lost wakeup.
`mutex-cpus` has each make 5000 unsynchronized increments of a shared word inside a
semaphore of value 1, and fails if any is lost.

Each case reports what it asserts on as VALUE records: queue depths, message and record
counts, FIFO capacity, how soon a blocked process came back, how late a timed wait ended,
semaphore waiter counts, posts taken and increments made; and each timed wait of 100 ms or
more as a WAIT record naming the VALUE that ends it.

```bash
scripts/boot-interactive.sh --mode suite --suite ipc
./run.sh --parallels --suite ipc
./run.sh --vmware --suite ipc
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode full --boots 1 --suite ipc --gate-timeout 420 --sha <pushed-sha>
```

## Terminals & job control

`terminals` measures the Terminals & job control effort in `docs/efforts/path.json`: one
category per suite milestone, `termios`, `pty`, `controlling` and `job-control`. The TTY &
shell milestone is measured on the boot path, and the interfaces milestone separately.
Vigil's syscall page has no terminal area (ioctl is under Files & I/O, and setsid, getsid,
setpgid and getpgid under Processes), so the manifest's `area` is the effort's title.

The contract is POSIX.1-2024 chapter 11, the General Terminal Interface, and the termios.h,
tcgetattr, tcsetattr, tcdrain, tcflush, tcflow, tcsendbreak, tcgetpgrp, tcsetpgrp, tcgetsid,
setsid, setpgid, getpgid, getsid, posix_openpt, grantpt, unlockpt and ptsname pages, on
Linux's ABI on both architectures: the 60-byte struct termios a C library declares (the
kernel's TCGETS and TCSETS use its first 36 bytes), Linux's flag values and c_cc indexes, the
ioctl numbers, struct winsize, /dev/ptmx and /dev/pts.

Terminals are measured through the interface a portable C program uses. A function
Breenix's own C library, `libs/libbreenix-libc`, defines is called there:
`userspace/programs/build.rs` reads libc.a's symbol index and sets `libc_has = "<name>"` for
the terminal functions it has. A function the library lacks that Linux implements as an
ioctl or a system call is made by its Linux number, as a C library makes it: tcgetattr
through TCGETS, tcsetattr through TCSETS, TCSETSW and TCSETSF, tcflush through TCFLSH,
tcdrain and tcsendbreak through TCSBRK, tcflow through TCXONC, tcgetpgrp, tcsetpgrp and
tcgetsid through TIOCGPGRP, TIOCSPGRP and TIOCGSID, posix_openpt by opening /dev/ptmx,
unlockpt through TIOCSPTLCK, ptsname through TIOCGPTN, and setsid, getsid, setpgid and
getpgid directly, so a kernel that lacks one fails the case with its error. A function a C
library builds without the kernel (cfgetispeed, cfgetospeed, cfsetispeed, cfsetospeed and
grantpt) fails each case that needs it with `the C library has no <name>` while the library
lacks it, and so does `termios/tcsetattr-einval`, since refusing an unknown optional_actions
is the library's job.

Every case uses pseudo-terminals, so none needs a console. A case opens a pair with
posix_openpt(O_RDWR | O_NOCTTY), grantpt, unlockpt and ptsname, and opens the slave with
O_NOCTTY. Cases that set modes start from line mode (ICANON, no echo, no signals, no input
mapping, OPOST clear) or raw mode (ICANON clear, VMIN 1, VTIME 0) and add only what the case
tests, so the bytes compared are exact. A read the case expects to return, or to find
nothing, is a non-blocking read retried until its bound, 200 ms to 4 seconds, so a terminal
that never delivers fails the case instead of hanging it. Blocking reads (`vmin-blocks` and
the VTIME cases) run in a child the case waits on. `vtime-timeout` accepts a return 180 to
500 ms into a 200 ms VTIME, and `vtime-interbyte` 150 to 1000 ms; both report the time as a
VALUE.

A case that expects a call to fail first makes the same call where it must succeed (on a
pseudo-terminal slave, a master, its own controlling terminal) and fails if that does not
work, so a call that is missing, and fails everywhere with ENOTTY or EINVAL, fails the case
instead of passing it. `controlling/open-noctty`, `open-not-leader`, `open-taken`,
`setsid-leaves`, `tcgetsid-other` and `tcgetsid-enotty` show tcgetsid returning the session
ID on a controlling terminal before they trust its ENOTTY, `setsid-no-ctty` opens /dev/tty
once the session has a controlling terminal, and `job-control/isig-off` sets ISIG and checks
that ^C then sends SIGINT.

A process that needs a controlling terminal first calls setsid, so no case touches the
runner's session or process group, and then takes the slave with TIOCSCTTY; its process
group is then the terminal's foreground group. Background jobs are put in a group of their
own by both the job and its parent, as a shell does. Job-control cases give the signal under
test its default action, or ignore or block it, explicitly, whatever the runner left. A stop
is observed by the job's parent with waitpid(WUNTRACED). Signals the case expects (SIGHUP,
SIGINT, SIGQUIT, SIGTSTP, SIGWINCH) are blocked and taken with sigtimedwait within 3
seconds; a signal that must not come is waited for 300 to 500 ms. A process in an orphaned
group is made by starting it from a process that then exits, so its parent becomes PID 1,
outside the session; such a process reports on the case's page.

Linux's choices the suite follows, each titled `Linux ABI:` where POSIX leaves the behaviour
open: opening /dev/ptmx gives a master, opening the slave before unlockpt fails with EIO, a
read on the master after the slave closes returns any data left and then fails with EIO, and
poll on that master reports POLLHUP; tcsetattr on the master sets the slave's attributes;
/dev/pts lists a slave's number while the pair is open and stops once it closes; opening
/dev/tty with no controlling terminal fails with ENXIO; root's TIOCSCTTY with argument 1
takes a terminal from another session; and TIOCNOTTY in the session leader sends SIGHUP to
the foreground group. `controlling/open-acquires` follows Linux's choice where POSIX leaves
it implementation-defined: a session leader acquires a terminal it opens without O_NOCTTY.
`job-control/tcsetpgrp-eperm` uses a group that exists in another session, where Linux and
POSIX agree on EPERM; for a group that does not exist Linux returns ESRCH, and the suite does
not test it.

```bash
scripts/boot-interactive.sh --mode suite --suite terminals
./run.sh --parallels --suite terminals
./run.sh --vmware --suite terminals
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode suite --boots 1 --suite terminals --gate-timeout 420 --sha <pushed-sha>
```

## Networking & sockets

`networking` measures the networking effort in `docs/efforts/path.json`: one category per
suite milestone, `udp`, `tcp`, `unix`, `options`, `multiplex` and `resolve`. The boot-path
networking stage and the system-interface milestone are separate measures.

Sockets are measured through the interface a portable C program uses, as IPC is: a function
`libs/libbreenix-libc` defines is called there (`userspace/programs/build.rs` sets
`libc_has = "<name>"` for the socket and resolver functions it has), a function the library
lacks that Linux implements as a system call (socket, bind, accept4, sendmsg, recvmsg, the
epoll calls, fcntl and the rest) is made by its Linux number, and a function a C library
builds from other calls (getaddrinfo, freeaddrinfo, getnameinfo, gai_strerror, inet_pton,
inet_ntop) fails each case that needs it with `the C library has no <name>` while the
library lacks it. Structures use the Linux ABI's 64-bit layouts (msghdr, cmsghdr, ucred,
linger, timeval, addrinfo, and epoll_event, packed on x86-64).

Cases use 127.0.0.1, Unix paths under /tmp and abstract Unix names, so they need no
outside network. The two `resolve/gateway-*` cases are the exception: they ask the QEMU user
network's DNS server at 10.0.2.3 for example.com, once over raw UDP and once through
getaddrinfo, and on a target without that network (or without an outside one) they fail
within a few seconds, saying so. Each case process takes sixteen TCP and UDP ports from
20000-29999, below Linux's ephemeral range, numbered from its process ID.

Where POSIX leaves a value open or Linux departs from it, the case follows Linux and its
source comment says so: an unbound listener is bound to an ephemeral port by listen, the
socket accept returns does not inherit O_NONBLOCK, MSG_TRUNC on input returns a datagram's
full length, SO_RCVBUF and SO_SNDBUF read back doubled, a timeval of a million microseconds
fails with EDOM, a refused loopback nonblocking connect reports EINPROGRESS and leaves
ECONNREFUSED in SO_ERROR, a Unix connect to a path that is not a socket fails with
ECONNREFUSED, and abstract Unix addresses and POLLRDHUP exist. `resolve/gai-invalid-tld`
follows RFC 6761: a name under `.invalid` gets a negative answer without asking a server.

Waits for data receive with MSG_DONTWAIT and nap between looks, bounded at 3 seconds and
stopping 1.5 seconds before the case's 10-second deadline, so on a kernel that honours
MSG_DONTWAIT a case whose data never comes fails saying what is missing; on one that
ignores it the receive blocks and the runner fails the case at its deadline. A call whose point is that it blocks (a receive or send
timeout, a refused blocking connect, recv after SHUT_RD, MSG_WAITALL) runs in a process of
its own the case waits on and kills. Timeouts (SO_RCVTIMEO, SO_SNDTIMEO, poll, select and
epoll_wait) are checked as the time suite checks sleeps, never early and late by at most two
timer ticks and 20 ms, and a poll blocked on a socket must come back within 100 ms of another
process writing or connecting. Every Unix path a case binds is unlinked when the case ends.
The /etc/hosts cases append a line naming the case's process ID and put the file back when
they end; a copy saved in `/tmp/net-hosts-saved` lets the next resolve case put it back if
the runner killed the case first.

```bash
scripts/boot-interactive.sh --mode suite --suite networking
./run.sh --parallels --suite networking
./run.sh --vmware --suite networking
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode suite --boots 1 --suite networking --sha <pushed-sha>
```

## Rust std

`rust-std` measures the Rust std effort in `docs/efforts/path.json`: one category per suite
milestone, `fs-io` (std::fs and std::io), `process` (std::process), `thread-sync`
(std::thread and std::sync), `net` (std::net and std::os::unix::net) and `time-env`
(std::time and std::env). The boot-path `runtimes` milestone is a separate measure.

Each case calls std's public API only, std::os::unix's extensions included, and asserts one
behaviour Rust's documentation gives and Linux shows: a value, or the io::ErrorKind (or
errno, where std maps none) a call fails with. std for Breenix is the forked library's
`breenix` OS module on Breenix's own C library, so a case measures std, the C library and
the kernel together. Where std links a C-library function the library lacks, the case is
compiled out and fails naming it: Command's spawn path links execvp, setuid, setgid and
chroot, fs::canonicalize links realpath, and fs::remove_dir_all links fdopendir and
unlinkat. build.rs reports which the library has, so those cases start measuring when it
gains them. Under the targets' panic=abort, a panic in a thread ends the process with
SIGABRT; `thread-sync/panic-aborts` and `panic-hook` measure that in a child process.

The cases that start programs run `/usr/libexec/breenix/rust-std-child_test`, a std-only
helper that reports its arguments, environment, directory, IDs and executable path on
stdout, copies stdin to stdout, exits with a given code, or aborts. Each case uses the
runner's default 10-second deadline. Waits for another process or thread are bounded at 3
seconds and say what was still running; socket reads time out after 2 seconds. Sleeps and
timeouts must end at or after their deadlines and at most 30 ms late, two of x86-64's 5 ms ticks and
20 ms. Files live in a directory of the case's own, `/tmp/rust-std-<pid>`; TCP and UDP use
127.0.0.1 and ports 20000-29999 numbered from the case's process ID.

```bash
scripts/boot-interactive.sh --mode suite --suite rust-std
./run.sh --parallels --suite rust-std
./run.sh --vmware --suite rust-std
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode full --boots 1 --suite rust-std --gate-timeout 900 --sha <pushed-sha>
```

## C library

`libc` measures the libc effort in `docs/efforts/path.json`: Breenix's own clean-room C
library, `libs/libbreenix-libc`, as C programs see it. Its 241 cases cover eight categories,
one per milestone: `stdio` (35), `string-stdlib` (33), `math` (35), `locale-wchar` (27),
`dirent-glob` (23), `getopt-env` (31), `pthread` (39), and `posix-sys` (18). The contract is ISO
C17 and POSIX.1-2024, with Linux's ABI where POSIX leaves a choice open; each title names the
rule its case checks, and titles that measure a Linux choice say so.

Each case is a C function in `userspace/libc-suite/<category>.c`.
Each category is one program, `harness.c` plus the category's file, compiled against
Breenix's libc headers and `libc.a` with `-std=c17 -fno-builtin -frounding-math` (so calls
reach the library rather than the compiler, and the floating-point environment is honoured)
and installed as `/usr/libexec/breenix/libc-<category>_test`. The suite runs it once per case
as `libc-<category>_test <case> <fd>` in a scratch directory of its own under `/tmp`, with
an environment consisting of `PATH=/usr/libexec/breenix`, `HOME=/tmp`, and `LIBC_SUITE=1`.
The program writes `PASS`, `FAIL <message>` or `SKIP <message>` to descriptor `<fd>` and
exits 0. Its harness builds that message with `write()` alone, so a broken stdio or
`string.h` cannot garble the report of what broke; `userspace/libc-suite/case.h` gives the
contract. `tests/suite_manifests.rs` checks that each C file's `libc_cases[]` table lists
the manifest's cases in order.

The `posix-sys` cases drive the library's process, file and text interfaces directly from
POSIX: `pipe`, `fork`, `execvp` along `PATH`, and `waitpid` status macros; `open` with
`O_APPEND`, `O_TRUNC`, `O_EXCL`, and `dup2`; `read`/`write` copies; `stat` modes and sizes;
`rename`, `unlink`, `rmdir`, `mkdir` errors, and `mkstemp`; `fchmod` and `futimens`; basic and
extended regular expressions; `<ctype.h>` in the C locale; `basename` and `dirname`; and
`gmtime` with `strftime`. Command behaviour itself is measured by each userland command's own
btest suite.

Until a category's program is built against Breenix's libc and installed, each of its cases
fails saying the program is not installed. Each case uses the runner's default 10-second deadline; the program it
starts gets until 1.5 seconds before it, and one still running then is killed and the case
fails saying it did not finish. Threads cases bound each wait: timeouts are 50 ms and a
thread that has not arrived after 2 seconds fails its case.

```bash
scripts/boot-interactive.sh --mode suite --suite libc
./run.sh --parallels --suite libc
./run.sh --vmware --suite libc
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode suite --boots 1 --suite libc --sha <pushed-sha>
```

## Shell & POSIX utilities

`utilities` measures the utilities effort in `docs/efforts/path.json`: a POSIX shell and the
core utilities, as POSIX.1-2024's Shell and Utilities volume (XCU) specifies them in the
Shell Command Language chapter and each utility's page. Its 194 cases cover five
categories, one per milestone: `shell` (41), `file-utils` (38), `text-utils` (43),
`process-utils` (43) and `scripts` (29).

Each case runs `/bin/sh -c <script>`, or a utility found by its POSIX name on `PATH`, in a
scratch directory of its own under `/tmp` holding the case's fixed files, with fixed standard
input, umask 022, every signal at its default action and none blocked (the suite is a Rust
program, which ignores SIGPIPE, and exec would pass that on), and the environment
`PATH=/bin:/usr/bin`, `HOME=/tmp` and nothing else. It
compares the exit status, the exact standard output and whether anything was written to
standard error with what POSIX specifies; where POSIX specifies only a non-zero status, any
non-zero status passes. Where POSIX leaves output layout to the implementation (column
padding, dates, block counts), the case reads the fields it checks with the shell instead of
comparing the layout. The expected values were checked against dash and GNU coreutils on
Linux, which serve only as a behaviour oracle. Before running anything a case checks that
every utility it uses is on `PATH`, and fails naming the ones that are not. The `scripts`
cases write whole scripts to files and run them with `sh script.sh`: a word-frequency
pipeline, a configure-style probe, a make-free build loop, a log rotator, an awk CSV report,
a recursive directory walker, here-document templating, getopts argument parsing,
trap-based cleanup and a script that sources a library.

The suite runs the image's own commands: `/bin/sh`, which is psh, the programs of
`userland/`, and the C utilities built from `userspace/utilities/*.c` with `breenix-cc`. Each case uses the runner's default 10-second deadline;
the program it starts gets until 1.5 seconds before it, and one still running then is killed
and the case fails saying it did not finish.

```bash
scripts/boot-interactive.sh --mode suite --suite utilities
./run.sh --parallels --suite utilities
./run.sh --vmware --suite utilities
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode suite --boots 1 --suite utilities --sha <pushed-sha>
```

## Server transfer fixture

The `transfer-fixture` suite stages `/sbin/suite-transfer-fixture` on its selected
test root. The fixture creates a disposable, keys-only account with `/bin/bsh`,
starts sshd on port 22 with `--allow-peer`, and prints a fresh nonce and the
Ed25519 host-key fingerprint to the boot capture. The listener closes on the
authenticated host completion or after 45 seconds. Connections from other peers
are closed before SSH key exchange and counted in the lease-end record.

For acceptance, build `tests/fixtures/transfer-artifact.c` for the guest using the
SDK's architecture-specific C driver. On metal, run
`breenix-deliver stage --repo REPO --host BOOT_HOST --sha SHA FILE` on the Mac.
Use the resulting `--prebuilt ID` on an
ordinary `metal-run boot --mode suite --suite transfer-fixture,users`. The launch
record carries the input digest and the upload ID. The private site fields
`OPERATOR_USER`, `OPERATOR_UID` and `OPERATOR_SSH_PUBLIC_KEY` configure the account.
`SERVER_SSH_HOST` names the guest IPv4 address, and the boot host's SSH source
IPv4 address comes from `TRANSFER_SSH_PEER` or the IPv4 host in `BOOT_URL`.

Run `transfer-hostssh --boot ID --sha SHA` on the boot host while the fixture is
live. It verifies the uploaded file against the launch record and uses the
matching local private key and strict host-key checking. The five cases check
the published and executed artifact digest, separate streams and status, fixture
UID, GID and HOME, checksum refusal, interrupted-upload cleanup and publication on
reconnect, exact four-MiB backpressure, and located open and rename failures. After
the boot ends, `server-suite --milestone server/transfer --boot ID --sha SHA`
checks the ordered results in `server-transfer.json` against the guest's nonce,
lease end and retained build and tools identity (S22).

On ARM64 QEMU, use `boot-interactive.sh --mode suite --suite transfer-fixture
--transfer-artifact FILE`. The launcher stages the fixture on a private disk copy,
forwards a loopback-only host port to guest port 22, and runs the same client with
a per-run key. It prints the retained directory, which can be scored with
`server-suite --target qemu --run-dir DIR --milestone server/transfer --sha SHA`.

## Server: host-driven persistent categories

The `server` manifest declares `hostRunner: true` and names its Python runner in
`binary`. Its populated cases run from the boot host against a leased persistent
install. They do not replace PID 1, sweep the persistent server's processes or
claim guest memory reclamation. Guest suite boot selection refuses host runners;
the suite-list resolver leaves them out. `tests/suite_manifests.rs` checks a host runner's executable
case table against the manifest, including order and titles.

For `server/ssh-keys`, install the pushed commit, start one persistent boot and
run the matching runner on the boot host while that boot holds the lease:

```sh
python3 ~/.local/share/breenix-metal/metal-run install-persistent --branch BRANCH --sha SHA
python3 ~/.local/share/breenix-metal/metal-run boot --persistent
python3 ~/.local/share/breenix-metal/server-suite --boot ID --sha SHA --milestone server/ssh-keys
python3 ~/.local/share/breenix-metal/metal-run stop ID
```

Wait for each boot through `metal-run follow ID` before starting the next. The
persistent session used by the host runner stays up until `stop`; start the runner
once its console has reached the login prompt, network readiness and the
`sshd: listening on 0.0.0.0:22` receipt. The private
site field `SERVER_SSH_HOST` supplies its destination; the existing operator fields
supply the account and public key. The boot host must hold the matching private key.
The runner uses OpenSSH with an isolated known_hosts file: keyscan must match the
fingerprint in that boot's protected sshd log before strict host-key logins proceed.
The runner reads the log through a root login over the leased SOL console, requiring
its header to match `/run/breenix/boot-id`; the trusted key comes from SOL rather than SSH.
Only host-key and authentication-refusal records are copied into the boot capture;
the scorer requires those records as evidence.
A deliberately wrong host key must fail strict checking. It forces both ciphers,
stages a temporary Ed25519 authorized user key and restores the original file,
checks authentication refusals, checks port 22 and both telnet ports, exercises PTY
job control and executes a quoted script through bsh's interactive shorthand. The PTY
check requires the account's uid, the tty group's gid from `/etc/group`, and mode
0620 (coordinator S18, 2026-10-22). It also types a partial next command while a
foreground child runs and another behind Enter in the same write, then requires
the complete redraw and exact output of each. bsh changes editor modes with
TCSADRAIN to retain this queued input; TCSAFLUSH would discard it
([POSIX tcsetattr](https://pubs.opengroup.org/onlinepubs/9799919799/functions/tcsetattr.html)).
The login must enter bsh;
exec cases require `/bin/bsh` in SHELL, exact command exit statuses, and piped input plus EOF.
The input case keeps its large text round trip and also requires 10,485,760 binary bytes
(including NUL, high bytes and CRLF) to return unchanged with status 0 within 180 seconds.
POSIX scripts use explicit `sh -c`; temporary-key cleanup requires a byte-for-byte match to the original authorized_keys file.

The runner emits START, ordered CASE and DONE lines and stores
`server-ssh-keys.json` in that boot's private store. After the boot ends, the metal scorer also includes its recorded case results in `milestone-verdict.json`, using the completed capture without executing the cases again. Its host verdict requires the
requested commit actually booted in persistent mode, evidence eligibility, the
live machine lease, the manifest's exact case list, a populated category set
matching `docs/efforts/path.json`, passing results for that set, key cleanup and
no fatal kernel output in the capture. A missing prerequisite fails its case;
connection failures do not count as authentication refusals. It reports a milestone
verdict, not full-suite acceptance: the server's other planned categories remain
unmeasured. This host contract is separate from the guest runner's PID-1 memory
contract, whose scorer remains unchanged. ARM64 persistent coverage follows in
this effort's catch-up (D6).

For `server/services`, run the same sequence with `--milestone server/services`.
The runner checks the shipped table and the published state over SSH as the operator,
and acts as root by logging in on the boot's SOL console with the site's console
account (`CONSOLE_USER`, `CONSOLE_PASSWORD`) through the driver's own console pane,
typing in blocks of 16 printable ASCII bytes and waiting for bsh to echo each
complete prefix before sending another block or Enter. The runner refuses a typed
line over 4095 bytes (the console TTY input bound excluding its terminator), or a
line containing editing/control bytes, before sending any of it. bsh edits in raw
mode; fixed-rate typing can still outrun its whole-line redraws over SOL. Each
command and its computed exit-status receipt share one submission; no following
input is sent while the child runs. A nonzero status fails the command even when
bsh's interactive shorthand would silently return to its prompt. Its cases:

- `table`: `/etc/breenix/services` lists sshd, blogd, `ntp` (the time client) and the
  six gettys; each but `ntp` is running in `/run/breenix/services` (root's, 0644) and in
  `svc status`; `ntp` has started at least once; the control socket is root's and 0666.
- `entropy-first` and `network-first`: sshd's first start follows the moment init found
  the random pool ready, each getty started within one second of the supervisor's first
  pass, and the time client's first start follows network-up.
- `kill-restart`: root types `kill -9` of sshd's process on the console; OpenSSH with strict
  host-key checking must log in as the operator within 10 seconds of the typed kill, the state
  shows a new process, one more start and `exit=signal:9`, and init's log records the SIGKILL
  and the 1000 ms restart delay.
- `reconnect-bsh`: exec requests run in `/bin/bsh`, and an interactive login enters bsh
  with the operator's home and runs a quoted command.
- `backoff`, `graceful-stop`, `account` and `crash-loop` use three temporary services that
  run as the operator, which root copies into `/run/breenix/services.d` before `svc reload`
  and removes afterwards: `/bin/false` (restart on failure), `/bin/sleep 3600`, and a
  shell that ignores SIGTERM before it execs sleep (stop timeout 2 s). init's notices go to
  `/var/log/init.log` once the console's getty runs ([the metal README](../metal/README.md),
  "Services"), and root reads them on the console: their monotonic times must show restarts
  1, 2, 4 and 8 seconds apart (0.75 s early to 2 s late) and the next start 59 to 63 seconds
  after the fifth failure, whose crash-loop report the console shows; `svc stop` must report
  signal 15 for sleep and signal 9 for the shell, with init's SIGKILL report for the shell only,
  no sooner than its timeout, and neither may restart; the sleeping service's
  `/proc/<pid>/status` shows uid and gid 1000; and the operator's `svc stop sshd` and
  `svc reload` are refused.

Its records are `server-services.json`, scored as above, and also need the temporary
services removed, init's log record of sshd's SIGKILL (kept in the records as `initLog`) and
the crash loop's console line.

For `server/logs`, prepare a small service log in one persistent boot at the
commit under test, stop that boot with `metal-run stop ID`, and start another
persistent boot at that same commit. Run the category once on the second boot:

```sh
server-suite --boot FIRST --sha SHA --milestone server/logs --prepare-logs
# Stop FIRST through metal-run, follow it to completion, then boot persistent again.
server-suite --boot SECOND --sha SHA --milestone server/logs --previous-boot FIRST
```

The preparation stores the service log's SHA-256 and guest boot ID in the first
boot's private store. The runner refuses a previous boot that is still live or
booted a different commit. Its six cases check the log headers of the shipped table services
init supervises that boot (a console boot leaves bwm out, and any other omission fails the case)
and root:adm 0640 ownership, separate stdout/stderr records (including root daemon output kept off the console), rotation at 256 KiB,
a counted oversized-line loss followed by intact output, blogd's live kernel
records and ring-overrun report, and the previous boot's exact bytes before and
after archive rotation. Temporary services run as the site account and are
removed afterwards. Root reads protected logs on the leased SOL console.
Results go to `server-logs.json`; preparation is not a passing category run.
Coordinator ruling S17 (2026-10-22) requires the kernel case to find its boot's
records across the active log and its four size-rotation archives. Each selected
file must carry the exact boot header. The live nonce must occur once, and the
overrun must start at the saved cursor with a positive byte count equal to the
end minus start; a record absent from the family fails. The runner pauses and
resumes blogd within the guest read command so rotation cannot race that read;
console typing does not hold the logger paused. Restart checks use that same
boot-filtered family and still reject replay or invented overruns.


The category repeats on the same install. Each run writes fresh nonce markers into
its service output and kernel records, so it cannot pass on records an earlier run
left. A fixture's table file starts with the `breenix-server-suite-fixture` marker
comment, and the unavailable sink's directory holds a marker file. A fixture log
requires both the supervisor's header for that fixture's source and a persistent
`.NAME.breenix-server-suite-fixture` ownership file in `/var/log`. The runner reserves
that file only when the active log and its archives are absent. It retains the
ownership file across preparation boots and removes it after the log family. Before
its first fixture, a run removes leftovers recognized by those marks and stops
without touching anything else at a fixture's path. Cleanup removes the fixtures.
A preparation keeps only the log that the next boot checks, and that boot's run
removes it. To repeat the category, run `--prepare-logs` on the boot that just ran
it, stop that boot and pass it as `--previous-boot` to the next one. A fixture counts as finished only once `/run/breenix/services` reports
`state=done` and `output=drained`: the supervisor has read both of its streams to
end of file and recorded them. Root's console-leak check ends at a sentinel typed
on the console after that report, so anything init wrote onto the console for the
service comes before the sentinel. The ssh-keys category marks its temporary
authorized key with the same marker as its comment. It pins bssh's host key in a
`/tmp` file of the run's own, whose entry carries the marker, and cleanup removes
both.

For `server/reboot`, install the pushed commit and start a persistent boot under
that commit's deployed tools, then run:

```sh
server-suite --boot ID --sha SHA --branch BRANCH --milestone server/reboot
```

The runner owns the subsequent boots it starts through `metal-run`; keep the tools
lock for this sequence. Its six automated cases check unprivileged reboot and
power-off refusal (including the kernel's EPERM), recovery after the kernel
refuses a protected seed with the wrong mode (SSH and service control must return), then sudo reboot and sudo power-off
as the operator, then an autonomous reset in a panic fault kernel. The operator's wheel rule needs no password
(#3196), so each request runs `sudo -n /sbin/ACTION`. If sudo refuses, the case fails at once rather than waiting for
the shutdown.
The two orderly transitions start dependent fixture services, require dirty disk
superblocks while mounted, and write nonce data on the root and home filesystems
without calling sync. They require the dependent's exit record before its provider's,
clean read-only shutdown receipts, and clean superblocks and exact data on the
following boot. Power-off requires an ordinary boot-loop exit. Reboot keeps the
same lease and session and requires an observed reset followed by SSH listening
on the same commit, without a lab power-on. The supervisor must also report
stopping the dependent before its provider.
The panic case uses `--inject panic-reboot`: the panic message and an observed reset
must come from that fault boot; it remains fatal and supplies no ordinary boot verdict.
The final persistent boot holds `server-reboot.json` with the transition captures and
case results. The runner removes its nonce directories and service definitions; the
caller stops its final boot through `metal-run` after the remaining categories.

For `server/time`, install the commit, prepare a synchronized persistent boot,
stop it through `metal-run`, and run the category on the next persistent boot:

```sh
server-suite --boot FIRST --sha SHA --milestone server/time --prepare-time
# Stop FIRST, follow it to completion, then boot persistent again at SHA.
server-suite --boot SECOND --sha SHA --milestone server/time --previous-boot FIRST
```

The six cases require configured site or DHCP sources after network-up, UTC
within one second of the boot host (including measurement uncertainty), an
actual hourly poll by the same process, rejection of unsuitable SNTP replies,
a negative correction observed as a bounded slew without a backward step, and
a CMOS boot sample within one second of the host after reboot. The hourly case
waits for the real hour; it does not accelerate the client's timer. The wire
fixture binds an ephemeral UDP port on the boot host; the guest reaches it at
the host in the private site's `BOOT_URL`. Invalid replies exercise length,
leap state, version, mode, stratum, origin, null timestamps, reference age,
dispersion, kiss-of-death and excessive offset. Root stops the supervised client
for those fixture queries and starts it again during cleanup. Preparation and
case records are private boot-store artifacts, `time-prepared.json` and
`server-time.json`; the scorer requires a completed preparation boot at the
same kernel and tools commit. No attended action is a case.
<!-- claim-lint:ok: scripts/metal/server-suite TimeCases defines these required assertions; this paragraph specifies acceptance, not a completed hardware result. -->


For `server/remote-upgrade`, install the candidate, start a persistent baseline boot at that exact kernel and
tools commit, and run:

```sh
server-suite --boot BASELINE --sha SHA --branch BRANCH --milestone server/remote-upgrade
```

On the R240's writable root each upgrade case is a whole-system paired deploy
(`metal-run install-persistent --paired`) run inside the baseline session, under the caller's branch-tools lock;
the deploys' reboots stay within that session. The runner creates
nonce-named sentinels in `/root` and the operator's home, records their SHA-256 values and the protected host-key
fingerprint, then performs a good upgrade (`good`), an upgrade whose candidate slot has an invalid loader
(`broken`, `--inject upgrade-no-ssh`), and a bootable upgrade whose candidate `/usr/sbin/sshd` cannot run
(`probe-failure`, `--inject upgrade-service-down`). The latter requires captured kernel entry and a console login
prompt in the trial boot as well as failed SSH attempts before automatic rollback. The runner's own strict SSH
probe, with the baseline's pinned host key, must pass within 600 seconds of the deploy's reboot request (the
candidate) or of the rollback's start (the previous pair). It must reach the boot the deploy selected (its boot
ID), sync, and pass the writable-root mount and write-fence checks of a `--verify` boot on that boot's serial.
The candidate's attempts are the deploy's unanswered SSH attempts after its reboot; for `probe-failure`, those
made while the candidate ran. After `good`, the box must hold that deploy's committed token. A deploy that exits
nonzero, or whose receipt names other tools than the category head, fails its case and keeps its receipt. The broken case requires the deploy's automatic rollback, not a runner-issued
rollback command. Each case logs in to the console again after its deploy, so one case's failure leaves the next
one a working console. Each final boot must select the expected paired userland and retain the pinned key and
sentinel bytes. The category's other two cases compile the exact-head production installer on the boot host and
execute its ENOSPC, I/O, interruption, paired-rollback and reclamation fault cases. The alias fixture uses
real duplicate directory identities in a private Linux mount namespace and requires both retained data
preservation and ordinary orphan/scratch deletion. Before each deploy the suite reads the boot host's slot
records itself: the CURRENT and PREVIOUS generations and those of unresolved paired attempts, with the running
generation, are the roots that deploy keeps. Reclamation replays the category's deploys in order and requires each
to have reclaimed each root an earlier deploy kept or tried that its slot records no longer keep, and no root that
they keep, whatever its receipt lists as retained. The manager promotes good's trial at broken's reboot, after
broken's reclaim, so `probe-failure` is the deploy that deletes the old previous generation, and at least one
released root must be a completed generation, one a CURRENT or PREVIOUS slot named. When earlier cases failed
before deploying, reclamation runs plain paired deploys of its own (at most three) until one does. That needs CURRENT and
PREVIOUS on distinct roots when the category starts; after a kernel-only flash both share one, and a paired
deploy promoted before the baseline gives them distinct roots. The deployed tools must be the category head
before each deploy, and a console gap or capture-incomplete event in the session fails the category.
A missing or unexecuted case
fails. The five ordered case records and deploy/probe receipts are retained as `server-remote-upgrade.json` in
the baseline boot's store. The runner removes its sentinels and stops the baseline session through `metal-run`.
These are automated host cases; they require no attended steps and do not establish torn-write durability on ext2.

### Persistent resting state (S20, amended by S25)

The six automated `resting-state` cases run from the boot host. Install the
candidate under its branch-tools lock, then start its persistent baseline. Run
`server-suite --boot BASELINE --sha SHA --branch BRANCH --milestone server/resting-state`.
The queued test must cause a clean shutdown itself; stopping the baseline from
the runner cannot satisfy preemption. The lab must start current when the queue
empties, including after a one-shot previous boot. Reboot requires a fresh SSH
boot identity after an unaided reset; the watchdog case requires S19's unaided
recovery. The final case makes one strict authenticated SSH check on the returned
current install. A missing transition or failed check fails acceptance.

Operator ruling S25 removes S3's 24-hour session and periodic probes. The entire
category runs once under the candidate's tools lock and scores its six cases and
their underlying receipts. The baseline's private boot store retains
`server-resting-state.json`. Restore main's tools and persistent install before
releasing the owned lock.

### Watchdog recovery

`server/watchdog` runs from the boot host after `install-persistent` at the same
commit and a leased persistent boot, using the command above with
`--milestone server/watchdog --branch BRANCH` (use the install's source branch).
It pins that install's SSH key from SOL, ends that
baseline boot, and owns two sequential watchdog fault boots. The cases halt the
feeder CPU and wedge the root filesystem writer respectively. Neither fault
calls a reset routine. The health-check wedge leaves scheduling running while
blocking the feeder's ordinary filesystem check.

The independent fault thread waits 180 seconds from startup, even if watchdog
initialization fails. The observation requires six successful 20-second feed rounds, the 120-second hard-reset configuration,
the trigger, the manager selecting the same commit's current persistent slot,
the system partition as root, the BMC's retained SMS/OS expiry flag, and an
OpenSSH exec returning the new persistent boot ID with strict key checking within
600 seconds of the trigger. No operator step contributes a result. A missing
trigger, expiry, fresh identity or deadline fails. Power operations, NMI or a
console gap before the SSH receipt fail; cleanup powers off only after the
observation ends. A failing case still retains its private capture.

The fault runs are `kind: fault-test`, built with only `watchdog_fault_inject`;
ordinary boot-path scoring cannot accept them. Their `watchdog-verdict.json`
records feed the baseline boot's `server-watchdog.json` category record. The
host runner reports that populated category's milestone verdict, without claiming
full-suite acceptance for the server's planned categories.

## Filesystem read fixture

The filesystem suite's `read` category mounts a disposable host-built breenfs
volume read-only, discovering it through `/dev/disk<N>`. ARM64 QEMU and x86-metal
use `scripts/breenfs-suite-fixtures.sh` when the suite list includes `filesystem`.
It builds the read image with `scripts/breenfs-read-fixture.sh IMAGE MANIFEST`.
Both launchers discover it before the corruption and scratch devices.
`scripts/filesystem-suite.py --image ROOT --read-manifest MANIFEST`
stages the extractor's TSV at `/usr/local/filesystem-suite/read/manifest`
without collecting host format or crash evidence again.

The generated tree has a sparse file with a partial final page, hard links, a
symlink, nested directories and 5,000 short names. Modes and mtimes are fixed.
The guest compares its walk with the extractor manifest, checks hole bytes,
mapped EOF-tail zeros and `st_blocks`, replays directory cookies with small
getdents buffers, and requires EROFS for write access, creation and unlink.
The write-access check uses a write-only open: a read-only mount cannot supply
a writable descriptor. Each case unmounts its volume before returning.

## Filesystem write scratch volume

The filesystem suite's `write` category probes `/dev/disk<N>` with read-only BreenFS
mounts (the kernel validates the magic), selects the launcher's empty scratch volume,
and mounts it read-write at `/mnt/breenfs-write`. The six cases cover remount readback,
rename replacement, open-file unlink, sparse truncate, mapped writeback and the periodic
commit. Cases release their mounts on return, including an assertion failure.

`unlinked-open-file` records its inode as a VALUE and checks that its 256 data
blocks return to the statfs free count after close, remount and the reuse quarantine.
The stopped-image verdict also runs `breenfs-extract dump` on that boot's companion
`breenfs-scratch.img` and rejects an ORPHAN or inode item for the recorded inode.
On x86-metal the companion comes from the same lease-bound cold firmware readback
as the root. The check requires the retained scratch image beside the root passed as `--disk`;
a missing image or inode receipt fails the verdict (E24 coordinator ledger 309, C5).

`commit-without-fsync` polls the scratch mount's `durable_generation` in
`/proc/breenix/filesystems` before closing the file or unmounting. Its watchdog allows
one 5-second interval plus 2 seconds for scheduling and I/O, within the runner's 10-second
hang watchdog; elapsed time is reported without a latency expectation. Both this case
and `mmap-msync` read the committed bytes through a separate read-only mount before the
writer unmounts, so teardown cannot supply the persistence being checked.

Under E24 coordinator ledger line 267, format and crash-image enumeration remain Mac-side
checks. Their former guest cases only read host result files; they are removed from the
guest table and manifest. `scripts/filesystem-suite.py` still stages the read fixture's
manifest without collecting host evidence.

## Filesystem power-cut writer

The power-cut boot selects `--suite filesystem --case power-cut/writer` on a
fresh disposable BreenFS root. The writer creates `/crash/log` and appends
4,096-byte records until power is cut. Each record contains a little-endian
64-bit sequence number starting at 1, the 64-bit boot nonce from the writer START line,
506 little-endian 64-bit payload words
(`seq XOR index`, with indexes starting at 0), and the 32-byte SHA-256 of the
preceding 4,064 bytes. After fsync succeeds, the writer emits
`FSYNC <seq> <lowercase hex digest> nonce=<hex nonce>` and flushes that line to serial.
Score a cut with the BreenFS host tools from the matching build. Keep the
writer capture beside its driver run and event records.

```sh
python3 scripts/metal/breenfs_replay.py replay SERIAL COLD_IMAGE --tools-dir BREENFS_TOOLS
```

Replay reads `/crash/log` with `breenfs-extract` and records the cold state.
It accepts `breenfs-check --full` exit 0 as `clean`. Exit 1 is `ring-B-missing`
only with empty stderr and a warning that the newest generation G has only its
ring A copy. The paired ring B slot must either be empty before the first wrap
or hold the only CRC-valid copy of G−4, with a matching ring-B-only warning.
Any additional finding fails replay. Each record must match the writer's sequence, payload
and digest, including a complete tail that reached disk before the cut but
whose receipt did not reach serial. Replay fails on a missing acknowledged record,
a receipt digest mismatch, a failed extraction or an incomplete disk record.

Aimed cuts arm on the first acknowledged writer record, then hold the selected
window on the next publication for up to 60 seconds. The driver archives the
marker arrival and Off confirmation, and replay refuses subsequent publication
progress in the capture.

On metal, the cut driver reads the stopped test partition through the firmware
under the same lease and runs the replay checker. A passing replay permits a
no-restage recovery boot on that partition. It mounts the root and reads
`/crash/log` through BreenFS. The driver requires the same byte length and
SHA-256 as cold replay. For `ring-B-missing`, recovery must also report the
repaired ring B slot and generation after flushing it. A failed replay stops
the cycle before recovery.

On ARM64 QEMU, select the writer and one trigger through the interactive
runner. Each invocation stages a fresh disposable raw BreenFS image.

```sh
scripts/boot-interactive.sh --no-display --mode suite --suite filesystem \
    --case power-cut/writer --root-fs breenfs --power-cut-window between-rings
```

Use `--power-cut-window node-writes|first-flush|between-rings` for an aimed
cut, `--power-cut-after S` for a timer started when QEMU reports its PID, or
`--breenfs-bit-flip` for the data-corruption probe. The runner keeps the
mac-boot slot through the cut, direct replay of the stopped raw disk, and
recovery on that same image. QEMU honors guest flushes, and its host page cache
survives SIGKILL. The cut therefore tests ARM64 guest-side ordering. The metal
power-cut set covers loss of drive power.

The runner prints each boot's serial path and Vigil ID. For a cut, the
writer's directory holds `run.json`, `events.jsonl`, the cold
`cut-readback.json` verdict, and the recovery capture and `cut-cycle.json`
verdict. The bit-flip run stops after the typed read receipt and checks the
raw disk directly, recording `bit-flip-readback.json`. To choose a directory,
pass `--serial-log /existing/parent/new-directory/serial.txt`; the runner
requires that `new-directory` is absent and creates it for this cycle.

On metal, the data bit-flip boot hands its recorded test root to firmware cold readback
under the same lease after confirmed Off. To score that image directly, use
`bit-flip` in place of `replay`. The same serial
must report the injected block and then `[breenfs] corrupt-read block=N result=ReadError::Data`
from the read probe. An absent result, a generic I/O error or returned data fails.
The full checker must exit 4 with a C1 CRC error naming that exact block and
no other error.
These per-boot verdicts supply the `aimed-cuts`, `random-cuts` and `bit-flips`
host records. The acceptance set supplies the complete category result.

## Native C toolchain

The `toolchain/sysroot-oracle` milestone measures the `inputs` category.
The reference builder links the clause-based C corpus against Breenix's C ABI
archive with the userspace linker script. It takes absolute
`BREENIX_TOOLCHAIN_CLANG` and `BREENIX_TOOLCHAIN_LLD` paths and the corresponding
`BREENIX_TOOLCHAIN_CLANG_SHA256` and `BREENIX_TOOLCHAIN_LLD_SHA256` executable
pins from the producer's environment. On metal these may come from the boot
host's private `host.env`; the paths identify tools in the build container.
The Clang tool directory also supplies the LLVM executables used to audit the
metal builder's private libc archive.

Suite selection stages the bundle at `/opt/breenix-dev/25.2/` and the corpus
at `/usr/share/breenix/toolchain/`. ARM64 stages a writable copy of the ext2
seed. Metal delivers a separate fixture root for the selected suite.
The guest checks the staged file set and digests against the manifest and
executes the listed reference ELFs against their independent `.expect` files. The scorer
compares the guest's manifest digest with the retained build record for the
boot's commit.

The `toolchain/assembler-object` milestone measures the three `assembler`
cases on x86-64 and AArch64. They invoke `/opt/breenix-dev/25.2/bin/bas` and
compare the resulting `.text` with the Intel SDM bytes or the Arm ARM
instruction words for the guest's architecture. The malformed-input check
requires a nonzero exit and a diagnostic with its file and line. For
`object-runs`, the bundle builder assembles two programs with Cargo-built host bas for the
producer's target triple and links them with the pinned lld. Each receipt
retains the Cargo package, target triple and SHA-256 of host bas, the lld map,
its input object name and SHA-256, and the executable name and SHA-256. The
guest reassembles each source, checks the fresh object digest against the
map's named link input, checks the staged executable's digest, and runs it
against its `.expect`.
AArch64 stages `fp-exit` (an ADRP and low-12 load followed by a
binary64-to-integer conversion) and `call-exit` (a cross-section call and
conditional branch), with receipts produced by host bas targeting AArch64.

The `toolchain/static-link` milestone measures the six `linker` cases on
x86-64. Cargo builds the suite-only bundle's `bas`, `bld`, `bar` and
`bnm` for the Breenix target. The image build record includes each tool's
package and SHA-256, the Rust library fork commit, and the stage-0 rustc version
and SHA-256. The manifest hashes the Clang-built inputs under
`/usr/share/breenix/toolchain/objs/`. The reference corpus keeps the same
objects its lld receipts identify. The linker cases use a fresh private
directory and execute the ELF that `bld` writes there. The archive fixture
exercises dependent members and a GOT slot in the main thread and two new
threads. The archive tools case checks that `bar s` rebuilds a missing or
corrupt index to the original bytes. The TLS fixture checks template
initialization, zero-fill, alignment and isolation in the main thread and
two new threads. The two diagnostic cases require a failed link with a
located error and no output, then repair the inputs and run a fresh link.
AArch64 static links await ADRP/ADD relocations, veneers and variant-I TLS
in A2.

The `toolchain/cc-hello` milestone measures the five `c-core` cases on
x86-64. The bundle stages Rust bcc as `cc` and byte-identical copies of
`bas` and `bld` as its `as` and `ld`. The corpus case runs the Clang
reference, Mac bcc candidate and fresh guest build for each of the 22
named inputs and requires each run to match its own `.expect`. Ruling 15
defers aggregate-copy and bitfield-values to 25.7b1, varargs to 25.7b2,
and alignment, atomics, compound-literal, designated-init and generic to
25.9. The reference corpus still covers 30 inputs.

The guest builds and runs hello, compares assembly, object and executable
bytes from the driver and separate stages, and checks a failed compilation
for its file, line and column. For `hello-over-ssh`, the guest opens the
transfer fixture's keys-only listener for the boot host on port 22. The
boot host runs `cc` with PATH set to `/opt/breenix-dev/25.2/bin:/bin`.
The guest checks the nonce, UID, executable path and SHA-256, stdout and
exit status in the receipt before removing the fixture account.
AArch64 needs the scalar AAPCS64 compiler backend and native C execution
evidence in A3.

The `toolchain/make-project` milestone measures five `make` cases and three
`project` cases for the serial subset on x86-64. The project uses the staged
Rust tools to compile two C files through a `.c.o` rule, assemble a third
object and link a program in a private scratch directory. `builds-and-runs`
checks its exit status and stdout against `project.expect`. `noop-rebuild`
checks for an empty recipe trace and compares output bytes and mtimes with
the first build. `header-rebuild` uses `touch -d` to make `util.h` newer and requires
`main.o`, `util.o` and the executable to rebuild while `value.o` stays intact.
The host project check also validates the linked ELF with `elfcheck`.
ARM64 bundle staging and guest execution are scheduled for A3.

The `toolchain/c11` milestone measures the six `c11` cases. On both targets
the bundle's `cc` compiles and links the positive fixtures on the guest.
The runner compares their exit status and stdout with the staged `.expect`
files. The floating fixture checks four rounding modes, including narrowing
and long double arithmetic (x87 on x86-64, binary128 on ARM64), and checks `FE_INEXACT` and `FE_DIVBYZERO`.
The atomic fixture uses two threads for 256 release/acquire handshakes,
256 sequentially consistent store-buffering rounds and 512 aggregate
CAS updates through the bundle's `libbrt.a`.

The diagnostic case makes ten compile-only invocations from the constraint
manifest's guest subset and checks the exit status, exact located stderr and
absence of an output object. The six cases use the default 10-second
watchdog. ARM64 guest acceptance remains pending.

```bash
scripts/boot-interactive.sh --mode suite --suite toolchain --milestone toolchain/sysroot-oracle
```

## Hosted Rust runtime

`rust-host` is an opt-in suite. Name it explicitly in `--suite` to select it.
`userspace/programs/build.sh --arch ARCH --rust-host`
links the suite and its probes with `linker-hosted.ld`. The launcher stages them
and the read-only mmap fixture on the selected image's work copy.

`libc-surface/startup-order` spawns `/usr/libexec/breenix/rust-host/startup-probe`.
The probe returns from main through libc and reports the constructor, thread
destructor and process exit order over a pipe. The case requires the expected
sequence and exit status `0`. The probe also checks that `dl_iterate_phdr`
finds the load, TLS and unwind-index program headers of its executable.

`memory-limits` raises the soft stack limit to 8 MiB and recurses to 7 MiB on
the case's main thread. Seven pthreads with 8 MiB stacks touch one byte per
64 KiB across the 165,164,496-byte anonymous mapping. The 8 MiB stack sizes and
7 MiB recursion depth are stress-test inputs. `file-mmap` compares a read-only
private mapping of the deterministic 163,067,344-byte fixture with sequential
reads. The mapping sizes and thread count come from
[`toolchain/rust-host/x0/9.json`](../../toolchain/rust-host/x0/9.json).
The comparison took 27.279 seconds in R240 boot `20261124T103128Z-metal`.
Doubling that time gives 54.558 seconds, which rounds up to the named 60-second
watchdog. The other libc-surface cases use the 10-second default.

The three `unwind` cases spawn the hosted `unwind-probe` and require its pipe
output and successful exit. They check nested catches and destructor order, a
panic across a C frame compiled with unwind tables, and bitwise floating-point
round trips through C callbacks. R240 boot `20261124T160035Z-metal` measured
50 ms, 1 ms, and 1 ms in that order. Doubling those times and rounding up to
10 seconds gives the default watchdog for the three cases. The resulting
120 seconds of case allowances require 150 seconds with 25% reserve, within
metal's 420-second DONE deadline. ARM64 guest acceptance follows at A5.

`process-pipes-locks` uses a standalone probe that calls `posix_spawn` on
itself. It checks close-on-exec pipe descriptors, wait statuses for exit 3
and SIGTERM, and lock contention and acquisition after release for both
`flock` and `fcntl(F_SETLK)`. Pipe events order the two processes.

## Hosted Rust compiler

ARM64 QEMU stages the compiler and driver together with the tool-target
rlibs and both ARM target specifications. The compiler finds its driver through
`$ORIGIN/../lib`. The `rustc,dynamic` selection shares the interpreter
and the pinned libc in `/lib`. Set `BREENIX_RUSTC_PORT_BUILDS` to the
ARM K5 twin cache for a build. Keep the pinned libc outside the KD output
directory, at `shared-libc/libc.so` in that cache or in a file named by
`BREENIX_HOSTED_LIBC`. Staging checks its digest against both the hosted
libc pin and the K5 link record.

The minimum in [rustc.json](rustc.json) uses the free-frame floor of the
512 MiB ARM K4 boot. The host check adds page-rounded `PT_LOAD` frames
for each case to the retained whole-file DSO cache and a conservative
allowance for private copies of writable pages. It uses the pinned Mac
twin's peak RSS as a proxy for the guest compile, and keeps a quarter of
the projected free frames in reserve.

Set `BREENIX_ARM_K5_TWIN` to the built twin cache when running the
`test_arm_rustc_dynamic_stages_recorded_files` and
`test_arm_rustc_and_dynamic_fit_declared_guest_memory` host checks in
`tests/boot_interactive_qmp_test.py`. Build the ARM rustc and dynamic
artifacts first. Both checks run on the host without QEMU.

## E25 self-host diagnostic

D1 measures the time and scratch space needed to rebuild the Rust toolchain on the R240.
Select it explicitly with `--suite d1`, or as the last stage of
`--suite rustc,cargo,d1`. The diagnostic uses a Mac prebuilt for a disposable
test-root boot. Its measurements inform 25.8 and have no milestone score.

After the sequence reset, D1 mounts the E24 scratch companion at `/src`.
The companion holds the pinned workspace under `/src/toolchain`.
D1 shares rustc, Cargo, their tool-target sysroot,
both target specifications, bld, the Rust-ABI archive and the linker script
with the rustc and Cargo suites under `/usr/libexec/breenix/rustc`. Cargo
creates its empty registry and target directory under a new nonce on the
scratch companion, then reuses them through bobj, bas, bld, bar, bnm, bcc
and bmake in order. The staged companion contains the formatter's written
extents. Its free space takes no bytes on the wire.

Ruling 126 gives each Cargo process group 600 seconds. D1 kills the group
at the deadline and reports the timeout. A suite case has 10 more seconds
to reap and write its record. During that case the sequence watchdog honors
the case window and the normal process sweep, then returns to its usual
stall interval. A long build or a Cargo error is a diagnostic
finding. Each case writes its wall time, sampled peak RSS summed across the
process group, successful logical write bytes on the scratch mount, exit
status and any first error to serial as a `D1` JSON record. RSS samples can
miss short peaks and include shared pages in each member's count.

The Mac replay uses the same command constructor and the pinned Mac twin.
Its receipt includes the output hashes and the growth in retained scratch
bytes after each package. The fixture reserves four times that growth plus
128 MiB beyond its payload for transient files and filesystem overhead.
The target argument is the staged JSON path. The bare target name in
plan §5.5 selected the built-in target, and the Mac twin rejected the
JSON-built sysroot with E0461. ARM64 still needs hosted compiler and Cargo
artifacts, fixture replay and guest acceptance.

## Dynamic linking

Select `dynamic` explicitly on x86-metal or ARM64 QEMU. The launcher builds the
runner, interpreter, shared libc and fixtures with
`userspace/programs/build.sh --arch ARCH --dynamic`. The stager verifies each
file digest by reading it back from the test image. The metal build stores
the digests in `build.json` under `stagedFiles`.

The probe uses the hosted CRT, `libkd-probe.so` from its own directory via
`$ORIGIN`, and the shared `libc.so` from `/lib`. It checks
`AT_PHDR` against its own ELF header, `AT_ENTRY` against its entry symbol, and
`AT_BASE` against the mapped interpreter header and backing file. A second
link names an absent interpreter and the runner checks that `execve` returns
`ENOENT` in the original caller with no child. The relocation probe checks
the target's X2 values and TLS descriptor, then checks that a spawned thread
starts with a distinct zeroed 48-byte TLS block. On AArch64 it checks the
TLSDESC result against TPIDR_EL0 in both threads. The panic probe catches a
Rust panic across a DSO boundary and checks that the DSO cleanup ran.

The original KD plan set these provisional R240 allowances.

| Case | Predicted R240 time | Provisional allowance |
|---|---:|---:|
| `interp-runs-program` | 2 s | 60 s |
| `missing-interp-fails` | 1 s | 60 s |
| `dso-relocs-and-tls` | 2 s | 60 s |

Each positive case loads two small DSOs and performs a bounded set of
comparisons, with one thread creation and join in the TLS case. The negative
case ends during interpreter lookup.

## Developer SDK

`sdk` measures the Developer SDK effort in `docs/efforts/path.json`: our own applications
build outside the kernel tree against a packaged toolchain, headers and libraries, and run
here. Its 106 cases cover five categories, one per milestone: `toolchain` (22), `c-app`
(25), `rust-app` (22), `install` (20) and `templates` (17).

The suite has a host side, `scripts/sdk-suite.py`, which runs before the boot, offline.
It builds the SDK with `scripts/build-sdk.sh` from a clean checkout (a fresh local clone,
detached at the commit) into a prefix outside the checkout. It builds it a second time from
a clone at another path to compare the two, and checks the toolchain. Then it deletes the
clones and copies each test app in `userspace/sdk-suite/apps` into a fresh directory with
no path into the checkout. It builds each app with nothing but the SDK, in an environment
holding only the SDK's `bin`, the Rust prerequisites (cargo and rustup), the system's own
directories and a home directory of its own. Given a disk image (a copy), it stages what it built
under `/usr/local/sdk-suite` and installs apps onto the image with the SDK's disk tool.
It then follows the quick start onto the same image, and writes one record per host step,
`/usr/local/sdk-suite/host/<category>/<case>`, reading `PASS` or `FAIL <reason>`. Its
build results are cached outside the checkout by commit, architecture and the script
itself, so `scripts/sdk-suite.py --arch aarch64` run beforehand leaves only the staging
to the boot. `scripts/boot-interactive.sh --mode suite --suite sdk`,
`./run.sh --parallels|--vmware --suite sdk` and the x86-64 gate run it on their copy of
the disk; nothing else in a build or a boot depends on it.

`/sbin/suite-sdk` reports the records of host steps and runs the staged and installed
programs. Each runs in a scratch directory of the case's own with the environment
`PATH=/usr/local/bin:/usr/bin:/bin`, `HOME=/tmp`, `SDK_SUITE_VAR=sdk value`. The case
compares the exact standard output and exit status, which the test apps' sources fix and
which they print on Linux and macOS too. A program or record that is not on the disk fails
its case with the host step's reason, so before the SDK exists the cases fail, saying
which piece is missing, and do not skip. `install/runs-path` finds programs by bare name through
`env`, and `install/runs-shell` through `sh -c`.
`tests/suite_manifests.rs` checks that each record the harness writes names a manifest
case and that the guest reads exactly those records.

The SDK the suite measures:

- **Build.** `scripts/build-sdk.sh --prefix DIR` builds the whole SDK for both arches from a
  checkout, without the network; it takes the pinned Rust fork from
  `BREENIX_RUST_FORK_LIBRARY` as `userspace/programs/build.sh` does. Two builds of one commit
  from different directories are byte-identical, and no SDK file names the checkout, the
  build's directories or the builder's home.
- **Layout.** `VERSION` is one line, `breenix-sdk <version> <40-hex commit>`. `bin/` holds
  `aarch64-breenix-cc` and `x86_64-breenix-cc` (C compile and link drivers over clang and
  lld, static, against Breenix's clean-room libc), `aarch64-breenix-cargo` and
  `x86_64-breenix-cargo` (cargo for Breenix's targets with the SDK's prebuilt std; a
  project's `libbreenix = "0.1"` dependency resolves to the SDK's own copy, offline),
  `breenix-image`, `breenix-new` and `breenix-build`. Each tool's `--version` first line names
  `breenix-sdk`, its arch where it has one, and the commit. The SDK ships a `libc.a` for
  each arch's C programs (x86_64's with the SysV SSE float ABI), a second x86_64 `libc.a`
  with the soft-float ABI of x86_64 Rust inside its Rust sysroot, each archive for one machine,
  a `libstd-*.rlib` per Breenix target (every sysroot rlib carrying bitcode, so an app may
  build with `lto = true` or `"thin"`), rustc target specs (`os` breenix) in
  `share/breenix-sdk/targets/`, the commit's `rust-fork.toml` in `share/breenix-sdk/`, and
  the quick start as `share/doc/breenix-sdk/quick-start.md`. A compile reads headers only
  from the SDK and the compiler's own resource directory. Nothing in it is musl-, glibc- or
  any other libc's code, and no archive defines compiler_builtins' libm math (a port of
  musl's libm, which `scripts/libc-clean-archive.py` removes from `libc.a` and the pinned
  fork never builds into std) or holds its module or source paths in rlib metadata, bitcode
  or data. A copy of the SDK in another directory still works. The SDK's bytes depend only on
  the commit: its build takes no cargo or rustc setting from the builder's cargo home,
  environment or the directories above the build root.
- **Disk tool.** `breenix-image install --image IMG [--mode OCTAL] [--name NAME] FILE` puts a
  program at `/usr/local/bin/NAME` (default: the file's name), owned by root with mode 0755
  unless `--mode` says otherwise, creating `/usr/local/bin` (0755, root) if needed and
  replacing an installed program of that name. It refuses a program built for an
  architecture other than the disk's. `breenix-image remove --image IMG NAME` takes one off
  and fails for a name that is not installed; `breenix-image list --image IMG` prints the
  installed names, one per line, sorted. The disk stays clean for `e2fsck -fn`.
- **Templates.** `breenix-new --list` names the templates, at least `c`, `rust` and
  `rust-no-std`. `breenix-new TEMPLATE DIR` makes a project in a new directory, named for
  the directory, and refuses a directory that already holds files. In a project,
  `breenix-build --arch ARCH` builds it unchanged and prints the program's path as its last
  line; the program prints `hello from <project>` and exits 0.
- **Quick start.** `docs/sdk/quick-start.md` has fenced blocks whose info strings are
  `sh quick-start` (commands), `breenix quick-start-run` (the one command line a user types
  in Breenix) and `text quick-start-output` (what that prints). The harness runs the `sh`
  blocks in order as one `bash -euo pipefail` script, literally, in an empty directory with
  an empty home. The environment gives `BREENIX_SDK` (the SDK's directory), `BREENIX_IMAGE`
  (the disk image to install onto) and `BREENIX_ARCH`, and a `PATH` without the SDK's `bin`.
  The guest then runs the command line through PATH and compares its output.

The harness takes about a second without an SDK. With one, it builds the SDK twice and the
apps once per run of a new commit. Each SDK build gets an hour, each app or template build 15
minutes, and each tool call two minutes.

```bash
scripts/sdk-suite.py --arch aarch64        # optional: build and check ahead of the boot
scripts/boot-interactive.sh --mode suite --suite sdk
./run.sh --parallels --suite sdk
./run.sh --vmware --suite sdk
# From tools/breenix-runs:
swift run breenix-runs run x86 --mode suite --boots 1 --suite sdk --sha <pushed-sha>
```

## BreenGL graphics library

`breengel` measures the BreenGL effort in `docs/efforts/path.json`, the first of the four GUI
efforts in `docs/gui/plan.md`. Its 380 cases cover sixteen categories in fourteen milestones:
`raster` (40), `text` (37), `font-parser` (22), `inflate` (21), `bmp` (9), `png-decode` (31) and
`png-encode` (7) (the images milestone), `widgets` (23), `text-entry` (19), `icons` (12),
`windows` (39), `isolation` (38), `composition` (27), `events` (32), `scanout` (15) and `panel` (8).
The contract the cases cite is `docs/gui/breengel.md`; each failure message names the section it
checks.

Library cases run in the suite's own process. Surface cases draw into memory that has a
`PROT_NONE` guard page after the last row and a sentinel in front of the first row and in every
row's padding, and check them. A call that can crash or run away (extreme coordinates, malformed
fonts and images) runs in a forked child with a deadline, so the case names the call and how it
failed. Expected pixels come from the contract's literal tables and formulas, typed into the
suite by hand; from fixtures the suite builds from those tables (TrueType fonts, BMP files); from
tables extracted from the pinned DejaVu fonts at authoring time by an independent parser
(fontTools); or from a lower layer whose own cases certify it (the 5×7 font, drawing expected
labels). A global allocator wrapper counts allocations, so "rejected before any allocation" is
measured in the guest.

A case whose layer does not exist fails naming the missing piece, and none skips; the GUI suites
may not call `skip` (`tests/suite_manifests.rs`). The kernel window interface is system call 414
and the suite-mode test controls 415 (contract sections 17 and 21): window, isolation,
composition, event and scanout cases probe `window(VERSION)` and fail naming the interface while
it is absent, and once it answers, any case whose checks are not yet written fails saying so, so
no case passes because a layer is missing. Five cases have the 20-second allowances plan section
19 names: `font-parser/corpus`, `inflate/byte-split`, `png-decode/independent-fixtures`,
`windows/churn` and `composition/present-rate`. The gate timeout is the plan's 900 seconds.

```bash
scripts/boot-interactive.sh --mode suite --suite breengel
./run.sh --parallels --suite breengel
./run.sh --vmware --suite breengel
```

## GPU rendering

`gpu` measures the GPU rendering effort in `docs/efforts/path.json` against its contract,
`docs/gui/gpu.md`: one category per milestone, in build order, `device` (12), `submit` (22),
`readback` (19), `textures` (19), `profile` (22), `pipelines` (26), `isolation` (25),
`present` (16) and `performance` (9), 170 cases. Its targets are ARM64 QEMU, Parallels and
VMware and native x86-metal (`docs/gui/gpu.md` section 1.6.4). The metal image
installs the same `/sbin/suite-gpu`. M8.1's `gt710/core` host category measures
its initial admission-only producer separately from full GPU acceptance;
see `docs/gui/gt710-core-acceptance.md`.

<!-- claim-lint:ok: the flag names are checked by tests/suite_sequence_test.py. -->
Select it by name with `--suite gpu` on x86-metal; `--suite all` excludes it with an explicit
admission reason until native CAPS reports `ADMITTED` at milestone 8.7.

The suite is written ahead of the layers it measures. Each case names the layer it needs and
the build step that supplies it, asks syscall 416's VERSION op, and until that layer exists
fails with what the kernel answered, for example `missing READBACK and record v2 (G2):
syscall 416 VERSION returned ENOSYS`. Once VERSION answers, a case whose check is not written
yet fails saying so. No case skips. `device/version` is already its real check. Each lane
writes its category's checks from the contract, in their own commits, before the code they
measure. Cases judge device readbacks against in-suite formulas and literal tables, or
`libgfx-ref` output for the coverage-span cases (contract section 1.10), never against BGL
or the kernel. CPU reference output is only an oracle; the GPU draws the scene.

ARM64 QEMU boots of this suite use the GL QEMU (`--gpu-gl`; `docs/gui/qemu-gl.md`), whose
host renderer attestation is judged after the VM stops: a boot whose guest never creates a
VirGL context has no attestation, and the launcher fails it on that account even when the
suite's own verdict is complete.

```bash
scripts/boot-interactive.sh --mode suite --suite gpu --gpu-gl --gate-timeout 900
./run.sh --parallels --suite gpu --gate-timeout 900
./run.sh --vmware --suite gpu --gate-timeout 900
```

## Window manager

`window-manager` begins E18 with 82 runnable baseline cases in thirteen populated categories:
`input-core`, `input-devices`, `startup`, `composition`, `stacking`, `focus`, `pointer`,
`geometry`, `lifecycle`, `recovery`, `clipboard`, `liveness` and `performance`.
Incomplete milestones also measure empty `*-remaining` categories; the
[scope ledger](../gui/window-manager-suite.md#baseline-scope-and-incomplete-milestones)
lists the unwritten plan cases, which block acceptance through planned categories.
Its executable is `/sbin/suite-window-manager`; `wm-client_test` is an independent GPU
client, installed by the normal image layout. The [observation and transport contract](../gui/window-manager-suite.md)
describes the literal expectations, input and clipboard operations, completion receipts
and negative controls. Missing E18 layers fail with their specific operation or endpoint.

The cases start the installed bwm. The suite defers its
score panel until the end so it cannot overwrite a measured desktop. Full physical
scanout and native completion records judge composition; client event logs judge routing.
Production init desktop is used for supervision cases. QMP requests are input transport,
and a successful host send cannot pass a case. The production-completion driver cases
remain nonpassing until their replay path, input stream and real client delivery work.
The manifest is the normal Vigil and suite-sequence input and requires a 3D GPU.

Inside E18, run ARM64 QEMU with GL and its window open:

```bash
scripts/boot-interactive.sh --mode suite --suite window-manager --gpu-gl --display --gate-timeout 1800
```

The normal mac-boot queue and Vigil registration apply. The plan's named case allowances
cover the fixed performance and stress workloads; other cases retain ten seconds.

## Users & permissions

`users` measures the users effort in `docs/efforts/path.json` against `docs/users/design.md`.
Its `kernel-checks` milestone's categories have cases: `credentials` (7), `files` (15),
`sticky` (7), `setid-exec` (8), `signals` (5), `proc-dev` (22), and `umask` (4), 68 cases. The
layout category has 5 cases, and accounts has 18 cases covering the library and
installed administration tools ([account protocol](../users/accounts.md)).
The login milestone's `login` (9) and `ssh` (7) and the admin milestone's `su` (7) and `sudo`
(10) categories run the installed getty, login, su, sudo, passwd, sshd and bssh as per-case
accounts ([logins and administration](../users/login.md), "The users suite's categories").
The operator-login milestone's `operator` category (6) is host-run on the persistent install
(design section 5); its cases are below.

On the R240 the `ssh` category's `openssh-operator` and `openssh-root-refused` cases are answered by
the boot host's OpenSSH. The boot loop stages the operator's account name and public key on a users
suite boot's test root; run the answering runner on the boot host while that boot runs:

```sh
python3 ~/.local/share/breenix-metal/metal-run boot --mode suite --suite users --milestone users/login --branch BRANCH --sha SHA
python3 ~/.local/share/breenix-metal/users-hostssh --boot ID
```

Each case prints `SUITE users HOSTSSH ssh/<case> seq=<n> try=account|root addr=<address> port=22
user=<account> fp=SHA256:<fingerprint>`. The runner scans the host key, requires the fingerprint
this boot printed, and pins it with strict host-key checking; it then requires a deliberately wrong
pinned key to fail verification (`try=account`) or root to be refused with the operator's key
(`try=root`), and logs in as the account to run `report <what it saw>`. Its transcript is
`users-hostssh.json` in the boot's private store. Each case has 30 seconds (a named allowance) and
fails when no login arrives; a target whose boot loop stages no operator account fails both until
the catch-up gives it a host client.

On ARM64 QEMU, `scripts/boot-interactive.sh` stages the same public-key fixture and runs the answering
client automatically for users suite boots and the ssh category. Set `BREENIX_USERS_SSH_IDENTITY` to the
boot host's noninteractive Ed25519 private key; `BREENIX_USERS_SSH_USER` optionally supplies its non-root
account name. The private key stays on the host. A localhost-only QEMU forward reaches the guest's
port 22; the client retains the serial fingerprint pin, deliberately wrong key and root-refusal checks.
The boot's private output directory contains `users-hostssh.json` with the real OpenSSH transcript.

The suite runs as root. A case that needs another identity forks a child that becomes a
fixture account (its supplementary groups, then setresgid and setresuid, then a refused
setuid(0)) and reports through a pipe. The fixture accounts are ua 2001 (in group ug 2100),
ub 2002 and uw 2003 (in wheel, 10); test images list them with locked passwords and homes under
`/etc/breenix/test-users`, and the kernel-checks cases use their IDs. Set-ID cases copy `/usr/local/test/bin/users-exec_test`
(`userspace/programs/src/users_exec.rs`), which has no Rust `main`, so the standard library's
start-up does not reopen closed descriptors before the program reports them. A refusal case
whose refusal could have an unrelated cause (a missing file, device or network stack, or a
search check in the path) also shows the operation succeeding for an identity the rule allows. `credentials/orphan-thread-not-root` arms the
kernel's `cred-orphan` test point (32) for its own thread. `setid-exec/nosuid-home-ignored`
writes under `/home`, which is the home filesystem where one is mounted and the root
filesystem's directory otherwise; the kernel gives `/home` its `nosuid,nodev` options in both
cases, and `proc-dev/home-nodev-device-eacces` makes its device node there.
`proc-dev/net-alias` and `proc-dev/net-arp` work on the alias `eth0:kg` in a documentation network
(RFC 5737) and remove it, so the address a target is reached through stays. `proc-dev/net-dhcp` only
reads the lease. `--case net-config` selects `net-interfaces`, `net-alias`, `net-proc`, `net-arp`,
`net-dhcp`, and `proc-dev/spawn-arguments`.
`--case net-raw` selects the three `icmp-` cases, `proc-dev/socket-options`, and `proc-dev/tcp-urgent`;
`--case net-raw-errors` selects `icmp-errors` and `tcp-urgent` alone.
`--case net-needs` selects `net-rename`, `net-multicast`, `net-pmtu`, `net-packet`, and `net-tunnel`.
`--case net-needs-eth0` selects `net-pmtu` and `net-packet` alone, the two that wait for `eth0`'s lease.
`proc-dev/net-rename` takes `lo` down for its renames and brings it back up as `lo`, also after a run
that left it renamed; no case renames `eth0` or takes it down. `proc-dev/net-multicast` removes the
group it adds. `proc-dev/net-pmtu` sends UDP datagrams, some as fragments, to a documentation address
(RFC 5737), and `proc-dev/net-packet` sends one ARP request for the default gateway.
`proc-dev/net-tunnel` names only `tunl0`, which is not an interface, so no request reaches `eth0`'s DHCP client.
`--case net-ipv6` selects the four `inet6-` cases and `net-multicast`. `proc-dev/inet6-neighbor` sends neighbor
solicitations for one link-local address nobody has. The four set `ping_group_range` and put
back what it was.
`--case password-groundwork` selects `layout/greeter` and the cases in
`accounts`, `su`, `sudo`, and `login`. It boots a disposable ext2 image made by
`tools/account-staging/stage-greeter.py`, which removes the greeter rows from the
live account files and keeps them in `/usr/share/factory/etc`. The scorer then
requires init's `[etc-reconcile] restored factory account rows:` line naming the
greeter in passwd, group, and shadow.
`icmp-raw` sends an echo request to the default gateway, and `icmp-errors` sends probes to a
documentation address (RFC 5737) with a time to live of 1, which the gateway must report.
`icmp-datagram` and `icmp-errors` set `ping_group_range` and put back what it was.
`--case mounts` selects the five `mount-` cases. Each mounts tmpfs on a scratch directory under
`/tmp` and unmounts it, so no mount outlives its case.

`--case disks` selects the three `disk-` cases. They only read: they open the nodes read-only, and ask
for a write open only where `O_EXCL` has already shown that the disk is in use.

`proc-dev/window-other-eperm` uses the window operations, which only ARM64 has; on x86-64 it
shows a user's window operations refused (EINVAL): the x86-64 framebuffer call accepts only
operations 6 and 32.

```bash
scripts/boot-interactive.sh --mode suite --suite users
python3 ~/.local/share/breenix-metal/metal-run boot --mode suite --suite users --milestone users/kernel-checks
python3 ~/.local/share/breenix-metal/metal-run boot --mode suite --suite users --milestone users/admin
```

A users suite boot runs the binary's 110 cases; its verdict leaves `operator` to the persistent boot. Each
milestone's selector scores its own categories, and `users/operator-login` is scored on the persistent boot:

```sh
python3 ~/.local/share/breenix-metal/metal-run install-persistent --branch BRANCH --sha SHA
python3 ~/.local/share/breenix-metal/metal-run boot --persistent
python3 ~/.local/share/breenix-metal/server-suite --boot ID --sha SHA --milestone users/operator-login
python3 ~/.local/share/breenix-metal/metal-run stop ID
```

The runner reads the site's `OPERATOR_USER`, `OPERATOR_UID`, `OPERATOR_SSH_PUBLIC_KEY` and `OPERATOR_PASSWORD`
(the operator's own password, host-only, whose hash `install-persistent` stages as `OPERATOR_PASSWORD_HASH`), and the
console account for root's steps. As root on the SOL console it reads this boot's protected sshd log and pins the
host key from it, as the server suite does. Its cases:

- `account`: over OpenSSH as the operator, `/etc/passwd` names the site's uid as uid and gid, `/home/<name>` and
  `/bin/bsh`; the account's own group has that gid; `wheel` lists it; the home and `~/.ssh` are the account's at
  0700 and `authorized_keys` at 0600, holding every site key, including numbered public-key fields
  (compared by SHA-256, so no key reaches the transcript). <!-- claim-lint:ok: #2280 scripts/metal/server-suite Operator.case_account requires the digest of each configured key. -->
- `ssh-id`: `id` shows the site's uid with the account's name as uid and gid, and the groups are exactly the
  account's own and `10(wheel)`. The shipped `%wheel ALL=(root) NOPASSWD: ALL` rule (#3196) makes `sudo -n id -u`
  print `0`. <!-- claim-lint:ok: scripts/install-layout.sh ships the rule. -->
- `sudo-n-refused`: `sudo -n true` exits 1 with `a password is required` for the password-rule account (below).
- `sudo-password-root`: in an interactive OpenSSH session as the password-rule account, `sudo id` asks for that
  account's password; typed, it shows `uid=0(root) gid=0(root)`.
- `root-ssh-refused`: OpenSSH as root with the operator's key fails publickey authentication, and root's console
  listing of `/root/.ssh` shows no `authorized_keys`.
- `console-challenge`: once root has logged out, the operator logs in on the SOL console, answers
  `print("metal-login-ok", 6*7)`, and reads the screen check with `sudo -n` and no password. Then the
  password-rule account logs in after a refused wrong password, `print("metal-login-ok", 6*7)` answers
  `metal-login-ok 42`, `sudo cat /proc/fbcon/check` with its password shows `fbcon check: shadow and screen
  identical` and `fbcon row: metal-login-ok 42`, and logging out brings back a login prompt.

The operator is in wheel, so its sudo does not prompt. The password cases therefore need another account. On first
use the runner creates a non-wheel `pwrule<hex>` account through the operator's passwordless sudo. It sets a random
password through `passwd`'s terminal prompt and authorizes the probe's temporary key for it. It then puts
`pwrule<hex> ALL=(root) ALL` (no `NOPASSWD`) at the top of `/etc/sudoers`, under a fixture comment that names the
account. Cleanup removes exactly those two lines, matched as whole lines, and then removes the account with
`userdel -r`. If a line naming the account was changed, cleanup reports it and leaves the policy alone. Each policy
write renames over the file only if it still holds the bytes the change was computed from; otherwise the runner
starts again from the new contents, and after three attempts it reports and leaves the file untouched. The
runner does not hold visudo's lock, which would have to last across two SSH commands. A policy that still holds the
fixture comment refuses the run. <!-- claim-lint:ok: tests/server_operator_sudo_test.py covers the rule and its removal. -->

Its records are `users-operator.json`; the score also needs the sshd host-key record and the challenge's lines in
the capture.

### Server console input

The server suite's host-run `console-input/long-line` case measures the live SOL
receiver on a persistent boot with `server-suite --milestone server/console-input`.
It submits 288-, 1024- and 4095-byte commands to bsh, then a canonical reader checks
SHA-256 of a 4095-byte payload. An accepted canonical block must echo before the next is sent. Overflow
rings BEL while discarding further ordinary input; the case checks the bell,
erase, kill-line and newline recovery.
The shared discipline is also measured by terminals `termios/canonical-limit`,
and signals `waits/console-read-signals` observes blocked console and VT readers
before sending TERM (default, ignored, caught and restarting) and KILL.

## Disk write test

`disk-write_test` writes through the disk and partition nodes. It is no suite case, because suites run on
machines whose disks hold real data: it runs alone, on ARM64 QEMU, and writes only to a disk that begins
with the mark `scripts/disk-write-scratch.sh` puts on a new image.

```bash
scripts/disk-write-scratch.sh "$TMPDIR/disk-write.img"
scripts/boot-interactive.sh --mode program --program /usr/libexec/breenix/disk-write_test --scratch-disk "$TMPDIR/disk-write.img"
```

It checks writes inside and across sectors and at the end of the disk, `BLKROSET`, a partition table it
writes and reads again with `BLKRRPART`, the exclusion between an open for writing and a BreenFS partition
mounted from the same disk, in both orders, and the counts of `/proc/diskstats`, where `readv` and
`writev` are one request each. Each check prints a
`DISK-WRITE PASS` or `DISK-WRITE FAIL` line, and the program's exit status is the verdict.

## GT 710 firmware display

The x86 E19 effort's first two milestones use the host-run `gt710` suite,
`scripts/metal/gt710-suite`. Its `firmware` category has two cases for the mode
and framebuffer's PCI owner; `device` has three for identity, resources and
the firmware framebuffer claim. The [E19 contract](../metal/gt710.md) describes
the required records and completed-capture scoring. The third milestone uses
the host-run `console/acceptance` case: the same capture must pass those GT 710
reporting categories, screen/font read-back and E16's complete 89-case `console`
suite, including its memory reclamation record.

Filesystem categories may declare `"root": "breenfs"`. The guest emits `SUITE filesystem ROOT <fs>` before its cases; the verdict requires exactly one valid declaration and scores that category only on the named root. The default ext2 run omits the category.

### C++ runtime suite

`cxx-runtime` is opt-in: select it explicitly with `--suite cxx-runtime`. It runs
three hosted C++ probes for static initialization order, guarded initialization
across eight threads, and containers with threads. The suite and probes are staged
only for a selected test image. R240 boot `20261124T191342Z-metal` measured 12 ms,
20 ms and 20 ms, in that order. ARM64 HVF QEMU boot `20261127T032459Z-qemu-29851`
passed 3/3 cases in 4 ms, 5 ms and 4 ms, with memory reclaimed PASS.
Under E25 ruling 81, doubling the larger per-case time across the two targets
and rounding up to 10 seconds gives the default watchdog for each case.
The 30 seconds of case allowances need 37.5 seconds with 25% reserve, within
metal's 420-second DONE deadline.

For x86 metal, use the Mac prebuilt image path
and set `BREENIX_CXX_RUNTIME_BUILDS` to the directory holding the per-architecture
K3 runtime builds; the ordinary Linux metal builder cannot run the Mac toolchain.
