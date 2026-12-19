# Shell acid battery

Other projects' shell tests, run against psh as `sh` on macOS, Linux, and
Breenix. Each suite is a directory here.

| Suite | Cases | Source |
|---|---|---|
| `smoosh` | 186 of 186 | The cases in [Smoosh](https://github.com/mgree/smoosh)'s `tests/shell`, unmodified, under the MIT license |
| `oils` | 389 of 3,971 | The [Oils](https://github.com/oils-for-unix/oils) spec cases that `import_oils.py` selects and converts, under the Apache License 2.0 |
| `fuzz` | 0 so far | Reduced cases from [our differential fuzzer](fuzz/README.md) |

Each vendored suite holds its license and a `COMMIT` file with the upstream
commit. Only Smoosh's `tests/shell` files and README, and only Oils'
`spec/*.test.sh` files and its documentation of that format, were read. The Oils
repository has no NOTICE file at its root, so `oils/COPYRIGHT` gives the
attribution. Smoosh ships
`semantics.command.path.ec` without a case, and it is kept here unused.

## Layout

A case is `SUITE/NAME.test` with up to three files for the result.

| File | Holds | When it is absent |
|---|---|---|
| `NAME.out` | standard output | empty |
| `NAME.err` | standard error | empty |
| `NAME.ec` | the exit status | 0 |

Each vendored suite lists these files in `files.tsv`. A run stops and names the
difference if a listed file is missing or an unlisted one is present, so a lost
case cannot shorten the score.

A suite can also have `unspecified.tsv`, which is described below. The Oils suite
has two more tables, which `import_oils.py` writes.

- `cases.tsv` gives each case's file, line, and title upstream, the label on its
  expectation, the streams that the file does not assert, and the
  directory it starts in.
- `selection.tsv` has a row for each of the 223 spec files. It counts the file's
  cases, the selected cases, and the cases that each rule dropped.

## Running

```sh
nice -n 15 python3 scripts/shell-acid.py macos
nice -n 15 python3 scripts/shell-acid.py linux
nice -n 15 python3 scripts/shell-acid.py breenix --guest arm64-dev
```

Each command builds psh for that host. `linux` uses the container image that
psh's own golden files record, built from `tools/bcapture/linux.Dockerfile` and
pinned by ID in the script. It runs the cases as an unprivileged user without a
network. `breenix` syncs the checkout
with [bdev](../../tools/bdev/README.md), then builds and runs on the guest. Use
`--only smoosh/NAME oils` to run part of the battery.

A run writes the expected and actual bytes of each case to
`target/shell-acid/HOST.json`. A full run from a clean checkout also writes its
score to `docs/portable/releases/COMMIT/shell-acid/HOST-ARCH.json`, and refuses
to replace one. [The release page](../../docs/portable/release-page.md) shows
those scores.

`linux --reference dash` and `--reference bash` score the image's own shells
instead and write no record. dash passes 389 of 389 Oils cases, which checks the
conversion.

## Scoring

Standard output, standard error, and the exit status are compared byte for byte.
The bytes are not normalized.

- **Passed.** The three match. The score is the number passed out of the suite's
  full count.
- **Failed.** Something differs, or the case hit the 60-second limit.
- **Unspecified.** Something differs, but only in streams that POSIX.1-2024
  leaves open. `unspecified.tsv` names the case, those streams, the section, and
  the reason. A marked case is not counted as a pass, and it stays in the total.
  A difference in another stream, a crash, or a timeout still fails.

A case gets a mark only if `bash --posix` does not give the recorded result
either. Where POSIX leaves a detail open, psh follows `bash --posix`, so a
difference from both is worth fixing. Marks were considered for the cases that
psh failed. A case that passes does not need one.

Two kinds of case are counted but not excused.

- **Unrecorded.** Smoosh leaves out the file for many results that a shell must
  write, such as a time or a diagnostic. The layout reads a missing file as
  empty, so those cases fail here whichever shell runs them. A failure is marked
  `unrecorded` when it differs only in streams without a file. A missing `.ec` is
  read as 0 and does not count as unrecorded.
- **Unasserted.** An Oils case asserts only the streams it names. The others are
  not compared, and a passing case that wrote to one is marked `unasserted`. A
  case without a status asserts 0.

## How a case runs

`runner` runs the cases one at a time and reports raw bytes. The comparison is in
`scripts/shell-acid.py`. Each case gets

- a new session and an empty working directory, with `HOME` and `TMP` set to it
- `sh` first on `PATH`, which is the psh under test, and `SH` and `TEST_SHELL`
  naming it
- `LC_ALL=C.UTF-8` (`C` for fuzz cases), `TZ=UTC`, umask 022, default signal
  actions, an empty standard input, and no other variables beyond `LOGNAME`,
  `PATH`, and `TEST_UTIL`

Some Oils cases write to `/tmp/oil-spec-test`, `/tmp/spam`, and `/tmp/eggs`. The
runner creates the ones that the planned cases name and removes them at the end.
If one exists already, the run stops before its first case. An interrupted run
can leave them behind.

Smoosh and fuzz cases run as a script file. Oils cases are read from standard
input, as that format describes. They use the host's own utilities, so a
few fail on macOS because `od`, `wc`, or a path differs there. The small programs
that the cases call, such as
`argv.py` and `$TEST_UTIL/readdir`, are part of the runner. They were written
from how the cases use them.

## Selecting Oils cases

```sh
python3 -I tests/shell-acid/import_oils.py PATH/TO/oils --write
```

A case is selected when the file records expectations for both dash and BusyBox
ash and they agree. The first rule below that applies drops it. The last five go
beyond agreement, and `selection.tsv` counts each of them.

| Rule | Dropped | Why |
|---|---|---|
| `one-shell` | 3,388 | The file does not record both shells. |
| `disagree` | 93 | The two are expected to differ. |
| `not-implemented` | 76 | The agreed result is labeled `N-I`, so both shells lack the feature. |
| `shell-name` | 6 | The script checks `$SH` for dash or ash, so psh would run other commands. |
| `other-files` | 9 | The case needs files outside `spec/*.test.sh`. |
| `python2` | 9 | The script runs `python2`. |
| `strace` | 1 | `builtin-cd-27` counts the lines that `strace` writes. No host has `strace`, and the shell's "command not found" line gave the expected count of 1. |

Cases whose agreed result upstream labels `BUG` are kept. Their label is in
`cases.tsv`. Importing again keeps `unspecified.tsv`.
