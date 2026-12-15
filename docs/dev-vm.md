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
then reports that the VM is queued and leaves it in the queue.

`stop` runs `sync` in the guest before it quits QEMU. If the guest cannot sync,
it is left running; `stop --force` skips the sync and quits, which the guest
sees as a power cut. `sync` reports no write errors, so look for a full host
disk if files are missing after a stop.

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

Before the first `bdev test`, build btest and bcargo in the guest as
[userland/btest/README.md](../userland/btest/README.md) describes under
"Bootstrap on the box". `provision` has already done "Provision the box once".

A script that edits a file and rebuilds at once can be told the build is
fresh: BreenFS file times are whole seconds, and builds here take less
([#3775](https://github.com/ryanbreen/breenix/issues/3775)). Start the next
build in a later second than the last one.
