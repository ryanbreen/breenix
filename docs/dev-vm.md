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
QEMU runs at nice 15.

While it runs, the VM holds the Mac's one boot slot, so other Breenix boots on
the Mac queue until `stop`. If the slot is busy, `start` waits 300 seconds,
then reports that the VM is queued and leaves it in the queue. Use `stop`
to cancel a queued start. Once the launcher claims the slot, wait for the
guest to come up before stopping it. After a host crash, `start` reclaims an
empty boot lock only after checking for a live launcher and QEMU.
It checks port availability before queuing and requires a login with the
pinned host key before reporting readiness. Relative cache paths resolve
against the directory where the command runs.

`stop` runs `sync` in the guest before it quits QEMU. If the guest cannot sync,
it is left running; `stop --force` skips the sync and quits, which the guest
sees as a power cut. The guest's `sync` does not propagate write errors.
A successful stop can therefore still lose writes if the host disk fills up.

## Update the userland

When only userland changed, update the running VM. QEMU and open sessions continue:

```sh
bdev --host arm64-dev sync-userland
```

It refuses a commit that changes the kernel or another input of the boot image.
Only those need the upgrade below.
[bdev](../tools/bdev/README.md#update-a-running-boxs-userland) describes the
record it keeps, its rollback, and what it leaves to the next image.

## Upgrade the system

Save work outside `/home` first. An upgrade discards the old system disk,
including installed tools and local system configuration. Use a clean
checkout at the desired commit or supply another local commit to build in
a temporary checkout. The same site file and staged toolchain are required.
Prepare the pinned Rust library as for a source build. If using a snapshot,
its pins and overlay must match the requested revision.

```sh
scripts/devvm.sh stop
scripts/devvm.sh upgrade --sha HEAD
scripts/devvm.sh start
scripts/devvm.sh provision --toolchain "$out/$id"
```

The upgrade prints the toolchain path for the last command. For VMs built
before the path was recorded, keep one staged ARM64 version in `toolchain/`.
The new run links the existing home image and keeps its mount UUID. It
installs a fresh host key and pin with the new system. The VM stays stopped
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

The first `provision` of a VM directory also resets the operator account's
password to the install lock `!` (`passwd -d`, then `passwd -l`), so the desktop's
login screen asks for a new password at its first-boot form
([login.md](users/login.md), "First boot"). The file `operator-first-boot-reset`
in the VM directory records that, so later provisions leave the password alone.
`build` and `upgrade` still stage the site's password hash; an upgrade before
the first-boot form is used puts that hash back.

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
[userland/btest/README.md](../userland/btest/README.md), and "Bootstrap on the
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
home folder when no drawing is open, and list `Shared` as a folder.

To give a second Mac's VM the same share, put a share file on that Mac with
only the share's own credentials, name it in that Mac's VM site file, then
build or upgrade its VM and run `provision`.
