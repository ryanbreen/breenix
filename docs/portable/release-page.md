# Release page

`scripts/release-page.py` builds the evidence page for a Breenix Wonderland
release from recorded runs. It writes `index.html` and `summary.md` under
`target/release-page`, which git ignores. Regenerate the page after a record
changes. Do not edit or commit it.

```sh
python3 scripts/release-page.py PATH/TO/release.json
```

Run it from the checkout of the release commit. The core list, the declared
cases, the host declarations, the lock file, and the license files come from
that checkout's `userland/`. A suite whose record lacks a declared case, or
whose counts disagree with its cases, is incomplete and counts as failed.
Runs, sizes, and timings from another commit are shown, but they do not meet
a criterion.

## Manifest

Paths are relative to the manifest. Commits are full hashes.

```json
{
  "format": 1,
  "commit": "BREENIX COMMIT",
  "mirror": "PUBLIC REPOSITORY COMMIT",
  "runs": [{
    "host": "linux", "arch": "aarch64", "form": "bu",
    "commit": "COMMIT", "runner": "BREPLAY COMMIT",
    "toolchain": "nightly-2025-06-24", "version": "13",
    "image": "sha256:CONTAINER IMAGE ID",
    "records": "linux", "published": true
  }],
  "speed": [{"arch": "aarch64", "results": "speed/results.json"}],
  "artifacts": [{"host": "linux", "arch": "aarch64", "commit": "COMMIT", "directory": "release"}]
}
```

`mirror`, `version`, `image`, and `published` are optional. The page lists what is
absent. Evidence needs a version for each host but Linux, and a checksum for
each binary a run used. `host` is `macos`, `linux`, `freebsd`, or `breenix`. `form` is `bu`
for suites run through its links, or `individual`.

Omit `records` to load a run from
`~/Library/Caches/breenix-wonderland/records/COMMIT/HOST-ARCH-FORM/`.
The commit, host, architecture, and form in the cached JSON must agree with
the manifest. To use an explicit path, set `records` to one of the following.

- A directory of `*.json` files, each the output of one
  [breplay](../../tools/breplay/README.md) run. That output names no commit,
  so the page credits the files to the run's `commit`. Do not put results
  from two commits in one directory. Saved records name their commit, and
  the page refuses one from another commit.
- A tab-separated case table with the columns of the
  [FreeBSD record](freebsd-15.2/runtime.tsv): command, case, status, reason,
  and origin.
- A tab-separated count table with the columns command, passed, failed, and
  unsupported. Use it only when the case results are gone. The page marks the
  run as suite totals only, and its unsupported cases have no recorded reason.

Set `published` when the release publishes those records beside the page. A
directory's records go at `records/HOST-ARCH-FORM/COMMAND.json` and a case
table at `records/HOST-ARCH-FORM.tsv`, for example
`records/linux-aarch64-bu/gzip.json`. Review a record before publishing it,
because failure text can contain local paths.

`speed` takes `results.json` files from Breenix's speedbench (its `tools/speedbench`).
The page scores the default-thread rows of `scripts/speedbench-rows.tsv`, the row table
both repositories keep.
The page applies the release bar: the interval's upper end is at most 1.20
and the output is at most 101% of the reference's size. `artifacts` takes a
directory of built binaries and records each length and SHA-256.

## Known issues

Place an optional [known-issues.json](releases/57376db1/known-issues.json)
beside the manifest. Its commit must match the release. Each row names a
command/case, host, architecture, affected forms, public reason, and fixing
commit on main (8 to 40 hexadecimal digits). Use plain text for the reason.
The page never copies failure details from a replay into this table.

A newer replay may include cases the release did not declare. They remain
in the recorded totals. They neither make a suite incomplete nor replace
a missing declared case. Listing an issue grants no exemption.

## Deliberately safer than GNU

[safer-than-gnu.tsv](safer-than-gnu.tsv) lists the places where a command refuses
or escapes something that the reference program accepts. The reference is the GNU
program in the pinned image, or Info-ZIP's for `unzip`. The page prints the rows
without the case name. Add a row when a command is made stricter on purpose, and run
the reference in the pinned image to fill in its column. The case must be in
[SOURCES.tsv](../../tests/outside/SOURCES.tsv) and must pass on Linux.

## Shell acid battery

The page reads each `shell-acid/HOST-ARCH.json` beside the manifest and shows
psh's score for every suite, for example "133 of 186". The Linux record also holds
the scores of dash and `bash --posix`, which ran beside psh and are scored by the
same rules. The page gives each shell a row. Set `shell_acid` in
the manifest to a directory with another path. Each row names its own commit,
because the battery can run between releases. The scores are not a release
criterion.

The standalone fuzzer stores its record in `shell-acid/seeds/HOST-ARCH.json`.
The **Fuzz seeds** row counts generated scripts, including the seeds where
the references disagree in the unspecified column. The **Fuzz** row, when
present, counts reduced scripts replayed by the battery. Each run keeps its
own binary digest and refuses to overwrite an earlier record.

Smoosh is scored by the rules of
[its own test runner](https://github.com/mgree/smoosh/blob/cc67dbe6a4953e51431997eac025b5e3f46c3d2d/tests/shell_tests.sh).
Standard output and standard error are compared only when the case has a file for
them, the exit status is 0 when it has no `.ec` file, and a case has 5 seconds. The
page says so and links the runner. It refuses a Smoosh score from a record of
format 1, which followed another rule.

The battery is Breenix's: its `scripts/shell-acid.py` writes these records to
`~/Library/Caches/breenix-wonderland/records/COMMIT/shell-acid/`, through its copy of
`scripts/release_records.py`. A release copies that folder to
`docs/portable/releases/COMMIT/shell-acid/` here, where COMMIT is the first eight
digits of the commit it ran. Breenix's `tests/shell-acid/README.md` describes the
suites and the scoring.

## Saving records

Pipe breplay's JSON to the writer on the collecting machine. For example,
after building the command and runner at the release commit, use

```sh
set -o pipefail
nice -n 15 tools/breplay/target/release/breplay userland/target/release/echo userland/echo/suite ./echo-work |
  python3 scripts/release_records.py --commit "$(git rev-parse HEAD)"
```

For a container run, pipe its stdout to the same writer outside the container.
The writer stores one `COMMAND.json` per run directory and refuses to replace
an existing record. Keep the pipeline status, since the runner also reports
failed comparisons in JSON. Saved case details retain only recognized
unsupported reasons. Inspect the original runner output for diagnostics.

For a Breenix guest, use the saved btest summary that bdev collected. Breenix
converts it in its own tree, with a module that imports `release_records.py`.
To produce a five-column case table for the manifest, run this in Breenix:

```sh
nice -n 15 python3 scripts/release_records_guest.py --btest PATH/TO/summary.json > PATH/TO/cases.tsv
```

Add `--arch aarch64` or `--arch x86_64` to also save per-command JSON with
option evidence. The form must match the summary. This requires
the guest's source commit checked out locally: pass that Breenix checkout as
`--breenix DIR`. The converter builds this checkout's guarded native breplay,
which must have no local changes, and reads the suite declarations from the
Breenix checkout. breplay's inventory leaves out the commands Breenix owns, so
the converter hands breplay Breenix's own rows for them on standard input, with
`--option-map --extra-rows`. It uses the
commit in the guest tree stamp, maps case errors to failures, and rejects
dirty stamps, cached passes without cases, and inconsistent summaries.
Use the cached JSON for option coverage. A case table alone has no option data.

Add `--form bu` for a run through the links, which is a summary from
`bdev test --links DIR`. That run measures an installed file, and the tree
stamp does not say what it was built from. So the converter also requires
`--arch`, a Breenix checkout without local changes, and that architecture's guest
programs built there with `userspace/programs/build.sh`. It refuses the run
unless the build record matches the checkout's sources and its `bu.elf` has
the SHA-256 that the run measured. The cached JSON keeps that digest as `binary`.

## Option evidence

[options.tsv](../../tools/breplay/options.tsv) supplies both denominators.
Each command in `core.tsv` needs a row. Any other command that the userland
workspace builds can have one, which this page does not score. A row that
names no built command fails `tests/release_records_test.py`.
The [reconciliation](option-totals.tsv) compares the December 18
`gnu-userland` board snapshot with the counts of distinct names. It records
only commands whose totals moved. The snapshot is historical and has no
role in scoring.

Start with the daily usage examples in the GNU userland plan and the
board. Expand clusters and explicit compression ranges. Count repeated
values once (including negative counts for head). Use the command pages in
`userland/man/pages` for names and aliases, supplementing the existing
declarations, parsers, and suite notes. Apply family examples only where
the command offers that form. For example, alphabet selectors belong to
basenc. Help and version count only where the plan requests them.

The three tab-separated fields are commands, daily names, and full groups.
Sharing a row alone does not imply shared evidence. Spaces separate
groups. Commas join spellings, with the recorded name first. Mark each
spelling that takes a required value with `:` and each that accepts an
attached optional value with `?`. For example, `-p:,--tmpdir?` is one
mktemp group. A standalone colon is expr's match operator.

The `#alias` rows implement the portable plan’s section 4.1 families
for names in `core.tsv` with a common option interface. The command
entry points identify the shared parser. For example, bracket invokes
test with a required closing delimiter. The `#family` rows retain the
listed options locally. A star keeps a distinct interface local, so
`zcmp -i` cannot count as `zdiff -i`.

A family counts a shared option once across passing cases from the same
run. The alias row scores its own mode or distinct options. The witness columns name
a reviewed case and its exact arguments, one field per argument. A dash
in the case field means the name still needs a witness. An explicit
override is not evidence of a default. For example, vdir’s `-g` selects
long format even when invoked as ls. The page still shows a record made
before a default was renamed or given another witness, but gives that
evidence no credit. The lzcat witness decodes an LZMA file
and, with `-f`, copies an xz file unchanged, which automatic detection
would decode. The unlzma witness does the same. The vdir witness lists two
empty directories, where the totals show `-l` and an escaped heading shows `-b`.

Daily coverage requires 100% on each host. Full coverage is informational.
The page lists gaps, host limitations, and tested refusals. Neither a
refusal nor an unsupported case adds to the numerator.

Some daily options need root or change other processes: chroot's three, and
`renice -u`. No test runs as root on macOS, so their cases are unsupported
there with the reason `privileged`. The daily gate counts such an option as
tested on macOS when it passes in every run on the other hosts at the same
commit, and in at least one. A host that reports it unsupported or failed
keeps the gate open. The macOS row shows, for example, `3/4 + 1 privileged`,
and the table "Privileged options on macOS" names each option with the runs
that pass it. The rule covers macOS alone, and only these four options. Any
other daily option stays a gap there, whatever reason its case gives.
FreeBSD gets no such credit. `renice -u` passes there, because the guest
keeps an account for replay. Run chroot in the
[FreeBSD guest jail](freebsd-vm.md#chroot-in-a-temporary-jail) for its three
privileged options, once for each form that the page lists. An unprivileged FreeBSD record leaves them open on
both FreeBSD and macOS.

Names beginning with `@` describe usage. The matcher checks positional
sed scripts and complete editor input sequences. The nohup terminal
case checks a diagnostic. `@nohup.out` needs a terminal case that also
compares the file and its contents. An empty argument vector is
required for `@no-args`.
Nonzero exits can be evidence for false predicates, differences,
unsuccessful searches, and false. They also count for timeout at its limit
(124) or after KILL (137), and for watch stopped by `-e` (8). Bare logname
and reset require success.
Two reviewed refusals count by case name because only the option causes
them: comm’s `strict` for `--check-order` and patch’s `forward` for `-N`.
For yes, a captured prefix followed by SIGPIPE can demonstrate strings.
The `#witness` rows name a command, an option, and a reviewed case with
its exact arguments. Each case exits nonzero with the option's own effect
in its golden. For example, `getopt -n demo` prefixes the diagnostic with
`demo`, `readlink -vs` silences it, and `install -o 0` without privileges
reports the refused ownership change. Only the named option is credited.

Use `--rematch` on the page generator to rescore saved records after a
matcher change. It builds the guarded native breplay, checks the suite
trees against the recorded commit, and calls `--option-map` once per
command and host. Recorded pass, fail, and unsupported outcomes remain unchanged.
The cache and raw record hashes stay intact.

## Unsafe code

The page counts the `unsafe` keyword in the Rust sources and tests of each
package in `core.tsv`, leaving out comments, strings, and characters. Only
`crates/bu-sys` may have any. A use in another package, or a package without
a source, is a gap in criterion 5. The folded table lists each package's
count.

## Publication checks

The page checks that NOTICE exists. A person checks the data file credits.

Failure details, reference paths, record file names, and unknown fields are
not copied to the page, and a path or an IP address in the result stops the
write. `python3 -m unittest tests/release_page_test.py` covers this
with the sample records in `tests/fixtures/release-page`.
