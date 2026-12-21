# Integration batteries

A battery is a shell script of about a hundred steps that drives several
commands together the way a person at a terminal would, from a committed
input tree, and compares every step with goldens recorded from the reference
(rulings DEV-583 and DEV-585). Each battery lives in its own directory:

| Path | Contents |
|---|---|
| `battery.sh` | the header block and the steps, one step per line |
| `input/` | the tree each run starts from, copied with fixed times and modes |
| `fixture/` | the canned network replies, for a battery that names one |
| `golden/records` | every step's line, exit status, output, and file changes |
| `golden/final.out` | the last step's standard output |
| `golden/ORACLE` | the reference image and each command's path and package version |

The batteries are `text-pipeline` (text processing in a pipeline),
`archive-roundtrip` (archives and compressors, packed and unpacked again),
and `net-edit` (curl, wget, ftp, tftp, telnet, nc, dig, host, nslookup, and
whois against the fixture server, with the results edited by ed and ex).

## The script

Lines before `# commands:` are comments and settings:

- `# battery: NAME. Description` names the battery.
- `# locale: C` or `# locale: C.UTF-8` sets LC_ALL for every step.
- `# fixture: DIR` starts `fixtured DIR` for the run and sets FIXTURE_HOST
  to its address.
- `# mask: loopback REASON` writes the fixture address as `{loopback}` in
  recorded output, because the address differs between hosts.
- `# mask: encoded .SUFFIX,... REASON` records a file whose name ends in one
  of the suffixes by mode and path, without its digest. Compressed formats
  allow more than one encoding of the same input, so the steps check those
  files by unpacking them and listing them, not by their bytes.

The header block, `# commands:` to `# end`, lists every command the steps
run, sorted, one per line after `#   `. The runner fails a battery whose block
disagrees with its steps; `battery --check DIR` prints the block the steps
call for. After the block, every line that is not empty and does not start
with `#` is a step. A step is a pipeline of installed commands: shell
builtins, subshells, command substitution, here-documents, and background
jobs are refused, so every command a step runs is one the battery tests.
Steps read no standard input except through a redirection from the work tree.

## Running

`battery` (userland/battery) runs the steps one at a time with `SH -c STEP`
in a fresh work directory, records each, and compares the records with the
goldens. It names the first step that differs with a diff, and lists every
other differing step:

    battery --path DIR --sh DIR/psh --fixtured PROGRAM BATTERY WORK_ROOT

Add `--reference-path` and `--reference-sh` to run the reference alongside,
alternating, and `--runs 5` for the median of five timed runs and the ratio
of the two medians. The time is the sum of the steps' wall times, so the
runner's own recording is not counted.

## Goldens

Goldens come only from the reference, through bcapture:

    BCAPTURE_BATTERY_BIN=<static Linux battery and fixtured> \
        bcapture --linux --battery userland/batteries/NAME

bcapture runs the battery twice in the pinned Linux image, unprivileged and
without a network, refuses to write anything unless both runs agree, and
records the image ID and each header command's package in `golden/ORACLE`.
Never edit a golden by hand, and never change a step so that a command under
test passes; a step that differs is a finding about that command.

## Selection and coverage

`selector.py` maps a change's paths to the batteries it can affect: a
battery's own files select it, the runner selects every battery, the fixture
server selects the batteries with a fixture, and a file in a userland package
selects the batteries whose header names a command depending on that package
(the Cargo metadata closure; psh runs every step, so its dependencies select
every battery). Anything outside the userland workspace selects nothing.

    python3 userland/batteries/selector.py --base origin/main

`coverage.tsv` lists each (command, option group) the steps use, counted
against `tools/breplay/options.tsv`. Regenerate it after changing a battery:

    battery --coverage=tools/breplay/options.tsv userland/batteries/*/ > userland/batteries/coverage.tsv
