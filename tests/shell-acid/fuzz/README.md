# Differential shell cases

From the checkout root, with Docker, Python 3.11 or newer, and the Rust
`aarch64-unknown-linux-musl` target installed, run

```sh
tests/shell-acid/fuzz/run.sh
tests/shell-acid/fuzz/run.sh --seeds 10000
```

The default is the first 100 seeds, starting at 0. The second invocation
includes those same seeds. Use one invocation per measurement. The launcher
builds the checkout's psh and a standalone driver. It uses the ARM64
bcapture image ID recorded in `userland/psh/suite/golden/ORACLE` when
this suite was added (dash 0.5.12-12 and bash 5.2.37-2+b10). The image must
be available locally. Each script runs as a file in fresh dash, bash
with `--posix`, and psh with argv[0] set to `sh`. They share a C locale,
a fixed PATH, and an otherwise empty initial environment. Each shell gets
a fresh scratch directory for each script, including reduction attempts.

The grammar follows [POSIX.1-2024 XCU chapter 2](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html).
The seed selects one of 12 command families in rotation. A per-seed
generator picks words, setup, and up to two surrounding compound commands
or other contexts. In addition to descriptor duplication and closing,
the grammar writes and reads a local file with `<`, `>`, `>>`, `>|`, and
`<>`. It tests forced replacement under `set -C` and overwriting without
truncation. Loops use finite lists, a finite file, or an unconditional break.
Words include backquoted substitutions, nested backquotes, and `$()`.
Traps cover EXIT, 0, and self-sent HUP, TERM, USR1, and USR2. The sender
stays outside subshells because `$$` still names the original shell there.

The seed count bounds the run. A shell has two seconds per invocation.
The driver stops its process group on timeout. With reference consensus,
a psh timeout is a failure, and only another timeout can reproduce it
during reduction. A reference timeout stops the measurement because
there is no expected result.

Standard output is a JSON object with `run`, `skipped`, `skipped_seeds`,
`failing`, `timed_out_seeds`, `differences` (seed to differing channels),
and `cases` (case name to failing seed numbers). The skip count is reference
disagreement on stdout bytes, stderr bytes, or exit status. The battery
calls these unspecified for scoring. A discrepancy against an agreed
result exits the driver with status 1 after the run. A missing summary
means the run did not complete.

For each failure the driver tries shorter grammar productions in size
order until no single reduction still fails on the same channels.
This is local minimality under those reductions. Identical reduced
scripts share the SHA-256 of their bytes as their name. The `.test` script and optional
`.out`, `.err`, and `.ec` files record the final reference consensus.
Absent streams are empty and an absent status means success. Conflicting
expectations stop the run. Existing cases remain for the shared harness.

From a clean checkout the launcher also writes the Linux ARM64 score
through `scripts/release_records.py` to the records cache,
`~/Library/Caches/breenix-wonderland/records/COMMIT/shell-acid/seeds/`,
alongside the battery for the same commit. Breenix Wonderland's release page
reads that folder when a release copies it beside its manifest.
Choose one seed count per commit. The writer refuses to replace a host's
record. The denominator is seeds, including unspecified seeds, even if
several reduce to one script or no scripts are saved. For an unspecified
seed, `differs` compares the two references. For a failure, it compares
psh with their consensus. A timeout differs on status.

The [10,000-seed baseline](scores/ef3598c3/linux-aarch64.json) is the
writer's output for commit `ef3598c3`. To display this snapshot, a release
copies the folder beside its manifest and sets `shell_acid` to that copy. This
selects the fuzz measurement for that page. The page accepts one record per host.

Run the focused host checks with

```sh
cd tests/shell-acid/fuzz
export RAYON_NUM_THREADS=8
nice -n 15 cargo clippy --offline -j 8 --all-targets --no-deps -- -D warnings
nice -n 15 cargo test --offline -j 8 -- --test-threads 8
nice -n 15 python3 -B test_score.py
```
