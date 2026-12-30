# Stage the hosted Rust toolchain

Run the stager on the Mac with Python 3.11 or later and the Rust host toolchain's
`llvm-tools` component. It consumes retained E25 artifacts. The K5, K6, K7 and
hosted libc pins are under `toolchain/rust-host/`, `e6/<arch>.json` there
pins the tool target, linker and runtime, and `developer/<arch>.json` pins the
compiler, its tools, and the libraries for programs written on Breenix. The same
directory holds the `devbox-x86_64.json` pins for the linker and loader from the E25 self-host
companion. The stager refuses a file that differs from its repository pin.

```sh
out="$HOME/Library/Caches/breenix-devbox/toolchain"
scripts/devbox/toolchain.py stage --arch x86_64 --out "$out"
```

`--arch aarch64` stages the toolchain for the
[ARM64 development VM](../../docs/dev-vm.md). The same steps apply with
`aarch64` in place of `x86_64`. Build its linker and runtime first with
`userspace/programs/build.sh --arch aarch64` and `--rust-link`, `--kd-libc` and
`--kd-loader` in turn.

The command prints the version directory name. Use `--developer`, `--sysroot`,
`--fixture`, `--cargo`, `--bld` and `--kd` to point at retained artifacts when
they are outside the default build directories. The `--bld` directory contains
`bld`, and the `--kd` directory contains `ld-breenix.so` and `libc.so`.

The version contains `bin/`, `lib/`, both target specs and the tool target's
sysroot. It is also an ordinary Rust toolchain of the host
`<arch>-breenix-hosted`, whose library is in `lib/rustlib`. Its
`MANIFEST.json` records the fork commit and each payload's size,
mode and SHA-256. The version's manifest hash covers that JSON before adding
the `id` field. Each version keeps a separate runtime copy in
`"${out%/*}/runtime/$id"`. For an existing installation staged with the old
architecture-named runtime directory, stage its pinned artifacts under a fresh
output parent to create the versioned copy without modifying the box.

## Build the developer tools

rustc, rustdoc, clippy, and rustfmt share one `librustc_driver`, so they come from one
build, `scripts/rust-host/rebuild_hosted_rustc.py k5 ARCH --tools`, whose inputs the
[K5 record](../../toolchain/rust-host/k5/README.md#rebuild-a-historical-hosted-link-set)
describes: a stage-1 build for x86-64, and `--mode pgo` for ARM64.
`scripts/rust-host/developer_sysroot.py build` makes the host's library: std with
backtraces, `proc_macro`, and `test`. Its `capture` then puts both and `bld` in one
folder, and writes the pins. A library that lacks a crate is refused, there and by
the stager:

```sh
scripts/rust-host/developer_sysroot.py build --arch "$arch" --twin "$mac_rustc" \
    --libc "$capture/lib/tools/libc.a" --libc-so "$runtime/libc.so" --out "$library"
scripts/rust-host/developer_sysroot.py capture --arch "$arch" --tools "$rebuilt/stage" \
    --library "$library" --bld "$bld" --out "$developer"
```

## Move the x86-64 Rust library

The x86-64 commands are compiled against the Rust library of the toolchain,
and linked with the C library and the linker script of the commit that they
are built from. The build makes those two itself, so a change in
`libs/libbreenix-libc` needs no new toolchain.

The Rust library comes only with a toolchain. The program build stops when its
sources are newer: `rust-fork.toml`, the standard library's overlay in
`toolchain/targets/e6`, `x86_64-breenix.json`, or `libs/libc`. One command
makes the new toolchain, in about two minutes, with no box and no boot:

```sh
scripts/devbox/toolchain.py renew  # --version DIR, or BREENIX_E6_DEVBOX
```

The compiler, its tools, Cargo, linker, and runtime stay the same, so they come from the
version it replaces, which stays beside the new one. It writes
`toolchain/rust-host/e6/x86_64.json`, `toolchain/rust-host/developer/x86_64.json`, and the pins in
`bcargo`: run it in your own worktree, and commit all three. Then replay the x86-64 self-host and D1 Mac
receipts under `toolchain/rust-host/`, and set `BREENIX_E6_DEVBOX` to the new
version.

A box that compiles for itself uses the C library in its toolchain, as it was
when that was made. `bdev sync-userland` says so when it is older.

## Build the x86 development image

Set `BREENIX_E6_DEVBOX` to the staged version directory above, for the
userspace build and the image build. The builder takes the pinned K5 and K7 Mac
executables from the durable store under `~/.local/share/breenix`. Cargo is
`pinned-inputs/<mac_cargo_sha256>` from [`k7/x86_64.json`](../../toolchain/rust-host/k7/x86_64.json).
The compiler, with its driver and Mac standard library, is the archive
`pinned-inputs/<mac_rustc_closure_sha256>` named by
[`devbox-mac.json`](../../toolchain/rust-host/devbox-mac.json). The builder
extracts it once to `toolchain/k5-mac/<the same digest>` and runs `bin/rustc`
from there. `BREENIX_MAC_RUSTC` and `BREENIX_MAC_CARGO` select other copies,
and the builder checks both digests either way. Keep these inputs in the
store as well as in any cache folder. Run
`scripts/create_ext2_disk.sh --arch x86_64`. It builds the native
`bld` from this checkout and builds the userland binaries with the frozen offline release
recipe and selected sysroot. One Cargo call builds every package that agrees on the
features of what it shares, so each program is the one that `btest install` builds alone.
`target/dev-base/guest` keeps Cargo's outputs, in a directory for each workspace, so the next
build compiles only what changed.
Cargo compares file times, so the build first gives a new time to each source whose bytes differ
from the last build's, which `target/dev-base/sources.json` holds.
`userspace/programs/build.sh --arch x86_64` installs the commands built here, and with `-p`
builds only the named ones here. Without
`BREENIX_E6_DEVBOX` it builds them with the host's compiler and linker, for images that
have no development toolchain. An image build without it refuses the commands of a build with it:
run `build.sh` again. `btest install` and this build use the same temporary
workspace layout from `userspace/commands/btest/bootstrap/workspace.sh` to keep checkout paths
out of Cargo's crate hashes. The builder checks each SHA-256 against the Mac receipt and
reads the bytes back from ext2. The image records the source commit and
installed paths in `/usr/lib/breenix/userland.json`. The paired publisher
compares this inventory with the latest entry per package in shared
`/var/lib/btest/installed.json` before archiving local changes.

The image takes `bcargo` from `userspace/commands/btest/bootstrap/bcargo`. Run
`bcargo --verify` on the box to check the selected x86 manifest, the files of the
toolchain, the compiler identity, and the K5 hello object, and to compile and run a
small program. It does not compare the runtime in `/lib`, which is newer than the
manifest's once the programs of the box were synced.
For a new toolchain, update the canonical manifest pin and the E6 Mac
twin object and version pins in the launcher together.

`scripts/check-layout.py --dev-base IMAGE` checks the shared table plus
[the dev image rows](layout.tsv), including the empty toolchain directory.
Keeping these rows separate preserves the shared placement table compiled
into the on-box publisher. Toolchain versions stay on shared storage.

For a paired build, copy each `target/dev-base/*.sha256` receipt and
its matching executable from the trusted Mac build to a private
directory on the boot host. Set `BREENIX_DEV_BASE` to that directory
when invoking the paired deployment. The builder compares the receipt
with the transferred bytes and its own source inputs before staging.
It adds the commands and runtime after retrieving the cached seed.
`build.sh --stage`, which `bdev sync-userland` uses, takes them from that directory after the same comparison.
The receipt detects stale or incomplete transfers and assumes a trusted sender.
For `--replace-usr`, also set `BREENIX_E6_DEVBOX` on the boot host to the
staged version matching the running system. This operation preserves the
installed selection and runtime.

## Install and activate

Create `/opt/breenix/rust` with `sudo -n mkdir -p -m 0755` before using
`bsync --sudo`. Set `host` to your SSH destination and `id` to the staged
version. Sync `"$out/$id"` to `"$host:/opt/breenix/rust/$id"`. Check the
installed files against the Mac's manifest, including ownership and modes.

Publish the selection as `/usr/lib/breenix/rust-current` in the paired
userspace inventory. Include the version's matching runtime from
`"${out%/*}/runtime/$id"` under `/lib`. `scripts/devbox/toolchain.py release
--version "$out/$id" --image ext2.img` writes both into a root, and
`scripts/metal/metal-build` runs it when `BREENIX_E6_DEVBOX` names the
version. The paired deploy refuses an E6 root without them. Without
`BREENIX_E6_DEVBOX`, the deploy uses the version the box's running root
selects: it reads that version's `MANIFEST.json` and `/lib` runtime over
SSH into this layout, and the same release check applies. To switch the
R240 to another version, copy `"$out/$id"` and `"${out%/*}/runtime/$id"` to the boot host with the
same layout and set `BREENIX_E6_DEVBOX` to the copied `<out>/<id>` for
`metal-run install-persistent --paired`. metal-run carries the manifest and
runtime into its build container, and uploads the version to
`/opt/breenix/rust/.incoming-$id`, then renames it to `/opt/breenix/rust/$id`
once its digests match, when the box lacks it; a version already there must
match the staged files. The build refuses a version that is not this
commit's E6 toolchain (`toolchain/rust-host/e6/x86_64.json`). The paired installer validates the
version's manifest and the generation's runtime before publishing and again
after the trial boots.

On the first paired deploy the installer copies the current selection into
the running and retained rollback roots, then makes
`/opt/breenix/rust/CURRENT` a symlink to `/usr/lib/breenix/rust-current`.
The legacy inventory keeps the inherited selection. A paired inventory
can name a different version.

## Upgrade and roll back

Keep the installed version directories for the current and previous pairs.
Stage new version directories under their own IDs and use the
[paired metal deploy](../../docs/metal/paired-generations.md) to switch the
selection and runtime together. The previous pair restores its selection
and runtime together on rollback.

## Use the selected toolchain

`/usr/bin/rustc`, `cargo`, `rustdoc`, `rustfmt`, `cargo-fmt`, `clippy-driver`, and
`cargo-clippy` run the tools of the version that
`/opt/breenix/rust/CURRENT` names, and say so where there is none. They build for
the machine they run on, with the version's own library and linker. So `cargo run`,
`cargo test`, `cargo fmt`, `cargo clippy`, and `cargo doc` work as elsewhere, and
`RUST_BACKTRACE=1` has names and lines. With `--target <arch>-breenix`, rustc takes the
library that the commands of Breenix are built with. That one has no `test` and no
backtraces, and rustdoc and clippy do not take it. Without a library for the host in
`lib/rustlib`, as in a version from before December 29, 2026, rustc compiles for the
target of the commands alone, so the scripts and the toolchain can come in either order.
The scripts are in
[userspace/programs/share/rust](../../userspace/programs/share/rust). A build that
wants to choose the flags itself, as `bdev build` does, invokes
`/opt/breenix/rust/<id>/bin/rustc` and `/opt/breenix/rust/<id>/bin/cargo`, and sets
`RUST_TARGET_PATH` to `/opt/breenix/rust/<id>/targets`.

Run the Mac checks with
`python3 -W error -m unittest tests.devbox_toolchain_test`.
