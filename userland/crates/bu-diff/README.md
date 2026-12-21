# bu-diff

Use `compare` on two byte slices, then `different` for the status and
`render` for the output. Supply the two complete labels and resolve color
against the output terminal before rendering. Pass a line predicate for
compiled `-I` expressions. The predicate sees original bytes without LF,
after any requested CR stripping.

The search follows Myers, [An O(ND) Difference Algorithm and Its
Variations](https://doi.org/10.1007/BF01840446), using two frontiers
and linear scratch space. It skips lines absent from the other input.
The default search can also skip frequent lines among absent lines,
but preserves the sole shared line value. If the frontiers do not meet within
the search budget, use the endpoint with the most matches when it
covers at least a quarter of the shorter input. Otherwise use the
nearest unique shared line if its distance from the midpoint is at most
a quarter of the combined length. Fall back to the midpoint if neither
split qualifies. This can produce a longer script. `--speed-large-files`
lowers the depth limit. `--minimal` searches to overlap.
Equal-cost paths and heuristic splits can differ from GNU diff.

Run `cargo test --manifest-path userland/Cargo.toml -p bu-diff --test history`
with `bcapture` on PATH or set `BCAPTURE` to its executable. The test
caches the captured pairs in `userland/target/bu-diff-history` unless
`BU_HISTORY_DIR` overrides it. It runs `check-diff` against the Cargo
binary and requires at least 594 matching unified diffs.

`apply` takes one file and its uncolored normal, context or unified patch.
It returns the complete output and each hunk's placement, or an error.
Use `apply_ed` for scripts from `diff -e`. An ed script contains no
deleted text for reverse application. File selection and reject files
belong to the caller. See [Comparing and Merging Files](https://www.gnu.org/software/diffutils/manual/)
and [patch(1)](https://man7.org/linux/man-pages/man1/patch.1.html).

## Suite

The binary under `src/bin` is a suite adapter. To recapture, split copies
of the manifest by the tool in `suite/golden/ORACLE`, retaining the original
fixtures and arguments. Set program and binary to `diff` or `patch` in each
copy. Point bcapture's HOMEBREW_PREFIX at a temporary tree with the GNU
binaries at `opt/diffutils/bin/gdiff` and `opt/coreutils/bin/gpatch`.
Run bcapture once per copy, combine the ORACLE rows and copy the corresponding
streams and statuses. The manual cases check Myers' example and short
sequences against an independent recurrence, patch round trips and
rejections, and time bounds for sparse, disjoint and shuffled inputs.
Set `BU_DIFF_TIMINGS=1` outside the suite to print comparison times
for the dense cases.

## Reproducing the search budgets and placements

From the checkout root with the Debian bcapture images available, build
the release binaries for bcapture, diff and patch.
Use a new scratch directory. Capture once and reuse it for comparisons.

```sh
test_file=userland/crates/bu-diff/tests/history.py
oracle=tools/bcapture/target/release/bcapture
nice -n 15 python3 "$test_file" target/history - calibrate
nice -n 15 python3 "$test_file" target/history "$oracle" diff
nice -n 15 python3 "$test_file" target/history "$oracle" patch
nice -n 15 python3 "$test_file" target/history - check-diff
nice -n 15 python3 "$test_file" target/history - check-patch
```

The test takes 600 modified Rust file pairs from
`tests/data/history.tar.xz`, members `NNN/before` and `NNN/after` in
order. They are the first 600 non-merge modifications, newest first, of
the Rust sources under `userland`, `xtask/src`, `tools/bdev/src`,
`tools/bcapture/src` and `userspace/programs` in Breenix's history at
758cc80290de, so the test needs no Git history. It computes shortest distances independently
of bu-diff. With two frontiers, the required depth is half the distance
rounded up. The raw 99th percentile is 155. After excluding absent rows
the maximum is 51. Moving the first half, third or quarter of each old
file to its end gives 634 moves longer than the default budget with a
unique anchor. The largest distance from the midpoint to the nearest
unique pair was a quarter of the combined length, reached on half swaps.
That leaves at least a quarter of the rows on either side, up to rounding.
Use this same minimum progress for frontier matches relative to the
shorter side, so inserting a large block cannot raise the threshold.
The comparison uses fixed labels so timestamps cannot
affect the byte comparison.

Seed 3830 generates 3,990 two-hunk patches in batches of 30 files.
Each target has competing copies of a block, shifted by deletions and
perturbed with non-UTF-8 bytes. A distinct replacement per hunk reveals
its position or rejection even when the original lines are identical.
