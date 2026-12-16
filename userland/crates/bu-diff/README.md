# bu-diff

Use `compare` on two byte slices, then `different` for the status and
`render` for the output. Supply the two complete labels and resolve color
against the output terminal before rendering. Pass a line predicate for
compiled `-I` expressions. The predicate sees original bytes without LF,
after any requested CR stripping.

The search follows Myers, [An O(ND) Difference Algorithm and Its
Variations](https://doi.org/10.1007/BF01840446), using two frontiers
and linear scratch space. The default already guarantees the shortest
script requested by `--minimal`. The large-file path interns comparison
keys to avoid repeated long line comparisons. Equally short scripts can
place edits differently from GNU diff.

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
rejections, and a time bound for sparse changes.
