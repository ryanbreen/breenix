# v2 userland layout

The implementation for the users effort's `layout` milestone uses
`libs/libbreenix/src/layout.tsv` for image directories, file metadata and
executable placement. `scripts/install-layout.sh` consumes it during image
creation, and `scripts/check-layout.py` compares the resulting ext2 image's
metadata with its directory, file, and link rows. The installer uses the same table
for generation mount-point modes. Test programs live under `/usr/libexec/breenix`,
including the libc suite's applet links, and so do the `test` and `deep` fixtures of the
tests' disk ([suites](../suites/README.md#the-tests-disk)) and the programs that only init, the boot checks, and the suites start. They are no commands of a
user, so they are not on `PATH`.

Places that a Debian user expects have their Debian names: `/etc/os-release`, `/etc/hostname`,
`/etc/issue`, `/etc/motd`, `/etc/fstab`, `/etc/localtime`, `/etc/subuid`, `/etc/subgid`,
`/etc/cron.d`, `/etc/at.deny`, `/etc/profile`, `/etc/bash.bashrc`, `/etc/logrotate.conf`, `/etc/network/interfaces`, `/etc/nginx/nginx.conf`, `/media`, `/mnt`, the
directories of `/usr/local`, `/var/log/{wtmp,btmp}`, `/var/log/account/pacct`,
`/var/log/sysstat`, `/var/mail`, and the links `/var/run`, `/var/lock`, and `/var/spool/mail`.
At boot init makes those that a machine from an older image lacks, and so does a sync of the whole system for the
directories of `/etc` and `/var`. Both also add the groups that the table names, such as `daemon`, unless the machine
has the name or the number already. The image has the folders `/dev`, `/proc`, and `/sys`, below what the kernel
mounts there, so that a listing of `/` names them, and a sync of the whole system makes them where they are missing.
It keeps `hostname`,
`fstab`, `subuid`, `subgid`, and `localtime` as the machine has them.

Each command is one file, in the directory that the table names. Scripts name
commands by the full paths of Debian, where `/bin` is `/usr/bin`, and `/sbin` is
`/usr/sbin`. So each name in one directory of a pair has a relative symlink in the
other: `/usr/bin/env` leads to `/bin/env`, and `/bin/gawk` to `/usr/bin/gawk`. The
commands that Debian has in `/usr/sbin`, such as `sysctl` and `losetup`, have a link
there too.

`/usr/share/doc` holds the license texts, which `scripts/licenses.py` takes from the
repositories: `breenix` has the license, its exceptions, and `THIRD_PARTY_NOTICES`
with each text that it links to, those of the fonts among them; `wonderland` has
those of the commands, `guskit` those of Gus Kit, `breengel` those of BreenGL, and `bcrypt-pbkdf` and `yescrypt-hash` the one of
each of those programs.

Init makes `/etc/machine-id` (machine-id(5)) at the first start, and keeps it from then on. An image has none, so
each machine made of it gets a number of its own. Where `/etc` cannot be written and the file is there and empty,
init makes a number for this start alone in `/run/machine-id` and binds that over the file. Where there is no
file either, the machine has no number: an image with a read-only `/etc` needs the empty file.

`/usr/libexec/yescrypt-hash` computes the yescrypt hashes (`$y$`) of passwords for the commands that
check them. They run it only by that path, and only while nobody but root can change it or a directory above it.

`BREENIX-USERLAND 2` completion records contain the generation ID and the line
`shared etc var opt srv tmp run`. The kernel binds those directories from
`/.breenix-shared`, binds `/root` from the partition root, and mounts `/home`
from the home partition. A v1 record continues to select its generation's
own `/etc`. The namespace's directory lookup, parent traversal and working
directory reconstruction use the selected bindings.

`/home` is a disk of its own, so an image cannot put files there. A `home` row
names a source directory, a directory under the account's home, and a user ID.
At boot, before services start, init links the source's executables into that
directory. The one row links the [demos](../../userspace/commands/demos/README.md)
from `/usr/share/demos` into `~/bin` of user 1000. Init makes the directory when
it is missing and leaves a name that is already there alone. It skips a home or
directory that the account does not own, or that is a symbolic link. A name that
the user deletes comes back at the next boot.

Before services start, init runs `sysctl -q --system`, which applies the
sysctl.d(5) files and then `/etc/sysctl.conf`. The image's own defaults are in
`/usr/lib/sysctl.d/50-breenix.conf`, and a file of that name in
`/etc/sysctl.d` replaces it. The image sets `net.ipv4.ping_group_range` to
`0 4294967294`, the whole group range, so `ping` needs no privilege; the
kernel's own default, `1 0`, admits no group. The suite modes leave init's
`main` before this step, so their cases start from the kernel's defaults.

The install intent carries `previous-userland` from the recorded current
slot's install identity. On the first v2 install, that complete v1 generation
supplies the initial `/etc` and `/var`; a legacy flat install supplies its
partition-root paths. Existing machine-store account lines override seeded
lines, and existing host keys are retained. Files seed through flushed
scratch files and rename; retries fill missing names. The `.layout-v2`
marker is published after seeding. Later v2 installs leave shared contents
in place.

Each generation keeps `/usr/share/factory/etc` and its own identity beside
that directory. Before services start, init applies the standard directory
metadata, creates the log files, clears `/tmp` and `/run`, and reconciles
factory files. `/etc/.breenix-factory` records the selected identity and
SHA-256 hashes. A generation change replaces unchanged defaults, installs
missing defaults, and preserves local edits with `.factory` siblings. It removes
nothing: a file whose default the image no longer has stays, and so does its row
in the record. A file that somebody saves while this runs stays too, because each
replacement exchanges the two files in one step and looks at what came out. Account files, SSH keys,
`sudoers`, `sudoers.d`, and `login.defs` are machine-owned. Missing system account lines
are added while existing lines are kept. Reconciliation applies in either
direction between v2 generations. A v1 rollback uses its own configuration;
the v2 shared data remains on the partition for the return.

A system that has `/etc/sudo.policy`, the policy format before sudoers(5),
gets `/etc/sudoers` from it once. Reconciliation writes the same grants in
reverse order, because the last matching rule decides in sudoers and the first
one decided before. It adds the rule for root, which needed no rule before, and
the include of `/etc/sudoers.d`. An old policy that sudo refused as a whole
gives no grants and waits: after its repair the next reconciliation migrates it. The marker `/etc/.sudo-policy-migrated` keeps the migration
from running again, and the old file stays for a rollback. Until the migration
has run, sudo and visudo read the old file as its translation. <!-- claim-lint:ok: userland/sudo/tests/policy.py test_the_old_policy_is_migrated, and libs/libbreenix/src/etc_reconcile.rs -->

A file's row in the factory record (`/etc/.breenix-factory`) is its
baseline: bytes equal to that row take the new default, and any other bytes
are a local edit. A file the record does not list, and any file when there
is no record or it cannot be read, is decided from shipped history instead:
it takes the new default only if its bytes are a default an earlier image
shipped. That history is the v1 `bshrc` and `hotkeys.conf` below, the two later
`bshrc` files that set `HOSTNAME`, and the 11 distinct service tables main shipped before the record existed on persistent
roots (`libs/libbreenix/src/legacy_etc/shipped`, SHA-256 rows taken from the
7 commits that changed `libs/libbreenix/src/service-tables/`). A local edit
is preserved with a `.factory` sibling, and a file larger than 1 MiB is always one. A sibling name that holds anything
but the previous recorded default stays as it is, and the new default goes
to the first free `.factory.N`. Scratch copies take fresh names too. The
administrator can review the siblings; the installer does not infer an old
pristine hash from live bytes.

A writable persistent root (a BreenFS generation mounted read-write as `/`)
keeps its own layout metadata and account databases, so init's boot work
there leaves out the layout table and the account rows. Its factory files
follow the rule above: an unchanged default takes the new image's bytes, and
a local edit stays, with a `.factory` sibling and an
`[etc-reconcile] kept local /etc/<file>` line on the console. A paired
flash's uncommitted trial stages those changes under `/run/breenix/etc` and
leaves the files of `/etc` untouched until its pair commits
(`docs/metal/paired-generations.md`, section 5).

`/etc/ssh/sshd_config` is no factory file. Init adds it where it is missing, before all of this and straight to
`/etc`, on a trial too, because without it sshd allows passwords, and root with a key.

A folder of the layout below `/etc` or `/var` that is missing is made. One that is there keeps its owner and
mode, with one exception: a folder that is there as `mkdir` leaves one for root gets those of the layout, and a
line on the console tells of it. That is one with root's group and mode 700, 750, or 755 where the layout has a
group of its own, and one with mode 755 where the layout has root's group and a set-group-ID or sticky bit. Each
folder is looked at once in the life of a machine, and `/etc/.breenix-folders` names those that were. After that
it is the administrator's, whatever its mode, so one that somebody makes private stays private. This holds for
each kind of root. Elsewhere, on a root that is the image's, each start gives the folders of the layout their owner
and mode again.

The standalone `/sbin/etc-reconcile` command reconciles configuration by the same rules without
clearing live `/tmp` or `/run` contents. `bdev sync-userland --commit` runs it after it has brought the defaults of a
commit, on every kind of machine. The users suite performs the same
startup preparation as init, retaining any error for its layout cases to
report through the suite runner.

Host verification covers installer operation failures, the v1-to-v2 binding
transition, interrupted reconciliation, local edits, rollback, symlink
refusal, volatile cleanup, executable lookup and manifest agreement. These
checks do not establish power-loss durability on unjournaled ext2. The lead
hardware sequence remains the v2 install, v1 rollback and return specified
in [the design](design.md#7-the-users-effort).

Ruling S11 assigns the exact su, passwd and sudo expectation to the admin
milestone's `su/setuid-set` case. `layout/setuid-set` walks the disk namespace,
excluding virtual mounts, and refuses set-user-ID or set-group-ID inodes not
listed with that mode in the design table. The installer applies the same
check to the new and retained generations before reporting install completion and
requesting slot promotion. No admin stub is installed.

On the first v1-to-v2 boot, byte-identical v1 `bshrc` and `hotkeys.conf`
defaults are recognized without a prior factory record and replaced with the
new program locations. Locally edited files stay in place with `.factory`
siblings: merge `/usr/bin` and `/usr/sbin` into a custom PATH and change custom
launcher commands from `/bin/blauncher` and `/bin/bterm` to `/usr/bin`.
