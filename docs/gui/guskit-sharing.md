# Sharing a Gus Kit canvas

On the hosting Mac, start the desktop with a collaboration forward:

```sh
scripts/boot-interactive.sh --mode desktop --gpu-gl --collab-host
```

The host port defaults to 7890. To use another host port, pass it after
`--collab-host` (for example, `--collab-host 17890`); the guest still listens
on 7890. The launcher checks that the host port can be bound before starting.
Open Gus Kit, choose **Session → Host Session...**, enter a name and start the
session. If macOS asks whether to allow incoming connections for QEMU, allow
them in the hosting Mac's firewall prompt.

`--collab-host` listens on `0.0.0.0` (the host’s LAN and other interfaces). Collaboration
has no authentication or encryption: anyone who can reach the forwarded port
can join and change the drawing. Use it on a trusted network and close the
hosting desktop when sharing is finished.

On the joining Mac, start the desktop and open Gus Kit. Choose **Session → Join
Session...**, enter the hosting Mac's LAN IPv4 address in Address and your name
in Name, then join. The address defaults to port 7890; append `:PORT` when the
host chose another port. Use the Mac's LAN address, not the guest's address.

If macOS requests Local Network access on the joining Mac, allow it for the QEMU
app. Check **System Settings → Privacy & Security → Local Network** if access
was denied. The GL launcher uses **QEMU GL** (`QEMU-GL.app`); the non-GL Cocoa
launcher uses **QEMU** (`QEMU-1x-qemu-system-aarch64.app`, created by
`scripts/qemu-1x-app.sh`). Grant access to the app actually used for that boot.
These permission and firewall decisions are made by the operator in macOS.

When a session ends, each Gus Kit keeps the drawing open and leaves a copy of
its last state in the home folder's `Gus Kit Versions`
([Saving in Gus Kit](guskit-saving.md)).

## Hosting from a persistent VM

`boot-interactive.sh` boots a throwaway disk, so drawings saved there are lost
when it stops. The persistent development VM keeps its home disk across
restarts and system updates, and takes the same option:

```sh
scripts/devvm.sh start --collab-host         # or --collab-host PORT
scripts/devvm.sh status                      # shows the forward, or "collaboration: off"
```

Host and join exactly as above. Save drawings in the home folder (or in
`Shared`, when the VM has the family share) to keep them. Either Mac can host: the one that
started its VM with `--collab-host` hosts, and the other joins with that Mac's
LAN address. A second Mac runs its own persistent VM from disks built on a Mac
with the toolchain; see "Run it on another Mac" in
[the development VM guide](../dev-vm.md).

On a Mac that received its VM that way, the scripts live in
`~/Library/Caches/breenix-devvm/breenix/scripts/`:

```sh
~/Library/Caches/breenix-devvm/breenix/scripts/devvm.sh start --collab-host
```

macOS may ask the same firewall and Local Network questions there, for
**QEMU GL**, which the persistent VM uses.
