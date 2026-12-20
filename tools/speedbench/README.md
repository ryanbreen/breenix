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

[workloads.py](workloads.py) lists the top 40 in tier order, the commands
added for startup, the arguments, and the verification rules. The original
codec and grep rows live in [bench.py](bench.py). Linux uses absolute
reference paths, including `/usr/bin/gawk` for awk. Native runs prefer GNU
tools installed under their g-prefixed names. Other native references are
informational. The cross-mount move, ps, and df require the container.

Build the v3 cache once per series. The default directory is
`~/Library/Caches/breenix/speedbench/v3`. Pass `--cache PATH` before the
subcommand to keep a separate series outside the checkout. Supply a cached
release ELF with `corpus --kernel PATH` to avoid rebuilding it.

The v2 inputs remain the kernel, an opaque decompressed BusyBox tar stream,
16 MiB of random bytes (seed 472), 32 MiB of tracked kernel Rust source,
and three 24-million-byte inputs (hex, DNA, and decimal pairs, seed 507).
[corpus_v3.py](corpus_v3.py) uses seed 534 for the access log, CSV, sorted
and unsorted identifiers, signed numbers, mixed scripts, binary data,
edited source, and directory fixtures. The image packs the trees, including
the edited copy, and prepares the checksum list. NUL-delimited files supply
argument vectors without shell expansion. The report records input and
binary hashes, the image ID, package versions, locale, and thread settings.

The xargs batching workload pins the command buffer to 120 KiB on both
sides. Default buffer sizes differ between runtimes (#4235), which changes
where the common wc child writes totals. Compare the entire output,
including those totals, byte for byte.

## Verification

Both sides share a worker, a local filesystem, and regular-file output.
The worker checks the initial result, the warm pass, and each sample.
It requires the declared exit status, including differences for diff and
cmp. Input staging, restoration, and verification are outside the timer.

* Exact checks compare bytes, including both additional files for tee.
* Unordered records are sorted bytewise with duplicates retained. The
  wide find row uses NUL delimiters.
* Mutating commands start with a fresh directory. Compare paths, types,
  modes, lengths, link targets, and file hashes. The fixed-time touch row
  also checks modification times. The cross-mount move uses a second tmpfs.
* Codec streams must cross-decode to the original bytes. Decoder rows
  consume the same reference stream. Each tar writer's output must unpack
  with the other reader to the original tree.
* Each startup sample runs 500 invocations. Check ps headers and process
  counts, date values against the invocation window, and temporary names
  against newly created files. The remaining rows compare bytes. The
  rename alternates directions, and env excludes the executable path in
  `_`.

## Sittings

Reserve the sitting lock, pause competing work, and resume it afterwards.
The one-minute load limit is 9 before building and before each row. The
container checks memory and tmpfs capacity before the run. The driver
builds only the selected release commands and checks the native Cargo
closure before executing it.

Scored rows use 15 seeded, interleaved pairs by default. The wall estimate
is the median of within-pair quotients. Its percentile interval uses 10,000
bootstrap draws with seed 466. An interval crossing either decision boundary
triggers one more batch of 16 pairs. CPU uses user plus system time and is
unavailable if a reference sample is below clock resolution. Raw measurements and
unrounded decisions are in `results.json`. Single-thread sort and xz
variants are diagnostic.

Release requires the upper endpoint to be at most 1.20 and output at most
101% of reference size. A median above 1.10 with a lower endpoint above
1.00 enters the work list independently. Group those rows by the owning
crate and sum the natural logarithm of the lower endpoint weighted by tier
(3, 2, or 1). Groups with a release miss come first.

For attribution only, build [diagnostic.Dockerfile](diagnostic.Dockerfile)
from a local tag of the same oracle and record its immutable ID. The
diagnostic label prevents selection for scored runs.

```sh
nice -n 15 docker build --pull=false -f tools/speedbench/diagnostic.Dockerfile -t breenix-speedbench-diagnostic:h0 --iidfile target/diagnostic.id tools/speedbench
nice -n 15 python3 -m unittest discover -s tools/speedbench
```
