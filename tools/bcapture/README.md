# Capturing reference output with bcapture

Use **`--linux`** for GNU coreutils, including library suites that use
a coreutils command as their reference. The upstream release lives in
[`userland/COREUTILS-REFERENCE`](../../userland/COREUTILS-REFERENCE).
bcapture checks the installed package against it, and breplay checks the
recorded versions before replay. The Debian revision and image ID stay
in each ORACLE row for reproducibility. When upgrading, check the version
banner in the image, update the reference file, rebuild both tools, and
recapture the affected rows together.

Also use Linux for platform-specific results such as errno text, syscall
names, account lookup failures, and locale data. Reserve Homebrew for
portable results from other packages.

In the Linux image, `process.pl` starts two named workers for the pidwait,
killall, and pmap captures. It waits for each executable to acknowledge
startup, expands the selectors, and verifies both exit statuses. For
pidwait it requests line buffering and releases one worker on the case's
`BTEST_EXIT_ON` line. For pmap it records the header with the observed
PID and executable path replaced by their fixture tokens.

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

`psh` suites run `bash --posix` from the image. Their scripts write files
and then run them, so for bash alone the scratch copy permits execution.
psh follows POSIX where bash differs, and those cases are manual. See the
[suite's README](../../userland/psh/suite/README.md).

## Loopback fixtures

Build the btest example `bcapture-peer` like the PTY example below, and set
`BCAPTURE_PEER` to its absolute path. Cases with `LOOPBACK_PEER=1` run the
driver inside the isolated container. It binds before launching the reference,
checks the exchange, and joins the worker. The guest and host use the same
fixture. The recorder writes the loopback and wildcard addresses as tokens.
Comparison expands them to their exact numeric values.

## Archives and compressors

For output files, use the [tree field](../../userland/btest/README.md#outputs-and-decoder-cases).
The static tree helper runs in the same disposable tmpfs as the reference.
It appends the tree and its little-endian byte length to the stdout pipe.
bcapture separates the streams before checking sizes or writing goldens.
Both sides use the same bu-case recorder, including for non-UTF-8 paths.

Use `"source":"gnu","cross_decode":true` on deterministic encoder rows.
Provide the uncompressed bytes as `inputs/<id>.in` and choose stdin and
stdout options for the encoder. For example, run

    bcapture --linux --cross-decode gzip userland/gzip/suite
    bcapture --linux --cross-decode zstd userland/zstd/suite
    bcapture --linux --cross-decode unzip userland/zip/suite

For tar and cpio, pass the command name as the decoder and use a GNU
row with the fixture named `archive-member` containing one regular file
named `member`. Leave `cross_decode` unset on these file-based rows.
The reference produces the golden. The workspace encoder must match
it byte for byte, and the reference must recover the file on stdout.

For compressed tar output use the fixture name `compressed-member` and
a separate `-z`, `-j`, `-J`, or `--lzma` argument. Run with
`--linux --cross-decode tar`. The workspace supplies the compressed
bytes, and reference tar must extract the complete `member` file.

lzop uses the same fixture name with `-c member`, because its header holds the
time of the input. Run with `--linux --cross-decode lzop`.

For streams the decoder name is gzip, bzip2, xz, lzma, lzop, base64, or uudecode.
A marked row runs the workspace encoder. Other GNU rows still run the
reference. The encoder must succeed. For compressed streams the named
reference must accept `-t`, then `-dc` must reproduce the input byte for
byte. Base64 has only the decode step (`-d`). For uudecode, `-o -` sends
either format to stdout regardless of the embedded name. The comparison
checks both end positions. A failure stops publication of the batch.
ORACLE records the encoder,
musl target, decoder, image ID, and installed decoder package version.

Tree and encoder captures use Cargo with rust-lld and the Linux musl target
matching the reference image architecture. The build uses the locked
userland workspace in the suite's checkout offline. For a temporary
manifest outside a checkout, run bcapture from the intended working tree.
The image records the installed package versions in
`/usr/share/bcapture-versions`. The archive tools in the initial capture
image (see `userland/crates/bu-crc/suite/golden/ORACLE`) were

| Package | Debian version |
| --- | --- |
| gzip | 1.13-1+deb13u1 |
| bzip2 | 1.0.8-6 |
| xz-utils | 5.8.1-1+deb13u2 |
| tar | 1.35+dfsg-3.1 |
| cpio | 2.15+dfsg-2 |
| binutils | 2.44-3 |
| sharutils | 1:4.15.2-12 |
| unzip | 6.0-29+deb13u1 |
| zip | 3.0-15+deb13u1 |
| ncompress | 5.0-3 |
| lzip | 1.25-3 |

The lzop suite was captured later, with lzop 1.04-2+b1. The suites of file,
envsubst, gettext, and ngettext used file 1:5.46-5 and gettext-base 0.23.1-2.
The catalogs in the last two were built with msgfmt from gettext 0.23.1-2.

## Homebrew and existing captures

Run `bcapture userland/<program>/suite` for portable cases outside coreutils.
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
The Homebrew backend uses the g-prefixed binary from findutils, grep,
gnu-sed, gawk, or diffutils. Install the formula for the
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
reserved for execution errors and signals. The Linux prefix reader
closes the pipe inside the container and reports SIGPIPE separately.
For a closed-stdout case the container wrapper reopens stdout read-only,
as btest and breplay do, so the reference's writes fail with EBADF.
Scripted PTY cases cannot close stdout.

The Linux container drops Docker's default capabilities. A `BTEST_ROOT` case of su,
runuser, sudo, visudo, login, or sulogin gets SETUID, SETGID, and
AUDIT_WRITE back, a private `/run`, and the host name `localhost`, so the
reference can change identity, keep sudo's records, and resolve its own
name as the guest does. Root cases of other commands keep the dropped set.
A `BTEST_UNPRIVILEGED` case runs the reference as user and group 65534
without those three capabilities, in a fixture directory that user owns. A
`BTEST_ACCOUNTS` case mounts the fixture's `etc/passwd`, `etc/group`, and
`etc/shadow` read-only over the image's, as btest's root directory for the
case supplies them on the guest (see `userland/btest/README.md`).

Use `--debian` for util-linux rev and column. For column, build a local
image from the pinned Debian base with the bsdextrautils binary package
installed. Set `BCAPTURE_COLUMN_IMAGE` to its full sha256 image ID when
building bcapture. The capture records this ID and the util-linux version.

All backends use bu-case's manifest and fixture code, optional
`inputs/<id>.in`, a cleared environment with `PATH=/usr/bin:/bin`,
`HOME=.` (the scratch tree), `TZ=UTC` and `LC_ALL=C.UTF-8` as in btest.
Case variables can extend this base. Set `"env":{"LC_ALL":"C"}` for
byte-oriented cases.

With `--linux`, a case can also set `LC_ALL` to `fr_FR.UTF-8`, which the image has
for message catalogs, or to an empty string.

Each run stages the suite's GNU cases before replacing files in
`golden/`. Review the byte streams, normalized `{prog}:` diagnostics,
newline-terminated status and `ORACLE` together. The latter maps each
case ID to the oracle and version in tab-separated fields.
Manual files stay untouched. A suite with only manual cases has
no case to capture and returns an error. A manual case that bcapture
cannot drive still gets an ORACLE row, written by hand: the reference
command line, the image ID, and why bcapture could not capture it.
Recaptures keep the rows of manual cases still in the manifest.

A manual case still gets an `ORACLE` row, written by hand after running
the reference in the pinned image. The row starts with the case ID and
ends with the package version. Between them it names the image and the
reference command line, and after `manual:` it says why bcapture could not
record the case. A recapture keeps the rows of the manifest's manual cases.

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

Capture od, basenc, base32, and base64 on Linux. For cases that seek,
supply a named fixture file because Docker pipes standard input. For wc,
the wrapper restores regular-file stdin so column widths match replay. It
does the same for ed, which reads a regular file as a script: replay and
the batteries give ed a regular file, and a script names its line in
explained errors and stops at the first error.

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
