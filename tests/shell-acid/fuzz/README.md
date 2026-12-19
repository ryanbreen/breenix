# Differential shell cases

From the checkout root, with Docker and the Rust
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
a fixed PATH, and an otherwise empty initial environment.

The grammar follows [POSIX.1-2024 XCU chapter 2](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html).
The seed selects one of 12 command families in rotation. A per-seed
generator picks words, setup, and up to two surrounding compound commands
or other contexts. Loops use finite lists or an unconditional break.
No timer selects or discards scripts.

Standard output is a JSON object with `run`, `skipped`, `failing`, and
`cases` (case name to failing seed numbers). The skip count is reference
disagreement on stdout bytes, stderr bytes, or exit status. The battery
calls these unspecified for scoring. A discrepancy against an agreed
result exits the driver with status 1 after the run. A missing summary
means the run did not complete.

For each failure the driver tries shorter grammar productions in size
order until no single reduction still fails on the same channels.
This is local minimality under those reductions. Identical reduced
scripts share the first seed's name. The `.test` script and optional
`.out`, `.err`, and `.ec` files record the final reference consensus.
Absent streams are empty and an absent status means success. Conflicting
expectations stop the run. Existing cases remain for the shared harness.

Run the focused host checks with

```sh
mkdir -p target/shell-acid
nice -n 15 clippy-driver --edition 2021 --test -Dwarnings tests/shell-acid/fuzz/fuzz.rs -o target/shell-acid/checks
nice -n 15 target/shell-acid/checks --test-threads 8
```
