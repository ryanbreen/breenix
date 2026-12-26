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

While Gus Kit joins, the window keeps its own drawing, which cannot be changed, and the status line says how much
of the host's picture has come. That drawing takes the window over once all of it is here, with all that was drawn
in the session so far. A join that nothing answers for 15 seconds, or whose drawing stops coming for as long, is
given up. The status line says why, and the window is as it was: its drawing, its file, and its steps of undo. A
drawing that comes slowly is no error. (`userspace/programs/src/guskit/joining.rs`)

While a dialog is open or a file is being saved, a drawing that has come waits until that is done. It is shown also
when the host has closed the session by then, and the status line says that the session has ended.

The host's last message of a drawing, `SyncEnd`, says that all of it is there. A Gus Kit from before 26 December
2026 sends it after the picture and before the strokes of the session. Who joins such a host sees the picture
first and then the strokes, and lacks the rest of them if the connection stops in between.

Both sides need the same version of the session protocol, which is 5
(`libs/libcollab/src/host.rs`). When one of them is older, the join is refused
and the joining Gus Kit says which side needs the newer one.

The port is free again as soon as the host's Gus Kit is closed, so it can host
again at once, whoever was still joined. When another program really is
listening on the port, the dialog says so.

When a session ends, the status line says so, and the window's title no longer has the session's name. Each side
asks its kernel to notice when the other one is gone without a word (SO_KEEPALIVE): after 30 seconds of silence,
five questions 5 seconds apart. Between two virtual machines QEMU answers these itself, so there a session ends
only when QEMU hears that the other side is gone. Each Gus Kit then keeps the drawing open and leaves a copy of
its last state in the home folder's `Gus Kit Versions`
([Saving in Gus Kit](guskit-saving.md)). What somebody drew or wrote just before
the end, which the host had not answered yet, stays in that person's drawing.
A stroke, a polygon, or a text that was still in progress can be finished, and
Undo goes on taking back that person's own steps, also those from the session.

New in a session begins a new drawing for everybody, and so does New from
Template ([Templates in Gus Kit](guskit-templates.md)). What somebody else still
has in hand stays with the old one, in that person's `Gus Kit Versions`. So
does each drawing when two people begin new ones at the same moment, and the last
one is everybody's.

A shape is the same pixels on every side ([Lines and shapes in Gus Kit](guskit-shapes.md)). Anybody can select, move,
resize, and remove what is on the drawing, whoever drew it, and the others see it move
([Selecting, moving, and resizing](guskit-select.md#in-a-session)).
Everybody sees the same textures, and lava and slime move on every side
([Textures in Gus Kit](guskit-textures.md)). A text goes to the others as
painted letters, so they need none of its fonts ([Text in Gus Kit](guskit-text.md)).

## Where the others point

Over the image you see a pointer for everybody else in the session, in that
person's color and with their name beside it. Somebody whose tool draws a line of
5 pixels or more also has a ring as large as what it paints. A stroke or a shape
shows while it is drawn, a polygon from its first corner on, and the finished one
takes its place. A fill shows once it is done.
A pointer that rests for three seconds fades, as does one that leaves the
image, and it goes at once when its person leaves the session.

None of this is part of the drawing: it is not in the session's log, not saved,
not undone, and not sent to somebody who joins later. Each Gus Kit sends at most
about 30 of these messages a second, and only when something changed. One that
has not gone out when the next is ready is dropped, and a stroke goes before
either. At most two of each person's messages are on the way to a machine
without its answer, so a slow network shows the pointer less often instead of
holding up the drawing. The host passes the messages on to everybody else and
drops one that points outside the image.

A hand that pulls at slime or lava goes the same way, and each Gus Kit works out
the wobble by itself ([Pulling slime and lava](guskit-jiggle.md)).

In a session, Gus Kit waits for its window, the others, and the next thing due
at once (`Window::wait_dispatch_or`), so your own stroke follows the pointer
about as closely as it does alone.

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
