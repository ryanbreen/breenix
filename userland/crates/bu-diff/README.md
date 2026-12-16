# bu-diff

Use `compare` on two byte slices, then `different` for the status and
`render` for the output. Supply the two complete labels and resolve color
against the output terminal before rendering. Pass a line predicate for
compiled `-I` expressions. The predicate sees original bytes without LF,
after any requested CR stripping.

The search follows Myers, [An O(ND) Difference Algorithm and Its
Variations](https://doi.org/10.1007/BF01840446), using two frontiers
and linear scratch space. It skips lines absent from the other input.
By default it also skips isolated frequent lines inside replacements
and limits the depth of each search. If the frontiers do not meet, it
splits where the search matched the most rows, provided they cover at
least a quarter of the shorter input. Otherwise it uses a unique shared
line near both centers or falls back to the midpoints. This can produce
a longer script. `--speed-large-files` lowers the depth limit.
`--minimal` overrides both heuristics and guarantees a shortest script.
Equal-cost paths and heuristic splits can differ from GNU diff.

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
