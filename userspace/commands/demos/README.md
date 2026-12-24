# Sysop demos

Ten POSIX sh scripts that chain the system's own commands the way an administrator
would, and `demos`, which lists them:

```sh
demos                   # one line for each
demo-dashboard          # press q to leave
demo-logs /var/log/kernel.log
demos backup ~/src      # the same as demo-backup ~/src
```

Each takes `--help`. Each also takes `--check`, a fixed run for the suite: its input does
not change, it draws no colors, and it stays off the network. Exit status 1 means that a
step failed, and the closing box counts them.

A demo shows what the commands do. When a command gets something wrong, the demo reports
the step as failed. File an issue for the command instead of working around it here.

| Path | Contents |
| --- | --- |
| `scripts/` | the demos, and `lib.sh` with their arguments, colors, and drawing |
| `suite/` | one case for each script |
| `src/bin/demos.rs` | the suite's adapter, which is not installed |
| `linux.py`, `linux.Dockerfile` | the same cases on the Linux reference image |
| `faults.sh` | one broken command or hostile name at a time, which `linux.py` runs too |

## Installing

The image holds the scripts in `/usr/share/demos`. `/home` is a separate disk, so at
each boot init links them into `~/bin` of the box's user
([layout](../../../docs/users/layout.md)). The links follow an update of the scripts. An
interactive bsh puts `~/bin` at the end of `PATH`.

`bdev sync-userland` replaces the scripts in `/usr/share/demos`, and the new init. The
links themselves appear at the next boot.

## Checking

```sh
bdev --host arm64-dev test demos
```

The goldens come from the GNU and Linux tools, not from ours. Build the image of
bcapture (`build/wonderland/tools/bcapture/README.md`), add GNU patch, and build our commands for Linux:

```sh
docker build -t breenix-demos -f userspace/commands/demos/linux.Dockerfile userspace/commands/demos
CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld cargo build --release \
  --manifest-path userland/Cargo.toml -p bu --target aarch64-unknown-linux-musl
userspace/commands/demos/linux.py breenix-demos --write
userspace/commands/demos/linux.py breenix-demos userland/target/aarch64-unknown-linux-musl/release/bu
```

The last command runs the 11 cases twice, with the image's tools and with ours first on `PATH`,
as an ordinary user. It also runs `faults.sh` with each.
A few commands of ours build only for Breenix, such as `ps` and `free`. The image's versions
stand in for those on Linux, and the suite on a box runs ours.
