# Paired command benchmarks

Run from the repository root on macOS with Python 3.9+, Bash 5 on PATH,
the repository Rust toolchain, the matching Linux musl target, and Docker.
Use the bcapture image recorded in the xz suite's ORACLE. For another local
build of `tools/bcapture/linux.Dockerfile`, set `BCAPTURE_LINUX_IMAGE` to
its full immutable image ID and use that ID for both sides of a comparison.

```sh
nice -n 15 python3 tools/speedbench/bench.py corpus
python3 tools/speedbench/bench.py list
~/.claude/tools/deploy-lock.sh run breenix-bench-sitting -- nice -n 15 python3 tools/speedbench/bench.py run --out target/baseline
~/.claude/tools/deploy-lock.sh run breenix-bench-sitting -- nice -n 15 python3 tools/speedbench/bench.py run --host linux --rows gzip-d.kernel grep-fold --rounds 15 --out target/selected
```

Build the corpus once for a series of comparisons. Use `corpus --kernel PATH`
to supply an existing ARM64 release kernel ELF. The default cache is
`~/Library/Caches/breenix/speedbench/v2`. To start a separate series, pass
`--cache PATH` before the subcommand. Choose a new directory outside the
checkout. Keep the same cache across worktrees. The input hashes in the
report identify the release ELF, the opaque decompressed BusyBox tar,
16 MiB of random bytes (seed 472), and 32 MiB of tracked kernel Rust
source in bytewise path order, repeated and cut to length with a final LF.

The v2 corpus adds three gzip decode rows with short literal codes.
Each input has 24,000,000 bytes. A single generator seeded with 507
produces lowercase hex digits (`gzip-d.hex`), random ACGT letters
(`gzip-d.dna`), and pairs of nine-digit decimal numbers separated by
a space and followed by LF (`gzip-d.decimal`), in that order. To keep
the same kernel when upgrading, pass the v1 cache's `kernel` file to
`corpus --kernel`.

Use the shared lock for each sitting. The driver refuses a one-minute
load above 9 before building and again before timing. It builds just the
selected release commands, checks the native Cargo closure with the replay
guard, and runs musl binaries only inside the pinned image. Missing native
references appear as unavailable. The native search prefers system tools,
then Homebrew. The worker uses Bash's clock and CPU accounting inside the
target environment, excluding container startup.

Each row checks captured output under `LC_ALL=C` before timing. For codecs
both cross-decodes must restore the input. Decoder rows feed the same
reference stream to both commands (gzip -6, bzip2 -9, or xz -6 -T1).
For grep the two outputs must match byte for byte. A command failure or
mismatch fails the run and leaves the row without a score. A speed or size
miss is a valid measurement.

After a warm pass per side, each pair uses a seeded random order.
Warm-ups and timed commands truncate a regular file for stdout so tools
cannot skip work on `/dev/null`. After stopping the timer, the worker compares
each sample byte for byte with that side's verified output. Compare timings
only with other regular-file runs.
A fresh output directory gets `results.json` with raw pairs in seconds and
byte counts, plus `table.md` with wall and CPU medians. CPU is user plus
system time at millisecond resolution. The score is the median of within-pair
wall ratios (ours divided by reference). Its percentile interval resamples
pairs 10,000 times with seed 466. Passing requires the unrounded upper 95%
endpoint at or below 1.20 and output size at most 101% of the reference.
Compare runs only on matching inputs and references. Count movement only
when the intervals separate.

Run the harness tests with `nice -n 15 python3 -m unittest discover -s tools/speedbench`.
