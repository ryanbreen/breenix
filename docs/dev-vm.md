# The ARM64 development VM

`scripts/devvm.sh` runs one persistent ARM64 Breenix on the Mac for building
and testing inside Breenix. It uses QEMU with HVF, 4 CPUs, 4 GiB of memory, a
BreenFS system disk and a separate BreenFS home disk. Both disks are kept when
the VM stops. Suite and acceptance boots do not use it: they keep their own
disposable disks and 512 MiB.

```sh
scripts/devvm.sh start            # boot in a window, detached, and wait for SSH
scripts/devvm.sh ssh              # log in; add a command to run just that
scripts/devvm.sh status
scripts/devvm.sh stop             # sync the guest, quit QEMU, keep the disks
```

The window opens on the screen with the menu bar and fills what the menu bar and the Dock
leave, with its title bar. It is an ordinary window; Control-Command-F gives the full
screen of macOS. The guest gets one pixel for each pixel of the screen under the
window, so nothing is stretched: a display that macOS shows as 2056 by 1329 points at 2x
has a guest of about 4112x2516. `start --resolution 2560x1600` names a fixed size instead, and `@1` or
`@2` after it the scale of the desktop. The size is read once, at `start`. If the screen
cannot be read, as in a login over SSH, or the size is less than 640x512 at `@1` or 1280x1024
at `@2`, the guest is 2560x1600, which is also what suite boots have.

The window is called `Breenix`, and shares the Mac's clipboard: Command-C and Command-V carry text between
programs of the two ([shared-clipboard.md](gui/shared-clipboard.md)). A VM in another `BREENIX_DEVVM_DIR` is a
builder's. Its window is called `Test: VM` and the folder's name, and it leaves the clipboard alone.

Everything lives in `~/Library/Caches/breenix-devvm/aarch64/`, or in
`BREENIX_DEVVM_DIR` when that is set:

| Path | Contents |
| --- | --- |
| `vm/system.img`, `vm/home.img` | the disks: 16 GiB and 64 GiB, sparse |
| `vm/boot-intent` | names both disks by volume UUID, so the kernel mounts `/` and `/home` read-write |
| `ssh_config`, `known_hosts` | the `arm64-dev` alias: loopback port 2222 to the guest's port 22, with the guest's host key |
| `launcher.pid`, `qemu.pid` | the detached launcher and QEMU |
| `launch.log` | the launcher's output |
| `toolchain/`, `runtime/` | staged toolchains, when `--out` below names this directory |

Both disks live only there. Clearing `~/Library/Caches` deletes them, so push
or copy out work you want to keep.

The VM is an ordinary `scripts/vm-persistent.sh` run with its disks sealed as
imported, so its boots do not count as suite evidence. It carries its own
marker, so `vm-persistent.sh qemu stop`, which deletes a suite run, refuses it.
QEMU and the builds run at nice 0. `status` shows what QEMU has.

The VM does not take the Mac's boot slot, so suite boots run beside it.
After a host crash, `start` reclaims an
empty boot lock only after checking for a live launcher and QEMU.
It checks port availability before launching and requires a login with the
pinned host key before reporting readiness. Relative cache paths resolve
against the directory where the command runs.

`stop` runs `sync` in the guest before it quits QEMU. If the guest cannot sync,
it is left running; `stop --force` skips the sync and quits, which the guest
sees as a power cut. The guest's `sync` does not propagate write errors.
A successful stop can therefore still lose writes if the host disk fills up.

## Update the userland

When only programs changed, update the running VM. QEMU and open sessions continue:

```sh
bdev --host arm64-dev sync-userland           # what changed in Wonderland since the VM's commands
bdev --host arm64-dev sync-userland less tar  # these two
bdev --host arm64-dev sync-userland guskit    # Gus Kit
```

`--wonderland` names another checkout or commit of Wonderland, `--guskit` one of Gus Kit, `--breengel` one of BreenGL, and
`--commit REF` installs the whole system of a Breenix commit but the kernel, with the new files of `/etc`. Those that
you changed stay, and it names them. When that commit changes the kernel
or another input of the boot image, it says so and goes on.
Each of these also brings the fonts, the text orders, the license texts, and the root certificates
that the VM lacks or has otherwise.
`build` and `upgrade` take their commands from Wonderland's main branch, Gus Kit from its own, and the libraries that draw from
the commit of BreenGL that `breengel.toml` names. `--wonderland` and `--guskit` name others of the first two. An image names a Breenix
commit, and with it the BreenGL of that commit, so another one is a change of `breengel.toml` on a branch.
[bdev](../tools/bdev/README.md#update-a-running-boxs-userland) describes the
record it keeps and what it leaves to the next image.

## Change the kernel

The VM boots from `vm/kernel`, a file of its own. Build a new one in a
[lane](lanes.md), then restart:

```sh
scripts/lanes.py run --task 'dev VM kernel' --commit REF -- scripts/devvm.sh kernel
scripts/devvm.sh stop
scripts/devvm.sh start
```

A kernel can need newer programs than the VM has: `kernel/Cargo.toml` names the oldest Breenix commit whose programs
it can run, as `programs` under `package.metadata`. `kernel` then stops with one line before it builds
(`scripts/programs_first.py`). Send the programs first, with `bdev sync-userland --commit origin/main`. What the
VM's Rust toolchain builds links that toolchain's own C library, so the same holds for the toolchain: stage this
commit's and `provision` it, as under "Set it up" below. A VM that runs says what it has, and for one that is stopped
`kernel` reads it from the system disk.

A system that got such a kernel another way says so itself: init compares the number in
`/proc/sys/kernel/breenix_programs` with its own (`libs/libbreenix/src/programs.rs`), and prints a line on the console at
each boot, and above the login prompt when the desktop does not start.

The VM can go on running during the build, and both disks stay as they are.
`/proc/version` in the guest names the kernel's commit. `vm/source-commit` still
names the system disk's.

`vm/kernel.previous` keeps the last kernel that `start` reached over SSH, or, at a
VM's first swap, the kernel that was replaced. A second swap after one that does not
boot leaves it alone. To go back to it:

```sh
scripts/devvm.sh stop --force     # if QEMU still runs
cd ~/Library/Caches/breenix-devvm/aarch64/vm && cp kernel.previous kernel && cd -
scripts/devvm.sh start
```

## Upgrade the system

This is for a disk format change or a repair. Other changes need only the two
sections above.

Save work outside `/home` first. An upgrade discards the old system disk,
including installed tools and local system configuration. Use a clean
checkout at the desired commit or supply another local commit to build in
a temporary checkout. The same site file and staged toolchain are required.
Prepare the pinned Rust library as for a source build. If using a snapshot,
its pins and overlay must match the requested revision.
On a Mac with [build lanes](lanes.md), run the upgrade in one, which has the
last build's outputs:
`scripts/lanes.py run --task 'dev VM upgrade' --commit REF -- scripts/devvm.sh upgrade --sha HEAD`.

```sh
scripts/devvm.sh stop
scripts/devvm.sh upgrade --sha HEAD
scripts/devvm.sh start
scripts/devvm.sh provision --toolchain "$out/$id"
```

The upgrade prints the toolchain path for the last command. For VMs built
before the path was recorded, keep one staged ARM64 version in `toolchain/`.
The new run links the existing home image and keeps its mount UUID. It
installs a fresh host key and pin with the new system. The operator account
keeps its whole `/etc/shadow` line, so its password is the one that it had
before, and a new hash in the site file changes nothing: use `passwd` in the VM.
If the old system never started, the line that waits for its first start is kept.
Every other account and setting of the old system disk goes. If the old disk
cannot be read, the upgrade stops before it builds. The VM stays stopped
until you start it. If publication is interrupted by host failure, check
`previous/` for the old run before rebuilding.

## Set it up

Stage the toolchain ([scripts/devbox/README.md](../scripts/devbox/README.md)),
build the disks from a clean checkout, then install the toolchain and btest's
account in the running guest:

```sh
out="$HOME/Library/Caches/breenix-devvm/aarch64/toolchain"
id=$(scripts/devbox/toolchain.py stage --arch aarch64 --out "$out")
scripts/devvm.sh build --toolchain "$out/$id"
scripts/devvm.sh start
scripts/devvm.sh provision --toolchain "$out/$id"
```

`provision` compiles and runs a small program with the toolchain in the guest
before it selects it, so the guest's `/lib` may be newer than the toolchain, and its
system disk may select another one. If the program fails, the selection stays as it was.

The first `provision` of a VM directory also resets the operator account's
password to the install lock `!` (`passwd -d`, then `passwd -l`) and restarts bdm,
which ends a desktop session, so the
login screen asks for a new password at its first-boot form
([login.md](users/login.md), "First boot"). The file `operator-first-boot-reset`
in the VM directory records that, so later provisions leave the password alone.
If bdm cannot be restarted, provision says so, and the form appears after a reboot.
Only `build` stages the site's password hash. An `upgrade` keeps the account's
password, or the lock when the first-boot form has not been used, and the form
then appears after the upgrade too.

`build` needs the private VM site file and Docker, which converts the ext2
image to BreenFS. It creates the guest's host key, so the first login is
already checked against `known_hosts`. It refuses to replace an existing VM.

If `~/.config/breenix-devbox/arm64-dev.json` does not exist, `build` writes it
for [bdev](../tools/bdev/README.md):

```sh
bdev --host arm64-dev sync --delete
bdev --host arm64-dev build bobj
bdev --host arm64-dev test yes
```

`bdev test` runs the image's `/usr/bin/btest`, which `bdev sync-userland` and
`upgrade` keep current. Update the userland when a suite needs a newer btest
than the VM has. `provision` has already done "Provision the box once" in
[userspace/commands/btest/README.md](../userspace/commands/btest/README.md), and "Bootstrap on the
box" is not needed here. Earlier configurations set `btest_path` to a copy in
`~/bin`, which syncs and upgrades do not refresh. `upgrade` changes that
setting; to change it sooner, set `btest_path` to `/usr/bin/btest`.

A script that edits a file and rebuilds at once can be told the build is
fresh: BreenFS file times are whole seconds, and builds here take less
([#3775](https://github.com/ryanbreen/breenix/issues/3775)). Start the next
build in a later second than the last one.

## The family share

The VM can mount one SMB share at `/mnt/shared`, with a `Shared` link in the
operator's home folder. Its configuration lives in a private file on the Mac,
outside the repository. Name that file in the VM site file:

```text
SHARE_FILE=~/.config/breenix/family-share
```

The share file is owned by you and mode 0600, like the site file, and holds:

```text
SOURCE=//HOST/SHARE
USERNAME=account
PASSWORD=secret
PORT=445          (optional)
DOMAIN=WORKGROUP  (optional)
```

`build` and `upgrade` read it before they start and write three things into
the new system disk: `/etc/shares`, a root-owned 0600 credentials file at
`/etc/breenix/shared.cred`, and the empty `/mnt/shared`. An upgrade replaces
the system disk, so it writes them again. The share mounts with the operator's
uid and gid ([smbfs.md](fs/smbfs.md)), so the operator can create, replace, and
delete files there. `provision` makes the `Shared` link once (it lives on the
home disk) and says whether the share is mounted. Without `SHARE_FILE`,
`build`, `upgrade`, and `provision` leave the share out.

init mounts the share in the background after the network comes up, so boot
and login go on when the share cannot be reached. Until the VM starts again
with the share reachable, `/mnt/shared` is the empty, root-owned directory,
and a save there fails with "Permission denied".

Gus Kit's Open and Save As start in the open drawing's folder, or in the
home folder when no drawing is open, and list `Shared` as a folder. A save
that replaces a drawing keeps the old one, as
[Saving in Gus Kit](https://github.com/ryanbreen/guskit/blob/main/docs/guskit-saving.md) says.

To give a second Mac's VM the same share, write a share file with only the
share's own credentials, name it in the site file you build that Mac's VM
with, and make the link once there, as "Run it on another Mac" below says.

## Gus Kit's port

```sh
scripts/devvm.sh start                      # port 7890 of the Mac goes to Gus Kit, if it is free
scripts/devvm.sh start --collab-host 17890  # another port; the guest still listens on 7890
scripts/devvm.sh start --no-collab-host     # none: nobody can join what is open here
```

Others who draw with you reach your Gus Kit at that port of the Mac, bound on
`0.0.0.0` (the LAN and other interfaces). When something else on the Mac has port
7890, the VM starts without the forward, and `start` ends with a line that says
so and what to do. When a port that you chose with `--collab-host` is taken,
nothing starts. The forward is set when QEMU starts, so to change it, `stop` and
`start` again. `status` reads QEMU's own arguments
and prints either `collaboration: 0.0.0.0:N -> guest 7890` or `collaboration:
off`. Gus Kit listens there when the VM has a file with the user group, and
answers only the computers in that file, or while a session is hosted, which
anyone who can reach the port can join. [Sharing a Gus Kit
canvas](https://github.com/ryanbreen/guskit/blob/main/docs/guskit-sharing.md) covers the file, who is let in, and the macOS
prompts.

## Run it on another Mac

A second Mac can run its own persistent VM without a toolchain, Docker, git,
or Xcode. This Mac builds its disks with that Mac's own login, copies them
there, and later replaces only its system disk; its home disk stays on that
Mac, so the drawings and files under `/home` survive updates.

That Mac needs Apple silicon, Python 3 from python.org or Homebrew (without
the command line tools, `/usr/bin/python3` only offers to install them), and
Remote Login that this Mac reaches with `ssh` and a key. Its own `/bin/bash`
is enough.

1. On this Mac, write a site file for that Mac's login, mode 0600, outside the
   repository, rather than a copy of yours. It needs the fields `scripts/vm_site.py`
   requires: `OPERATOR_USER`, `OPERATOR_UID`, `OPERATOR_PASSWORD`,
   `OPERATOR_PASSWORD_HASH`, `OPERATOR_SSH_PUBLIC_KEY`, `CONSOLE_USER` (`root`),
   `CONSOLE_PASSWORD`, `SNTP_SERVERS`, and `ROOT_PASSWORD_HASH`. Make both
   hashes SHA-512-crypt with `scripts/metal/sha512-crypt.rs`, built with
   `rustc --edition=2021 -O`. It reads the password, a NUL byte, and a setting
   such as `$6$rounds=500000$` followed by 16 random salt characters from
   `./0-9A-Za-z`, on standard input. The public key is the one the account on that
   Mac logs in with, so `devvm.sh ssh` works there. Add `SHARE_FILE` for the
   family share.
2. Build its VM in a directory of its own, with the staged toolchain from
   "Set it up", and send it:

   ```sh
   export BREENIX_VM_SITE=~/.config/breenix/vm-site-second-mac
   export BREENIX_DEVVM_DIR=~/Library/Caches/breenix-devvm/second-mac
   scripts/devvm.sh build --toolchain "$out/$id"
   scripts/devvm.sh send --host SSH-DESTINATION
   ```

   A VM built outside the default directory does not write bdev's
   configuration. Its `build` refuses to run without `BREENIX_VM_SITE`, and records
   that site file's path in the VM directory as `build-site`; `upgrade` there refuses
   unless `BREENIX_VM_SITE` names the same file. `send` refuses the default VM, a VM
   with no `build-site`, and one built from your own default site file, so neither
   variable left unset can carry your login to that Mac. When that Mac already has a
   VM, `send` checks that it mounts the same home volume before copying anything.
   `send` needs the VM stopped here and there, and copies the
   committed `scripts/`, not the working tree. It copies into
   `~/Library/Caches/breenix-devvm/` on that Mac: the VM and its pinned SSH
   connection in `aarch64/`, `scripts/` in `breenix/`, with a
   `.breenix-commit` file in place of git. It also copies the GL QEMU app and
   the QEMU priority launcher into `~/Library/Caches/breenix/`, unless the
   same pin is already there. tar keeps the disks sparse. Then it runs
   `devvm.sh receive` there, which installs the copy the way `upgrade`
   publishes a new system. Booting from that copy changes no macOS setting on
   that Mac: it skips the `NSAppSleepDisabled` write a checkout makes, so QEMU
   there may be napped while its window is hidden.
3. On that Mac, in Terminal, so the window opens in that user's session:

   ```sh
   ~/Library/Caches/breenix-devvm/breenix/scripts/devvm.sh start
   ~/Library/Caches/breenix-devvm/breenix/scripts/devvm.sh status
   ~/Library/Caches/breenix-devvm/breenix/scripts/devvm.sh stop
   ```

   With a family share, make its `Shared` link once, since `provision` needs
   the toolchain:

   ```sh
   ~/Library/Caches/breenix-devvm/breenix/scripts/devvm.sh ssh /bin/ln -s /mnt/shared Shared
   ```

To update it, stop the VM on that Mac, then on this Mac, with the same two
variables set:

```sh
scripts/devvm.sh upgrade --sha COMMIT
scripts/devvm.sh send --host SSH-DESTINATION
```

and start it again there. `send` leaves out the home disk when that Mac
already has one, and `receive` refuses a copy that carries a home disk or
mounts another home volume, so the update replaces the system disk, the
kernel, and `scripts/` and keeps `/home`. The login screen takes the password
of the copy on this Mac, which is the site file's if nobody has changed it
here. Accounts live on the system disk, so a password changed on that Mac
returns to this copy's at the next update.
