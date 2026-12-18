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

`records` takes one of these:

- A directory of `*.json` files, each the output of one
  [breplay](../../tools/breplay/README.md) run.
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

`speed` takes `results.json` files from [speedbench](../../tools/speedbench/README.md).
The page applies the release bar: the interval's upper end is at most 1.20
and the output is at most 101% of the reference's size. `artifacts` takes a
directory of built binaries and records each length and SHA-256.

## What it does not read

- **Options.** No run record carries option coverage per host, so that
  criterion stays open.
- **Guest runs.** Convert a Breenix run to a case table first.
- **NOTICE.** The page checks that the file exists. A person checks that it
  names each data file.

Failure details, reference paths, record file names, and unknown fields are
not copied to the page, and a path or an IP address in the result stops the
write. `python3 -m unittest tests/release_page_test.py` covers this
with the sample records in `tests/fixtures/release-page`.
