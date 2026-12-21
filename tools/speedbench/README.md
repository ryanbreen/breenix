# Paired command benchmarks

Start on macOS with Python 3.11+, Bash 5, Docker, the repository Rust
toolchain, and the matching Linux musl target. Run from the repository root.
Linux uses the immutable bcapture image in the xz suite's ORACLE. Set
`BCAPTURE_LINUX_IMAGE` to the full image ID for another build of that oracle.

```sh
nice -n 15 python3 tools/speedbench/bench.py corpus
python3 tools/speedbench/bench.py list
~/.claude/tools/deploy-lock.sh run breenix-speedbench-mac -- nice -n 15 python3 tools/speedbench/bench.py run --host linux --smoke --out target/smoke
~/.claude/tools/deploy-lock.sh run breenix-speedbench-mac -- nice -n 15 python3 tools/speedbench/bench.py run --host linux --rows sort-words sort-words.single --out target/selected
```

Use a fresh output directory. Omit `--rows` to run the catalog. Smoke checks
three pairs per row and writes verification counts to `table.md` and
`results.json`. It discards timings, does no ranking, and supplies no release
evidence. A failure leaves an error record and makes the run fail.

## Inputs and commands

[speedbench-rows.tsv](../../scripts/speedbench-rows.tsv) lists the rows in run
order: the codec and grep rows, the commands, the startup rows, their arguments,
and the verification rules. Wonderland's release page scores the rows of its own
copy of that file. [workloads.py](workloads.py) reads it and holds the top 40 in
tier order and each command's owning crate. Linux uses absolute
reference paths, including `/usr/bin/gawk` for awk. Native runs prefer GNU
tools installed under their g-prefixed names. Other native references are
informational. The cross-mount move, ps, and df require the container.

Build the cache once per series. The default directory is
`~/Library/Caches/breenix/speedbench/v4` (v3 caches hold the retired BusyBox input). Pass `--cache PATH` before the
subcommand to keep a separate series outside the checkout. Supply a cached
release ELF with `corpus --kernel PATH` to avoid rebuilding it.

The v2 inputs remain the kernel, an opaque ustar stream of the tracked userland Rust sources,
16 MiB of random bytes (seed 472), 32 MiB of tracked kernel Rust source,
and three 24-million-byte inputs (hex, DNA, and decimal pairs, seed 507).
[corpus_v3.py](corpus_v3.py) uses seed 534 for the access log, CSV, sorted
and unsorted identifiers, signed numbers, mixed scripts, binary data,
edited source, and directory fixtures. The image packs the trees, including
the edited copy, and prepares the checksum list. NUL-delimited files supply
argument vectors without shell expansion. The report records input and
binary hashes, the image ID, package versions, locale, and thread settings.

The xargs batching workload sets no command buffer size. The common wc
child prints a total per batch, so the byte comparison also checks that the
default batch boundaries agree. The one-child-per-name workload runs echo.
On Linux the worker also counts the new processes, because a candidate can
print the names itself.

## Verification

Both sides share a worker, a local filesystem, and regular-file output.
The worker checks the initial result, the warm pass, and each sample.
It requires the declared exit status, including differences for diff and
cmp.

Before a sample the worker rebuilds the scratch directory from the
read-only cache, opens the input, and removes the previous output. Between
the two clock reads it starts only the command. A startup sample adds the
Bash loop around its 500 invocations, the same loop for both sides.

* Standard output must still be the file the worker opened, with one link.
* Exact checks compare bytes. Both additional files for tee must hold the
  same bytes, and each must be a regular file of its own: its link count and
  inode show a link to the input or to the other output.
* Unordered records must end with their delimiter. They are then sorted
  bytewise with duplicates retained. The wide find row uses NUL delimiters.
* A command that only reads must leave inodes, sizes, modes, modification
  times, and change times alone in the whole scratch directory.
* Mutating commands compare paths, types, modes, link counts, owners,
  lengths, link targets, modification times, and file hashes. A time inside
  the run counts as new, and the other times must match exactly. The touch
  rows, the archive copy, and the cross-mount move also compare access
  times. The move uses a second tmpfs.
* Those commands also compare where each file came from. The worker records
  devices and inodes before the run and names the path that held each. A
  move within one filesystem must keep its source's inode, and a copy must
  have a new one.
* Default stat output holds inodes and change times, so the reference
  describes the same files again right after the sample.
* Codec streams must cross-decode to the original bytes. Decoder rows
  consume the same reference stream. Each tar writer's output must unpack
  with the other reader to exactly the original files, and its verbose
  member list must match the reference's archive.
* Each startup sample runs 500 invocations. Check ps headers, process
  counts, and the rows for the worker and ps itself. Dates are plain
  decimal, in order, and inside the invocation window. Temporary names must
  match the new files, which are empty, private, and the only ones created.
  Each mkdir and mv invocation has its own name, and the result is checked
  as a tree. The remaining rows compare bytes, and env excludes the
  executable path in `_`.

A row whose reference leaves no evidence is an error. `true-startup` is the
one exception, because an immediate successful exit is its whole job.

[test_hostile.py](test_hostile.py) keeps the candidates that once passed:
commands that exit at once, skip the children, truncate the input, drop the
last delimiter, add an archive member, lose a time or mode, link an output
to the input, or copy a file instead of renaming it. It runs an
immediate exit against the whole catalog in the pinned image, and the named
candidates both there and natively. The reference must pass the same rows.

## Sittings

Reserve the sitting lock, pause competing work, and resume it afterwards.
The one-minute load limit is 9 before building and before each row. The
container checks memory and tmpfs capacity before the run. The driver
builds only the selected release commands and checks the native Cargo
closure before executing it.

Scored rows use 15 seeded, interleaved pairs by default. The wall estimate
is the median of within-pair quotients. Its percentile interval uses 10,000
bootstrap draws with seed 466. Samples are whole microseconds, and both
decisions compare integers, so exactly 1.10 and 1.20 stay inside their bars. An interval crossing either decision boundary
triggers one more batch of 16 pairs. CPU uses user plus system time and is
unavailable if a reference sample is below clock resolution. Raw measurements and
unrounded decisions are in `results.json`. Single-thread sort and xz
variants are diagnostic.

Release requires the upper endpoint to be at most 1.20 and output at most
101% of reference size. A median above 1.10 with a lower endpoint above
1.00 enters the work list independently. Each row names the crate whose code
the workload runs. That can be the command itself: sort compares keys in
its own crate. Startup rows belong to the command's main. Group the rows by
that crate and sum the natural logarithm of the lower endpoint weighted by tier
(3, 2, or 1). Groups with a release miss come first.

For attribution only, build [diagnostic.Dockerfile](diagnostic.Dockerfile)
from a local tag of the same oracle and record its immutable ID. The
diagnostic label prevents selection for scored runs.

```sh
nice -n 15 docker build --pull=false -f tools/speedbench/diagnostic.Dockerfile -t breenix-speedbench-diagnostic:h0 --iidfile target/diagnostic.id tools/speedbench
nice -n 15 python3 -m unittest discover -s tools/speedbench
```
