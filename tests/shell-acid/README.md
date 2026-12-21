# Shell acid battery

Other projects' shell tests, run against psh as `sh` on macOS, Linux, and
Breenix. Each suite is a directory here.

| Suite | Cases | Source |
|---|---|---|
| `smoosh` | 186 of 186 | The cases in [Smoosh](https://github.com/mgree/smoosh)'s `tests/shell`, unmodified, under the MIT license |
| `oils` | 389 of 3,971 | The [Oils](https://github.com/oils-for-unix/oils) spec cases that `import_oils.py` selects and converts, under the Apache License 2.0 |
| `fuzz` | 0 so far | Reduced cases from [our differential fuzzer](fuzz/README.md) |

Each vendored suite holds its license and a `COMMIT` file with the upstream
commit. Only Smoosh's `tests/shell` files, README, and
[test runner](https://github.com/mgree/smoosh/blob/cc67dbe6a4953e51431997eac025b5e3f46c3d2d/tests/shell_tests.sh), and only Oils'
`spec/*.test.sh` files and its documentation of that format, were read. The Oils
repository has no NOTICE file at its root, so `oils/COPYRIGHT` gives the
attribution. Smoosh ships
`semantics.command.path.ec` without a case, and it is kept here unused.

## Layout

A case is `SUITE/NAME.test` with up to three files for the result.

| File | Holds | When it is absent |
|---|---|---|
| `NAME.out` | standard output | not compared for Smoosh, and otherwise empty |
| `NAME.err` | standard error | not compared for Smoosh, and otherwise empty |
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
score to the records cache,
`~/Library/Caches/breenix-wonderland/records/COMMIT/shell-acid/HOST-ARCH.json`,
and refuses to replace one. Breenix Wonderland's release page shows those scores
when a release copies the folder beside its manifest (`docs/portable/release-page.md`
in Wonderland).

`linux` also scores the image's own `dash` and `bash --posix`, in the same run and
by the same rules. Their scores go into the Linux record under `references`, and
the page shows them beside psh's. The Oils cases are the ones where dash and ash
agree, so dash should pass 389 of 389. That checks the conversion.

## Scoring

The exit status and each stream that the suite records are compared byte for byte.
The bytes are not normalized. Each shell is scored by the same rules.

Smoosh is scored by the rules of
[its own runner](https://github.com/mgree/smoosh/blob/cc67dbe6a4953e51431997eac025b5e3f46c3d2d/tests/shell_tests.sh).

- Standard output is compared only when the case has a `.out` file, and standard
  error only when it has a `.err` file. An empty file is compared.
- The exit status is 0 when the case has no `.ec` file.
- A case fails if it is still running after 5 seconds. The time starts before the
  shell does, and an exit that the runner sees only after the limit is a timeout.

An Oils case asserts only the streams that it names, and one without a status
asserts 0. An Oils or fuzz case has 60 seconds.

- **Passed.** What is compared matches. The score is the number passed out of
  the suite's full count.
- **Failed.** Something differs, or the case hit its time limit.
- **Unspecified.** Something differs, but only in streams that POSIX.1-2024
  leaves open. `unspecified.tsv` names the case, those streams, the section, and
  the reason. A marked case is not counted as a pass, and it stays in the total.
  A difference in another stream, a crash, or a timeout still fails. Smoosh
  targets POSIX.1-2017. Where POSIX.1-2024 changed the rule that a case tests, the
  row names the section of each version. Otherwise `section-2017` is `-`.

A case gets a mark only if `bash --posix` does not give the recorded result
either. Where POSIX leaves a detail open, psh follows `bash --posix`, so a
difference from both is worth fixing. Marks were considered for the cases that
psh failed. A case that passes does not need one. So the failures of a reference
shell can include more cases that POSIX leaves open.

A passing case that wrote to a stream that is not compared is marked `unasserted`
in the record. It still counts as a pass.

Records of format 1 read a stream without a Smoosh file as empty, which is not
Smoosh's rule. They stay as they were written, and the release page refuses
their Smoosh scores.

## How a case runs

`runner` runs the cases one at a time and reports raw bytes. The comparison is in
`scripts/shell-acid.py`. Each case gets

- a new session and an empty working directory, with `HOME` and `TMP` set to it
- `sh` first on `PATH`, which is the shell under test, and `SH` and `TEST_SHELL`
  naming it. bash also gets `--posix`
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
