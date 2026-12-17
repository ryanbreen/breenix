# Counting the editor commands

The userland board assigns four daily and four full units to each of
vi, ex and view. The daily examples cover insertion, selection and
counts, search and history, and ex saves and substitutions. Stage 2
earned that credit. For stage 3 the following grouping maps the
[vi](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/vi.html)
and [ex](https://pubs.opengroup.org/onlinepubs/9799919799/utilities/ex.html)
synopses in POSIX.1-2024 to the four full units. View starts vi with
readonly set. The board gives no separate weight to each spelling.

| Unit | vi and view | ex | Associated editing behavior |
| --- | --- | --- | --- |
| Initial commands | -c | -c | EXINIT, protected .exrc files, maps and abbreviations |
| Modes and screen | -R, -w | -R, -w, -s, -v | the edit options, line and visual modes, motions and operators |
| Navigation | -t | -t | tag addresses, arguments, alternate file, marks and named buffers |
| Preservation | -r | -r | listing, preserve, recover, hangup and termination |

The synopsis has five flags for vi, seven for ex. The table groups the
optional tags feature with navigation. Filters belong to the shared
command language. The parser selects shell syntax before expanding a pathname. A filter stages input on a private, unlinked
descriptor and merges standard output and standard error in write order.
It converts CR-LF pairs to newlines and replaces the range as one edit.
On nonzero exit we deliberately depart from POSIX ex Escape by reporting
the output and keeping the original lines, since a partial result could
otherwise discard unsaved text (see `stage3_failed_filter_is_atomic`).

## Reference cases

The vi, ex and view manifests supply the same steps to bcapture and
btest. ORACLE identifies the Linux image and package. The new manual
screens use the same terminal record layout. Their text follows the
following POSIX rules where the reference editor differs.

* In `buffers`, Move Cursor Forward includes the final character when
  the motion reaches it. Starting on the n of one, `yl` saves ne.
  The exact mark, put and line mark followed by replacement yield
  Znnee. Vim saves n and displays Znne.
* In `sentences`, the definition of a section boundary makes the
  last line itself the boundary for `}`. Replacement affects the f of
  four, producing Zour. Vim changes the final r.
* In `recover-edit`, Preserve and Recover restore the saved insertion
  after reloading the unchanged document. The command reads the private
  recovery format described in bu-lines. Vim uses its own swap format.

Recovery snapshots contain the exact buffer bytes and an absolute
pathname. The editor keeps an automatic copy on the first change,
coalesces later checkpoints for one second and writes a fresh copy
on preserve or a caught termination. Normal exit removes the automatic
copy. The owner can list retained files with `ex -r` and open one with
`vi -r file`. Configure directory before startup recovery with EXINIT.
The line editor also retains its existing ed.hup signal behavior.

The project has no mailx delivery service for preserve notifications.
The mesg option records the requested state. It does not grant terminal
write access to another login. The terminal keeps its existing permissions.
