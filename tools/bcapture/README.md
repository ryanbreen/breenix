# Capturing reference output with bcapture

Use **`--linux`** whenever output depends on the platform, including
errno text, syscall names, account lookup failures and locale data.
Use the Homebrew default only for platform-independent output. If in
doubt, capture on Linux. Existing portable captures can stay in place.

Install with `cargo install --locked --path tools/bcapture`. Build the
reference from the repository root and select it with

    docker build -t breenix-bcapture-linux -f tools/bcapture/linux.Dockerfile tools/bcapture
    bcapture --linux userland/<program>/suite

The Dockerfile pins Debian stable (trixie) by digest and installs binary
packages only. Package updates can change the result of a fresh build.
bcapture resolves the local tag once and runs by immutable image ID.
For a shared Docker daemon, build under a private tag and set
`BCAPTURE_LINUX_IMAGE` to its complete `sha256:` image ID. This also
allows replay of an ORACLE entry without moving the default tag.
The build checks that util-linux-extra installed hwclock.
Each Linux ORACLE row records that SHA-256 ID, command and installed
package version (including the Debian revision), even for commands
without a version flag. Keep the built image to replay that exact build.
The same read-only mounts, network isolation and scratch copy described
below apply to both Docker modes.

## Homebrew and existing captures

Run `bcapture userland/<program>/suite` for portable GNU cases.
Use a reviewed suite with deterministic inputs. Keep help, host-specific
diagnostics and other hand-written expectations marked `"source":"manual"`.

An `argv` entry may be a string or a byte sequence such as
`{"hex":"ff2de9"}`. The latter supplies one argument with three bytes.
NUL is invalid. Build both bcapture and the guest btest runner from
this tree before using byte arguments.

For `clear`, bcapture uses Homebrew ncurses and verifies its version with
`-V`. Set `TERM` in each case to pin the terminal capabilities.
For `bc` and `dc`, use the Homebrew `bc` formula. Both binaries are
unprefixed. The GNU bc version banner identifies the publisher after
the version line.
The default oracle uses the g-prefixed binary from Homebrew coreutils,
findutils, grep, gnu-sed, gawk or diffutils. Install the formula for the
suite's binary. The Mac sandbox permits writes to the fresh fixture
directory, a private `TMPDIR` and `/dev/null`. It denies forks and
network access and allows execution only of the selected oracle.
Use trusted cases with relative fixture operands. Avoid destructive
commands. Use `--linux` for env, nice, nohup, xargs and find actions
that invoke other programs.

For older captures, `bcapture --debian userland/<program>/suite` remains available.
Docker runs the pinned Debian bookworm-slim image with a read-only
fixture mount and networking disabled. Each command works on a writable
tmpfs copy with a private `/tmp`. Both backends reject diagnostics
reporting operation denials, read-only filesystems or failed command
launches. Write such expectations manually. Exit codes above 123 are
reserved for execution errors and signals. Prefix and closed-stdout
cases require the direct Homebrew pipes.

Use `--debian` for util-linux rev and column. For column, build a local
image from the pinned Debian base with the bsdextrautils binary package
installed. Set `BCAPTURE_COLUMN_IMAGE` to its full sha256 image ID when
building bcapture. The capture records this ID and the util-linux version.

All backends use bu-case's manifest and fixture code, optional
`inputs/<id>.in`, a cleared environment with `PATH=/usr/bin:/bin`,
`HOME=.` (the scratch tree), `TZ=UTC` and `LC_ALL=C.UTF-8` as in btest.
Case variables can extend this base. Set `"env":{"LC_ALL":"C"}` for
byte-oriented cases.

Each run stages the suite's GNU cases before replacing files in
`golden/`. Review the byte streams, normalized `{prog}:` diagnostics,
newline-terminated status and `ORACLE` together. The latter maps each
case ID to the oracle and version in tab-separated fields.
Manual files stay untouched. A suite with only manual cases has
nothing to capture and returns an error.

Run `cargo test --locked --manifest-path tools/bcapture/Cargo.toml`
with Homebrew coreutils, Docker and the built Linux image available. The yes comparison opts
its portable prefix cases into capture in a temporary manifest.

## Additional binary packages

For patch, build the binary-only oracle with its editor, then use --debian.

    docker build -t breenix-w2f-patch -f patch.Dockerfile .

For the dump, conversion, getopt and calendar suites, build the two
local oracle images from this directory before using --debian.
The driver selects the image by binary name. The calendar uses
Fedora's util-linux package because Debian's cal has a different interface.

    docker build -t breenix-p2c-oracle -f dump.Dockerfile .
    docker build -t breenix-p2c-util -f cal.Dockerfile .

Use Homebrew for portable od, basenc, base32 and base64 cases. For cases
that seek, supply a named fixture file because Docker pipes standard input.

For native argument bytes use the hex object in the btest suite format.
Docker transports arguments as JSON, so the Debian wrapper decodes octal
words inside the container. Use Debian for regular files whose names the
host filesystem rejects. The temporary names are replaced inside the
writable fixture copy. `--linux` also transports non-UTF-8 environment
values as octal bytes, preserving trailing newlines.

## Scripted PTY captures

Use the steps format in userland/btest/README.md. Build the static
driver for the Linux image architecture and point BCAPTURE_PTY to it.
For an ARM64 image, from the checkout root, use

```sh
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld nice -n 15 cargo build -j 8 \
  --manifest-path userland/Cargo.toml --locked -p btest --example bcapture-pty \
  --target aarch64-unknown-linux-musl
export BCAPTURE_PTY="$PWD/userland/target/aarch64-unknown-linux-musl/debug/examples/bcapture-pty"
bcapture --linux userland/stty/suite
```

The driver mounts read-only in the container and uses the same step
parser, PTY loop and libvt as btest. The image records additional package
versions in /usr/share/bcapture-versions. The image used for the stty
captures contains the following binary packages.

| Package | Debian version |
| --- | --- |
| ed | 1.21.1-1 |
| fbset | 2.1-34 |
| groff-base | 1.23.0-9 |
| kbd | 2.7.1-2 |
| less | 668-1 |
| man-db | 2.13.1-1 |
| vim | 2:9.1.1230-2+deb13u2 |
| xterm | 398-1 |
