# On-box builds and tests

Install the Mac driver with `cargo install --locked --path tools/bdev`.
It is written in Rust and shares its comparison of two source trees with bsync.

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
using its absolute path on the box. `"cloud": true` names a machine that
[`google-image`](../../docs/cloud/google-compute-engine.md#updates) made.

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

`bdev test --installed head cat` runs the named suites on the programs that the box
has. It builds nothing, and it cannot be combined with `--changed`.
See [btest](../../userspace/commands/btest/README.md#run-suites-on-the-installed-programs).

`--changed` uses `git diff --name-only origin/main...HEAD` and includes
uncommitted paths. Use `--base HEAD` to isolate uncommitted edits. The commands are
Wonderland's, in the commit that `scripts/lanes.py wonderland [PATH|REF]` puts in this
checkout, and its changes since Wonderland's `origin/main` count too. The Mac
uses Cargo metadata for preflight and sends changed paths on stdin to
`btest run --changed - --json` for selection on the synced tree.
The driver reports CPU use during sync. Workspace manifest, lockfile,
and bu-sys changes select the full set of available suites. With no selected suites,
the command exits successfully without connecting. Both forms require a local
`userland/Cargo.toml`. The explicit form requires a local suite for each requested
package. It sends up to 25 packages in one btest invocation, because the box's
shell refuses a command of 64 or more words. Wonderland's packages and those of
`userspace/commands` are separate workspaces, so they get separate invocations. A longer list, such as the core
suites, runs in batches over the same connection:

```sh
BTEST_ALLOW_ROOT=chroot,hostname \
  bdev --host arm64-dev test $(grep -v '^#' userland/core.tsv | grep -v /)
```

`chroot` and `hostname` have privileged suites, which fail without that
[approval](../../userspace/commands/btest/README.md).

The batches give one summary, with the box's own report for each under `paths`.
If a batch returns no summary, the run stops and fails. The saved summary then
has an `error` that names the suites left, and `release_records.py` refuses it.
When that is the first batch, the run does not save a summary.

Each command for a configured host holds a local lock for its box: commands for one box take turns, and
other boxes do not wait. The test command uses a single SSH
ControlMaster for the sync, stamp publication and btest. It sends what the
named suites need: the listed roots without `toolchain/`, and without the
`suite/` directory of any package that the named ones do not use, and removes those
from the box's mirror. Run `bdev sync` before the next `bdev build`. The command
streams JSON case lines and the final summary, and saves the summary to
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
preflight refuses plans that require removal.

After preflight, the driver removes the previous tree stamp before
applying any changes. If an interruption leaves no stamp, builds refuse
until a sync completes.

The sync stages tracked and unignored files from the allowlisted roots,
asks the box once for the modes and SHA-256 of what it has, and sends the
files that differ as one compressed tar stream. The others keep their times, so
Cargo does not rebuild them. `sync.json` lists the roots and
exclusions. Cargo metadata adds the library dependencies of the commands' two
workspaces. The root under `breengel/` is BreenGL's check of drawing commands, which `libs/gpu-abi` links to. After all roots have transferred,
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

## Update a running box's programs

`sync-userland` puts programs on a running box without a restart. It does not run suites.
Run it from a Breenix checkout, with the Wonderland, Gus Kit, and BreenGL repositories beside the main one:

```sh
bdev --host arm64-dev sync-userland ls sort
bdev --host arm64-dev sync-userland
bdev --host arm64-dev sync-userland --wonderland ~/code/wonderland.worktrees/my-topic ls
bdev --host arm64-dev sync-userland --guskit ~/code/guskit.worktrees/my-topic guskit
bdev --host arm64-dev sync-userland --commit origin/main
bdev --host arm64-dev sync-userland --commit origin/main --breengel ~/code/breengel.worktrees/my-topic
bdev --host arm64-dev sync-userland --status
```

The first is the daily step: the named commands, from Wonderland's `main`. The second
takes every program that a change in Wonderland since the box's own commits can reach,
through a crate it uses or a file it embeds. In the manifest of Wonderland's workspace, a
profile section for one package counts as a change of that package. The list of members and
a new or removed entry of `[workspace.dependencies]` count for nothing, because the packages
that they concern change too. Any other change there takes every program.
`--wonderland` is another branch or commit, or the path of a checkout, whose commit it
takes. Commit first, because the box records what it runs. `--guskit` is the same for Gus Kit,
and a sync without names takes `guskit` when its commit differs from the box's. A box whose
userland is from before Gus Kit had a repository of its own refuses `--guskit` until a whole
sync with `--commit origin/main`. No commit in Breenix is involved: these syncs build with the
libbreenix of the Breenix commit that the box's userland is already at.

The libraries that draw are BreenGL's. Without `--breengel`, a sync takes the commit that `breengel.toml` names in its
Breenix commit, so a new BreenGL reaches a box with the Breenix commit that names it. `--breengel` is another branch or
commit, or the path of a checkout, as for `--wonderland`. A program is built again when a library that it uses differs
between the BreenGL that the box has it with and this one. Without names, it looks at the commands and at Gus Kit. The desktop
and the other programs of `userspace/programs` come with `--commit` and no names, or by name, and a sync says so when it
leaves them behind. The kernel takes three of BreenGL's libraries: the console's font, the check of what the screen
shows, and the check of drawing commands. Where they differ from the running kernel's, the sync names their files
under `breengel/`.

`--commit REF` moves the box's whole userland to another Breenix commit, merged or not,
with Breenix's own programs, and the shared C library and its loader, `/lib/libc.so` and
`/lib/ld-breenix.so`, built from that commit. With names, it builds only those from that
commit; the path of either library names both. A whole
userland needs a commit whose `scripts/create_ext2_disk.sh` has `--root`.

No whole sync brings what only our tests need (`for_tests` in `scripts/cloud/left_out.py`). Of what a box has of that, it
retires the files that an earlier whole sync installed and that still have the same bytes. It takes nothing else: no
account, group, key, or home, and no file that the record does not know, because the image brought it. If such things
of the tests are left, the sync says so in one line at its end, with the commands that remove them.

Such a whole sync brings the defaults of `/etc` too, in `/usr/share/factory/etc`, and then runs `/sbin/etc-reconcile`
on the box, which does what the box's next start would do ([layout](../../docs/users/layout.md)): a new file goes to
`/etc`, a file that nobody changed takes its new text, and one that somebody changed stays, and gets the new
text beside it as `.factory`. A running service reads its settings when you restart it, or, for the service table,
when you run `svc reload`. No file is removed from `/etc`, also not one whose default is gone. The record says that
`/etc` is of a commit only after the reconciliation has ended well. If it fails, or the connection ends before it, each
sync says at its end that it is outstanding, and the next one, of some programs or of all, runs it. A root that outlives its images, as the R240's, keeps its own accounts, so a sync does not
bring it the defaults of `passwd`, `group`, and `shadow`. The groups that own files of the system, such as `daemon` and
`mail`, are added where they are missing.

At its end a sync says in four lines which Breenix commit each part of the box is from, and which part is still from an
older one: the programs, the files of `/etc`, the kernel, and the toolchain. A sync brings neither of the last two.
The line of `/etc` names each file that is not the default there, because somebody changed or removed it, because
the rules leave it to the machine, as `hostname`, or because the commit has no default for it now.

`sync-userland NAME --commit REF` can take a program from a commit that does not have all of the box's, for example an
older one. A fifth line then names it, here and after each later sync, until one without names brings it forward.
The record does not list the libraries and the programs of `userspace/programs`: that sync alone names them, and only one
with `--commit` and no names brings them forward.

For a box whose configuration has `"cloud": true`, a sync also leaves out what the image does: the test programs, the
defaults of `/etc` that are the machine's own, and some services. `scripts/cloud/left_out.py` has the one list. An older
bdev, which does not filter the services, gets the answer that leaves their table out. The
record of such a box outlasts a new kernel. A box
without the Rust toolchain takes programs for the processor that `uname -m` names.

Every sync also brings the files that no build makes, where the box lacks one or has another: the
fonts of `fonts/`, Wonderland's text orders, the license texts of `/usr/share/doc`, the root certificates in
`/usr/share/ca-certificates`, and the manual pages of `/usr/share/man` with their index. Every sync also looks for
`/etc/ssl/certs/ca-certificates.crt`, and makes that link to the certificates on a box that has nothing there.

`/usr/share/man` is the system's, as `/usr/bin` is: a page there that the checkout has too is written over, whoever put
it there. Pages of one's own belong in `/usr/local/share/man`, where no sync writes. A sync retires the page of a command
that is gone only if an earlier sync put it there and it is still the same. If somebody changed it, it stays, and the
sync names it (`KEEP`). A page that no command has and that no sync brought, because it came with the image or from
somebody, stays without a word.

A sync that brings an sshd first adds `/etc/ssh/sshd_config` to a box that has none, because without that file sshd
allows passwords, and root with a key. One that is there stays as it is.

At its end a sync names each process that still runs a replaced file, a program or a
library, and `--status` lists them under `outdated`. Restart those to use the new files.

Wonderland names the oldest Breenix it needs, in `libs/libbreenix/Cargo.toml`, and Gus Kit in
`app/Cargo.toml`. The sync stops, before it builds, if the box's kernel or the libbreenix to build with is older.
The other way around, `programs` in `kernel/Cargo.toml` names the oldest Breenix whose programs that kernel can run. The
sync stops if its commit is older than the box's kernel needs, and what sends a kernel alone stops if the box's programs
are.
Serialize these runs with other users of the box, as for `sync`.

1. It reads the box's record, and the commit of its kernel: `vm/source-commit` beside
   the development VM's `ssh_config`, or else the `commit=` field of the box's
   `/proc/version`. A missing, unknown, or malformed commit stops the sync.
   For a `-dirty` build, the comparison covers the named commit and cannot
   account for local edits. A kernel-only flash can leave an older commit in
   `/usr/lib/breenix/userland.json`, so that file cannot identify the kernel. It does
   name the Breenix commit of the programs, on a box without a record. If neither says it,
   a sync needs `--commit`.
2. With `--commit`, it warns, and names the paths, when the running kernel's commit and
   the target differ in `kernel/` or another input of the boot image (`IMAGE_INPUTS` in
   `src/userland.rs`), then goes on. The sync does not send those: use
   `scripts/devvm.sh kernel` for the VM, `metal-run install-persistent
   --kernel-only` for the R240, or `scripts/cloud/update-kernel` for a cloud machine.
3. It checks both commits out in `~/Library/Caches/breenix-devbox/userland/source-<arch>`, where
   only the files that differ get a new time, and builds there with Cargo offline, in 8 jobs
   or `CARGO_BUILD_JOBS`. It
   builds and lays out the programs in a directory of its own, and lists the owners that the
   Mac cannot set. No sync makes an ext2 image. For a whole userland the image's own scripts
   lay the directory out (`scripts/create_ext2_disk.sh --root`), so it has the links, manual
   pages, and other files of an image too. It stops if the build changed a tracked file, such
   as a lock file. Builds for the two processors run side by side. One for the same processor waits,
   and can start while this sync's files go to the box.
4. It compares the metadata and SHA-256 of each file with what the box has at its path, and
   prints `ADD`, `REPLACE`, or `RETIRE` for each difference in `/bin`, `/sbin`, `/usr`, and
   `/lib`.
5. It creates the sync's own directory, `/usr/lib/.userland-sync-<time>`, readable by
   root alone and on the same mount as the programs. To show that each directory it
   changes can take files from there, it links a test file into it and removes the link.
   Then it sends the new files in one compressed tar stream, and checks the SHA-256,
   size, mode, and owner of each. Last, it puts the new files in place. Each change first
   checks that the path still holds the file that the sync found there. The link for a new
   command fails if the name exists, and a retired file is checked again after it has moved
   (see below). A replacement is a separate check and rename, because the kernel has no rename
   that names the file it expects. Running programs keep the file they started from. The
   sync's directory goes when it ends.

A sync that stops partway needs no repair. Run it again: it installs what still differs,
and first removes the directory of the one that stopped.

The order of text in each language, `/usr/share/wonderland/orders`, is data that commands read
when they run. Any sync brings it when the box's differs from the file in that Wonderland commit,
and names it in the sync's `only` beside the commands. If nothing else differs, it goes without a
build. A Wonderland commit without the file leaves the box's alone.

If a named command is a link, the file it runs is installed too, and so is each symbolic link
to that file. The box's Breenix commit then stays the same. A command with several hard links
keeps the old file under the others. The next whole sync makes them one file again. Manual
pages come with a whole sync.

The image and sync builds use the same userspace recipe. It remaps checkout
paths and gives rustc stable crate identities. The sync still compares the SHA-256
of the complete file, its size, mode, and ownership, and checks hard links.
An image built before this change can still need a one-time replacement.

A userland sync sends no source. `test` sends its own, and `build` needs a `sync` first.

The record is `/var/lib/btest/userland-sync.json`. It is separate from btest's
`installed.json`, whose readers expect one history per package. It holds the
image's commit, the userland's Breenix commit, the Wonderland commit and version of each
program (`programs`, and `wonderland` for those not listed), Gus Kit's commit (`guskit`), BreenGL's (`breengel`, of a
program too), the Breenix commit of the
defaults in `/etc` (`factory`), that of defaults that wait for their reconciliation (`outstanding`), and each sync's changes with
the name, path, and the old and new file's device, inode, SHA-256, mode, and owner. Only records are in
`/var/lib/btest`, which can be on another mount than the programs. Another system image starts
a new record, and a new kernel alone does not. In a name that is not UTF-8, the record writes each stray byte as the
character U+E000 plus that byte.
`--status` prints the commits, the programs, and the last complete sync. A sync that stopped partway
is under `interrupted`, until the next one ends.

The replaced files are not kept, and there is no rollback: to go back, sync to the earlier
commit. Syncs from before December 23, 2026 left theirs in
`/var/lib/btest/userland-sync-<time>`, which nothing reads now. `btest rollback` refuses a
package whose file a sync has replaced.

A whole sync retires each file and link that an earlier whole sync put on the box and that the
target commits no longer have at that path. It deletes and copies none of them: it moves each, by a
rename, to `/var/lib/breenix/retired/<time>-<commit>/` with its whole path. The time is in UTC. No
rename leaves its mount, so what is on another mount than `/var/lib/breenix/retired` goes to a
folder at the top of its own: `/.breenix-retired/<time>-<commit>/` for a `/usr/bin` on `/`, and
`/usr/.breenix-retired/<time>-<commit>/` where `/usr` is a mount. Only root can enter these folders,
so nobody else can run an old set-ID program there. The file keeps its content, owner, rights,
attributes, and hard links. The sync says how many files went where, and one `mv` brings a file back:

```sh
mv /var/lib/breenix/retired/20261229T071903Z-4114878f5816/usr/bin/nano /usr/bin/nano
```

No sync removes a retired file. When there are more than three of the dated folders, each sync
says in one line where they are, how much they hold, and which command removes them.

The record decides what is a sync's: what is there must still be the recorded file, by its
device, inode, SHA-256, size, mode, and owner, or the recorded link. The last sync that names a
path counts, and no earlier one, so a path that was retired is nobody's, even if you bring the
same file back. An edit that you make while the sync runs goes with the file and is in the folder.
If you put a new file in its place at that moment, the new one goes back, and the sync stops with
`changed on the box during the sync`. The next one goes on. If a rename fails, the file stays, the
sync says why and goes on, and the next whole sync tries again. A box whose `mv` has no `--no-copy`
keeps its files until it has a newer one.
Everything else stays:

- a file that you put there, even with the same bytes, one that changed since, and a link that you made;
- a program that came with the image, or only with a sync of named programs;
- directories, the shared library, the fonts, the license texts, the text orders, and the root certificates;
- what a link that stays leads to, over any number of links, with all that is in a folder at the
  end: `/usr/lib/os-release` for `/etc/os-release`, or both `/bin/nano` and `/usr/bin/nano` for an
  `editor` that leads to the first one;
- what a file in `/etc` or a crontab names by its whole path: login shells, services, jobs, and programs in `sudoers`.
  A path that is only the beginning of such a name stays too;
- a file whose folder is behind a link, or for which the folder of retired files is one. That folder
  must also be root's, with mode 700; if you made it otherwise, the sync leaves it as it is.

The sync prints `KEEP` and the reason for each file that stays at a path that a sync once filled, or that a command moved from.
It does not see every use. Look for these yourself, and bring back what you need: a program that a
script outside `/etc` calls, one that is named without its whole path or by way of a linked folder,
one in a file that a link in `/etc` leads to, one of a service in `/run/breenix/services.d` or of an `at` job, and
what a link on another mount leads to. The sync looks at the links of `/`, and at those of `/bin`,
`/etc`, `/lib`, `/opt`, `/root`, `/sbin`, `/srv`, `/usr`, and `/var`, which can be mounts of their own.
In the home of each account in `/etc/passwd` it looks into `bin` and `.local/bin`, and no deeper. If
`/home` is a mount, it sees no other link there: when one leads to a program that is gone, one `mv` brings that back.

If a command moved to another of the four command directories, a sync of that command alone
retires the old copy too, by the same rules. An image from before BusyBox left Breenix still has it, as
`/bin/busybox` and as the libc suite's corpus in `/usr/libexec/breenix/libc/bin`, where
each applet is a hard link to it. A whole sync retires `/bin/busybox`, whatever file it is,
and each name, hidden ones included, in that directory or in the four command directories
that is the same file (device and inode) as BusyBox, so a link such as `/usr/bin/ash` goes
too, unless the box uses it. A copy with the same bytes is another file and stays. The directories stay. A sync of some programs leaves them, `/lib`, and the defaults of `/etc`. No sync touches
the image's own records in `/usr/lib/breenix`.

Run the Mac checks with `cargo test --locked --manifest-path tools/bdev/Cargo.toml`.

The two `same_commit_` tests need the pinned Rust fork and the image build tools.
They cross-build ARM64 commands in this checkout and in a second tree,
`target/bdev-cat-images`, and compare what each lays out without connecting to a box. Both keep
what they compiled, so the tests take seconds after the first run. After
`scripts/rust-fork.sh sync`, run them from the repository root with
`python3 scripts/host_safety.py test --offline --manifest-path tools/bdev/Cargo.toml -j 8 --bin bdev -- same_commit_ --test-threads 8`.
