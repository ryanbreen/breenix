# The Breenix Wonderland mirror

`scripts/portable-mirror.py` makes the public repository's contents from
Breenix's `userland/`. It writes a local directory. Publishing that directory
is a separate step for the operator.

```sh
nice -n 15 python3 scripts/portable-mirror.py target/breenix-wonderland
```

## Files that exist only in the mirror

| Mirror path | Source |
| --- | --- |
| `README.md` | `scripts/portable-mirror/README.md`, plus the license line |
| `.github/workflows/ci.yml` | The `CI` text in `scripts/portable-mirror.py` |
| `support/replay.py` | `scripts/portable-mirror/replay.py` |
| `support/BREENIX-COMMIT` | The latest commit that changed `userland/` or the suite runner |
| `support/no-breenix` | The placeholder for libbreenix |
| `Cargo.toml`, `Cargo.lock`, and `rust-toolchain.toml` | Generated from Breenix's |

breplay is not in the mirror. Its Linux build links libbreenix, which the
core's license does not cover. `support/replay.py` fetches the runner's
sources at the commit in `support/BREENIX-COMMIT`, builds breplay, and then
links that tree's `userland` to the mirror checkout, so the macOS guard checks
the mirror's own build. `BREENIX_REPOSITORY` selects another place to fetch
from, such as a local checkout for a trial run before a push.

The workflow builds the workspace and replays the command suites on hosted
macOS ARM64, Linux x86-64, and Linux ARM64 machines. It has read-only
permissions and uses no secrets. Actions are pinned by commit, with the
version in a comment. `tests/portable_mirror_test.py` checks the pins.

## CORE-RELEASE

`userland/CORE-RELEASE` records the core release that Breenix ships. Lines
that start with `#` are comments. One other line holds the version as
`MAJOR.MINOR.PATCH`.

With `--tag`, the mirror tool puts an annotated tag named `vMAJOR.MINOR.PATCH`
on the synced commit. The tag message names the Breenix commit. The tool
refuses a version whose tag is on another mirror commit, so update
`CORE-RELEASE` for the next release.

## Linux x86-64

The x86-64 container uses `tools/bcapture/linux.Dockerfile`, the definition
that the ARM64 runs use. Its base image is pinned by digest for both
architectures, and its packages come from Debian at build time. Record the
image ID with each run.

On 2026-12-18 an x86-64 Linux 6.8 host built the image as

```text
sha256:e04b169602f089b3ca4bdd2e789757356e1ee925ba0557b6a718622316db8491
```

The `cksum` suite ran there through breplay and a static musl `bu`, both
cross-built from 1c7828c2d61f. It passed 57 of 57 cases. The
[release page instructions](release-page.md#saving-records) say how to save
the runner's output.

To repeat it, build on a machine with the pinned toolchain:

```sh
target=x86_64-unknown-linux-musl
export CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
nice -n 15 cargo build -j 8 --release --locked --offline --target "$target" --manifest-path tools/breplay/Cargo.toml
nice -n 15 cargo build -j 8 --release --locked --offline --target "$target" --manifest-path userland/Cargo.toml -p bu
```

Copy breplay, `bu`, and `userland/cksum/suite` to one directory on the x86-64
host. A suite whose goldens contain `{version:NAME}` also needs
`userland/NAME/Cargo.toml`. Build the image there, and run the suite from that directory:

```sh
image=$(docker build -q - < linux.Dockerfile)
docker run --rm --pull=never --network=none --read-only --cap-drop=ALL \
  --security-opt=no-new-privileges --user=65534:65534 --tmpfs=/tmp:exec,mode=1777 \
  --volume "$PWD:/input:ro" "$image" /usr/bin/nice -n 15 \
  /input/breplay --package bu /input/bu /input/userland/cksum/suite /tmp/work
```
