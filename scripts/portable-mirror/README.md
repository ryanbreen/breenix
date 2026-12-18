# Breenix Wonderland

Breenix Wonderland is the portable userland of
[Breenix](https://github.com/ryanbreen/breenix), an operating system written in
Rust. It is a set of command-line programs in the GNU and POSIX tradition:
file and text utilities, `grep`, `sed`, `awk`, `find`, `tar`, `cpio`, the gzip,
bzip2, and xz compressors, `less`, `vi`, and more. `core.tsv` lists them.

The commands run on macOS, Linux, FreeBSD, and Breenix. They are written from
the published interfaces (POSIX, the GNU manuals, and manual pages), not from
other implementations' source, and they use no third-party crates.

## Build

Install [rustup](https://rustup.rs). It reads the compiler version from
`rust-toolchain.toml`. Then build `bu`, a single program that holds the
commands in `core.tsv`:

```sh
cargo build --release --locked -p bu
target/release/bu --list
target/release/bu sort FILE
target/release/bu --install DIR --symlink
```

The last line fills DIR with a link for each command. Put DIR on your PATH to
use them by name. `--hardlink` makes hard links instead.

A command is also a package with its own binary. Build one, or the whole
workspace:

```sh
cargo build --release --locked -p sort
cargo build --release --locked --workspace
```

For a static Linux binary, add the musl target and link with the linker that
comes with Rust:

```sh
rustup target add x86_64-unknown-linux-musl
CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld \
  cargo build --release --locked -p bu --target x86_64-unknown-linux-musl
```

To build for Breenix itself, use the full Breenix tree.

## Test

A command keeps its cases and expected output in `COMMAND/suite`. Name the
suites to run, or give no name to run the whole list. The script needs
Python 3.11 or later:

```sh
python3 support/replay.py sort uniq
python3 support/replay.py
```

The script fetches the suite runner, breplay, from the Breenix commit in
`support/BREENIX-COMMIT` into `target/breenix`, and builds it there. On Linux
the suites run in a container, so Docker is required. On macOS, `--linux` runs
them in the container too. Records go to `target/replay`. A case that needs
something the host lacks is reported as unsupported, with the reason.

The same script runs on each push and pull request for macOS ARM64,
Linux x86-64, and Linux ARM64.

## Contribute

Breenix is upstream, and this repository is published from its `userland`
directory with the history kept. Open a pull request here, or send a patch.
A maintainer applies it to Breenix with your authorship:

```sh
git format-patch --stdout origin/main > change.patch   # in this repository
git am --directory=userland change.patch               # in Breenix
```

It is reviewed and tested there, and the next sync brings it back here. The
pull request is then closed, not merged.

Please write changes from the published interfaces. Do not consult the source
of another implementation of these commands or of a C library.

`Cargo.toml`, `Cargo.lock`, `rust-toolchain.toml`, this README, `.github`, and
`support` are generated for this repository. To change one of them, send the
change to `scripts/portable-mirror.py` or `scripts/portable-mirror` in
Breenix, or open an issue.

## License
