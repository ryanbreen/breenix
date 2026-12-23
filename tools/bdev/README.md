# On-box builds and tests

Install the Mac driver with `cargo install --locked --path tools/bdev`.
It is written in Rust to reuse the existing source snapshot and bsync engine.

For tests, create `~/.config/breenix-devbox/bdev.json` with the alias from
your OpenSSH config and the absolute path to the dedicated source mirror
on the box. Replace the example path with your remote home path.

```json
{
  "host": "devbox",
  "source": "/REMOTE/HOME/src/breenix"
}
```

Set `"jump": "bastion"` to use the specified OpenSSH bastion alias via
ProxyJump, or set ProxyJump in the alias's OpenSSH config. An alternate
OpenSSH configuration file can be specified with `ssh_config` in the
JSON. To use a different bdev configuration, pass `--config FILE` before
`test`, or name another host with `--host`. By default bdev finds the JSON-capable btest on the SSH exec PATH.
For a bootstrapped copy in `~/bin`, set `"btest_path": "/REMOTE/HOME/bin/btest"`
using its absolute path on the box.

## Name a host

`--host ALIAS` reads `~/.config/breenix-devbox/ALIAS.json` instead of
`bdev.json`. It works for `test`, `sync` and `build`. The last two also need
`"cache"`, the absolute path of the build cache on the box, which must be
separate from the source mirror.

```sh
bdev --host arm64-dev test yes
bdev --host arm64-dev sync --delete
bdev --host arm64-dev build bobj
```

`arm64-dev` is the [ARM64 development VM](../../docs/dev-vm.md);
`scripts/devvm.sh build` writes its configuration.

## Test and build

From a Breenix checkout:

```sh
bdev test yes
bdev test --changed
bdev test --changed --base HEAD
```

`bdev test --links /usr/libexec/breenix/bu head bu` runs the named suites
through the multi-call binary in that directory on the box. It syncs the
suite data without a build, and it cannot be combined with `--changed`.
See [btest](../../userland/btest/README.md#run-suites-through-the-multi-call-binary).

`--changed` uses `git diff --name-only origin/main...HEAD` and includes
uncommitted paths. Use `--base HEAD` to isolate uncommitted edits. The Mac
uses Cargo metadata for preflight and sends changed paths on stdin to
`btest run --changed - --json` for selection on the synced tree.
The driver reports CPU use during sync. Workspace manifest, lockfile
and bu-sys changes select the full set of available suites. With no selected suites,
the command exits successfully without connecting. Both forms require a local
`userland/Cargo.toml`. The explicit form requires a local suite for each requested
package. It sends up to 25 packages in one btest invocation, because the box's
shell refuses a command of 64 or more words. A longer list, such as the core
suites, runs in batches over the same connection:

```sh
BTEST_ALLOW_ROOT=chroot,hostname \
  bdev --host arm64-dev test $(grep -v '^#' userland/core.tsv | grep -v /)
```

`chroot` and `hostname` have privileged suites, which fail without that
[approval](../../userland/btest/README.md).

The batches give one summary, with the box's own report for each under `paths`.
If a batch returns no summary, the run stops and fails. The saved summary then
has an `error` that names the suites left, and `release_records.py` refuses it.
When that is the first batch, the run does not save a summary.

Each command for a configured host holds a local lock for its box: commands for one box take turns, and
other boxes do not wait. The test command uses a single SSH
ControlMaster for bsync, stamp publication and btest. It mirrors
deletions inside the listed roots, streams JSON case lines and the final
summary, and saves the summary to
`~/Library/Caches/breenix-devbox/runs/<utc-seconds>-<nanoseconds>.json`.
The exit status comes from btest, and is the highest of a batched run's. Cargo builds and cases run on the box.

For standalone source sync and self-host builds on a host without a
configuration, specify the SSH login, the absolute source directory on the box and a separate remote cache.

```sh
bdev --host "$BOX_LOGIN" --source "$BOX_SOURCE" --cache "$BOX_CACHE" sync
bdev --host "$BOX_LOGIN" --source "$BOX_SOURCE" --cache "$BOX_CACHE" build bobj
```

Serialize syncs and builds for each checkout on the box. Run long syncs
as a detached Mac process with a log. The source directory must be
dedicated to the sync. Use `sync --delete` when a dedicated mirror needs
to reflect removed or renamed source files. This authorizes removal of
unexcluded paths inside the listed roots only. Without that flag,
preflight refuses plans that require removal. Sync skips bsync's reserved
`.bsync-*` staging paths, so interrupted uploads can be resumed while
their temporary files remain untouched.

After preflight, the driver removes the previous tree stamp before
applying any changes. If an interruption leaves no stamp, builds refuse
until a sync completes.

The sync stages tracked and unignored files from the allowlisted roots
and uses the bsync engine once per root. `sync.json` lists the roots and
exclusions. When the userland workspace exists, Cargo metadata adds its
repository-local library dependencies. After all roots have transferred,
the driver publishes `.btest-tree.json` atomically via `bput`. That stamp
records the commit, local `origin/main` ref, ancestry and dirty state,
and one SHA-256 per root. Each root digest covers the sorted bsync paths,
modes, file sizes and file digests.

The build command uses the E25 self-host recipe for packages in
`toolchain/`. It reads `/opt/breenix/rust/CURRENT` on the box and uses
the selected Cargo, compiler, sysroot and linker by full path. The toolchain
ID's architecture selects the target and the pinned outputs to check.
The command writes the build diagnostics to stderr and a single JSON
result to stdout. The result includes the SSH elapsed time and the box's
elapsed time when reported by `time`. For packages with E25 output pins,
it includes and checks the on-box artifact SHA-256. The pinned bobj
artifact is `libbobj.rlib`.

## Update a running box's userland

`sync-userland` brings a box's installed userland to a commit without a restart.
It does not run suites.

```sh
bdev --host arm64-dev sync-userland --dry-run
bdev --host arm64-dev sync-userland
bdev --host arm64-dev sync-userland --only id
bdev --host arm64-dev sync-userland --rollback
bdev --host arm64-dev sync-userland --status
```

`--commit REF` picks any other commit, merged or not; the default is the local
`origin/main`.
Serialize these runs with other users of the box, as for `sync`.

1. It reads `vm/source-commit` beside the development VM's `ssh_config`. When
   that record is absent, it reads the running kernel's `commit=` field from
   `/proc/version`. A missing, unknown, or malformed commit stops the sync.
   For a `-dirty` build, the comparison covers the named commit and cannot
   account for local edits. A kernel-only flash can leave an older commit in
   `/usr/lib/breenix/userland.json`, so that file cannot identify the kernel.
2. It warns, and names the paths, when the running kernel's commit and the target
   differ in `kernel/` or another input of the boot image (`IMAGE_INPUTS` in
   `src/userland.rs`), then goes on. The sync does not send those: use
   `scripts/devvm.sh kernel` for the VM or `metal-run install-persistent
   --kernel-only` for the R240.
3. It checks the target out in
   `~/Library/Caches/breenix-devbox/userland/source` and builds the userspace
   and the ext2 image there with the scripts the image build uses, with Cargo
   offline. It stops if the build changed a tracked file, such as a lock file.
   With `--only`, it builds and lays out the named commands alone, without an image.
   A sync after `--dry-run` of the same commit compiles nothing again. One build runs at a
   time on the Mac, and the next one can start while this sync's files go to the box.
   For a commit from before `build.sh -p`, it still builds the whole image.
4. It compares `/bin`, `/sbin`, and `/usr` in that image with the box, and prints
   `ADD`, `REPLACE`, or `REMOVE` for each difference. `--dry-run` ends here.
5. It creates the sync's own
   directory, `/var/lib/btest/userland-sync-<time>`, readable by root alone. It sends
   each new file there, checks its SHA-256, and makes a hard link there to each file it
   will replace. Last, it puts the new files in place. Each change first checks that
   the path still holds the file that the sync found there. The link for a new command
   fails if the name exists, and a removed file is checked again before it is deleted. A
   replacement is a separate check and rename, because the kernel has no rename that
   names the file it expects. Running programs keep the file they started from.

`--only COMMAND` installs the named commands from `/bin`, `/sbin`, `/usr/bin`, and
`/usr/sbin` alone, and can be repeated. If the command is a link, the file it runs is
installed too. The box's recorded commit then stays the same. A command with several names
keeps the old file under the others. The next whole sync makes them one file again.

The image and sync builds use the same userspace recipe. It remaps checkout
paths and gives rustc stable crate identities. The sync still compares the SHA-256
of the complete file, its size, mode, and ownership, and checks hard links.
An image built before this change can still need a one-time replacement.

A userland sync sends no source. `test` sends its own, and `build` needs a `sync` first.

The record is `/var/lib/btest/userland-sync.json`. It is separate from btest's
`installed.json`, whose readers expect one history per package. It holds the
image's commit, the userland's commit, and each sync's changes with the name, path,
and the old and new file's device, inode, SHA-256, mode, and owner. The directories of the
last three syncs, with the files they replaced, stay on the box. Another system image starts
a new record, and a new kernel alone does not. In a name that is not UTF-8, the record writes each stray byte as the
character U+E000 plus that byte.
`--status` prints both commits and the last complete sync. A sync that stopped partway
is under `interrupted`.

`--rollback` undoes the last sync, and also one that stopped partway. It renames the
replaced files themselves back, so each is again the same inode, with the hard links it had.
It changes only the paths in the record. Then it deletes what the sync put in its
directory, and the directory if it is then empty. It refuses, before any change, if
the directory is not the one the sync made, or if a path was modified on the box since that
sync. That includes a replaced file modified through another hard link. `btest rollback` likewise refuses a
package whose file a sync has replaced.

A sync does not remove a command that the target commit no longer has. If the command
moved to another of those four directories, the old copy goes only when it is still what
a recorded sync installed. Otherwise the sync prints `KEEP` and leaves it, as the first
sync after an image does. An image from before BusyBox left Breenix still has it, as
`/bin/busybox` and as the libc suite's corpus in `/usr/libexec/breenix/libc/bin`, where
each applet is a hard link to it. A whole sync removes `/bin/busybox`, whatever file it is,
and each name, hidden ones included, in that directory or in the four command directories
that is the same file (device and inode) as BusyBox, so a link such as `/usr/bin/ash` goes
too. A copy with the same bytes is another file and stays. The directories stay, and a
rollback brings the names back. A sync with `--only` leaves them. A sync does not touch `/etc`, `/lib`,
or the image's own records in `/usr/lib/breenix`. New services and configuration
therefore arrive with the next image.

Run the Mac checks with `cargo test --locked --manifest-path tools/bdev/Cargo.toml`.

The two `same_commit_` tests need the pinned Rust fork, the image build tools,
and e2fsprogs. They cross-build ARM64 commands in two temporary trees and
compare local ext2 images without connecting to a box. After
`scripts/rust-fork.sh sync`, run them from the repository root with
`nice -n 15 python3 scripts/host_safety.py test --offline --manifest-path tools/bdev/Cargo.toml -j 8 --bin bdev -- same_commit_ --test-threads 8`.
