# Sharing a Gus Kit canvas

People who draw together often are a user group. A small file names them and
their computers, and Gus Kit then shows all that each of them has open. A click
opens a drawing, and both draw in it. Without that file, one side hosts a
session and the other types its address, as [below](#join-by-address).

## The user group

The file has a line for each member: a name to show and the host of that
computer, with a port only if it is not 7890. `#` begins a comment. The line of
the member who uses this computer has the host `localhost`.

```
# Who draws with us
Robin   localhost
Alex    alex-mac.local
Sam     sam-mac.local:17890
```

Gus Kit reads `~/.config/breenix/guskit-members` when it starts, and
`/etc/breenix/guskit-members` when there is no such file. A user's own file
takes the place of the other one; the two are not put together. With an empty
file, or one that names nobody else, Gus Kit has no sidebar and is as without a
file. A file has at most 16 members. Each computer has one of its own, with
`localhost` on another line. Use the same names in all of them, because each
member's color goes by the order of the names. [Host names](#host-names) says
which hosts work.

With such a file, Gus Kit has a sidebar at its left, with a group for each
member, and yourself first. Below each name are the drawings that the member has
open, by their files' names or as "Untitled", in the order of the member's
[tabs](guskit-tabs.md). A round avatar with the letter and the color of a member
stands on the drawing that this member looks at, and moves when the member goes
to another one, within half a second on a local network. Several on one drawing stand side by
side. Members and drawings come and go by themselves. When the window is too low
for all of them, the sidebar scrolls. Of one member it shows the first 64
drawings.

- A click on another member's drawing opens it in a tab of its own, and both draw
  in it live. A click on one that is open already brings its tab to the front.
- What others draw in a drawing of yours arrives there also while you look at
  another one.
- A drawing of another stays its owner's, who saves it. When the owner closes it
  or goes away, you keep what you see as an unsaved drawing of your own, called
  "fish (copy)" after "fish.gus". The status line says so, also when it was not the drawing in front.
- When the network is too slow for what is drawn, the drawing stops being live on
  both sides, and the status line says why. Whoever visited keeps a copy in the
  same way, and a click opens the owner's drawing again.
- Before you close a drawing that others have open, Gus Kit says who that is.
- A member whose computer is off, or who has not started Gus Kit, is one dim
  line. A computer that says nothing for 12 seconds counts as off.
- When a member's Gus Kit has another version of the session protocol, the line
  says which side needs the newer one.
- **View → Sidebar** hides it and shows it again. `sidebar=off` in
  `~/.config/breenix/guskit` remembers that. In a window where it would leave
  the image too little room, it does not show.

There is no step to host. While Gus Kit runs, the members can open each of its
drawings, and a drawing's session begins with the first who does. Undo then goes
back to that moment, as in any session. If another Gus Kit on the same computer
already has the port, the sidebar says so, and the others see the drawings of
that one.

### One connection for all of it

Between two computers there is one connection, however many drawings are open on
either side (`guskit/lines.rs`, `libs/libcollab/src/line.rs`). A thread for each member looks for the member every two seconds
until there is one, and rests while there is. On it each side says what is open
there and which drawing its user looks at, at once when that changes and every
two seconds otherwise (`Answer`). Each drawing of the one that the other has open
is a session of its own, with its own host, order, and undo. Its frames follow an
`On`, which says whose they are. The sessions take turns on the connection, so a
large drawing on its way does not hold up a stroke in another. Nothing of a
drawing is sent to a computer that has not opened it, except its name.

When both computers connect at the same moment, one of the two connections stays,
and which one is the same on both sides.

### Who is let in

Gus Kit answers a computer only if the file names it: it looks up each host, and
compares what it gets with the address of who asks. Anybody else gets no answer,
and the connection is closed.

This keeps out the other computers of the network. It does not say who sits at a
computer, so it does not keep out:

- anybody who uses a computer that the file names, and every program and every
  virtual machine there: they have its address;
- somebody on the same network who takes the address of a member's computer that
  is off, or who answers for its name;
- somebody who can listen on the network: nothing is encrypted.

So use it on a network whose people you trust. **Session → Host Session...**
lets in everybody who can reach the port, whether there is a file or not, until
that session ends.

### Host names

A host is an address, or a name that the system can look up. A name under
`.local` is one that a computer on the local network answers itself (multicast
DNS, RFC 6762), so it goes on working when the address changes. A Mac has one:
**System Settings → General → Sharing** shows it below "Local hostname". The C
library asks for these names with one question to 224.0.0.251, port 5353, and
takes the first answer. When none comes, it asks the DNS server, as for any
other name. (`dig`, `host`, `nslookup`, and `getent` always ask the DNS server
alone.) In QEMU's user network the question leaves through the Mac, so both a
Mac's own name and that of another Mac work in the guest. Nothing on the Mac has
to run for it. Breenix does not answer for a name of its own.

With QEMU's user network, a guest is reached at its Mac's name and the port that
is forwarded, so the file names the Macs, not the guests.

### Start the desktop

`scripts/devvm.sh start` forwards port 7890 of the Mac to Gus Kit, unless
something else has that port ([the development
VM](../dev-vm.md#gus-kits-port)). A throwaway desktop needs the
option:

```sh
scripts/boot-interactive.sh --mode desktop --gpu-gl --collab-host
```

macOS asks two things, and only its user can answer them:

- whether to accept incoming connections for QEMU (its firewall, if that is on):
  allow them, or nobody can join on that Mac;
- whether the program may find devices on the local network. It asks for the
  program that started QEMU, such as Terminal, or for QEMU itself. Without it,
  no name under `.local` is found, and no other computer of the network is
  reached. **System Settings → Privacy & Security → Local Network** shows what
  was answered. The GL launcher uses **QEMU GL** (`QEMU-GL.app`); the non-GL
  Cocoa launcher uses **QEMU** (`QEMU-1x-qemu-system-aarch64.app`, created by
  `scripts/qemu-1x-app.sh`).

## Join by address

This needs no file. On the hosting side, start the desktop with the forward, as
above. To use another host port, pass it after `--collab-host` (for example,
`--collab-host 17890`); the guest still listens on 7890. The launcher checks
that the host port can be bound before starting. Open Gus Kit, choose **Session
→ Host Session...**, enter a name, and start the session.

The forward listens on `0.0.0.0` (the host's LAN and other interfaces). Such a
session has no authentication or encryption: anyone who can reach the forwarded
port can join and change the drawing. Use it on a trusted network, and stop the
session when sharing is finished.

On the joining side, start the desktop and open Gus Kit. Choose **Session → Join
Session...**, enter the hosting Mac's LAN IPv4 address in Address and your name
in Name, then join. The address defaults to port 7890; append `:PORT` when the
host chose another port. Use the Mac's LAN address, not the guest's address.

## In a session

While Gus Kit joins, the window goes on with what is open in it, and the status line says how much of the host's
picture has come. The host's drawing gets its tab, in front, once all of it is here, with all that was drawn in the
session so far. A join that nothing answers for 15 seconds, or whose drawing stops coming for as long, is
given up, and the status line says why. A drawing that comes slowly is no error.
(`userspace/programs/src/guskit/joining.rs`)

**Host Session** opens the drawing in front to everybody, one drawing at a time. A session goes on behind another tab.

While a dialog is open or a file is being saved, a drawing that has come waits until that is done. It is shown also
when the host has closed the session by then, and the status line says that the session has ended.

The host's last message of a drawing, `SyncEnd`, says that all of it is there. A Gus Kit from before 26 December
2026 sends it after the picture and before the strokes of the session. Who joins such a host sees the picture
first and then the strokes, and lacks the rest of them if the connection stops in between.

Who joins begins where the host looks at that moment, at the host's zoom. From then on each person looks where they like
([The endless canvas](guskit-canvas.md)), and the size of one window means nothing to another.

Both sides need the same version of the session protocol, which is 8
(`libs/libcollab/src/host.rs`). When one of them is older, the join is refused
and the joining Gus Kit says which side needs the newer one.

The port is free again as soon as the host's Gus Kit is closed, so it can host
again at once, whoever was still joined. When another program really is
listening on the port, the dialog says so.

### When a session ends

When a session ends, the status line says so, and the window's title no longer has the session's name. Each side
asks its kernel to notice when the other one is gone without a word (SO_KEEPALIVE): after 30 seconds of silence,
five questions 5 seconds apart. Between two virtual machines QEMU answers these itself, so there a session ends
only when QEMU hears that the other side is gone. Each Gus Kit then keeps the drawing open, and who had joined has
it as an unsaved one of their own. A copy of its last state is in the home folder's `Gus Kit Versions`
([Saving in Gus Kit](guskit-saving.md)). What somebody drew or wrote just before
the end, which the host had not answered yet, stays in that person's drawing.
A stroke, a polygon, or a text that was still in progress can be finished, and
Undo goes on taking back that person's own steps, also those from the session.

### What everybody shares

A session is about one drawing, and stays with it. New and New from Template open a drawing of one's own in another tab
([Many drawings in Gus Kit](guskit-tabs.md)), and change nothing for the others.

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

A pointer shows only while both of you look at the same drawing. Whoever goes to another tab takes it along.

Everything stands at its true place on the drawing, whatever each person's view and zoom are. Somebody who is at work
outside your view shows as a small arrow at the edge, with the name. A click on it goes there.

None of this is part of the drawing: it is not in the session's log, not saved,
not undone, and not sent to somebody who joins later. Each Gus Kit sends at most
about 30 of these messages a second, and only when something changed. One that
has not gone out when the next is ready is dropped, and a stroke goes before
either. At most two of each person's messages are on the way to a machine
without its answer, so a slow network shows the pointer less often instead of
holding up the drawing. The host passes the messages on to everybody else.

A hand that pulls at slime or lava goes the same way, and each Gus Kit works out
the wobble by itself ([Pulling slime and lava](guskit-jiggle.md)).

In a session, Gus Kit waits for its window, the others, and the next thing due
at once (`Window::wait_dispatch_or`), so your own stroke follows the pointer
about as closely as it does alone.

## Keep the drawings

`boot-interactive.sh` boots a throwaway disk, so drawings saved there are lost
when it stops. The persistent development VM keeps its home disk across restarts
and system updates. Save drawings in the home folder (or in `Shared`, when the
VM has the family share) to keep them. A second Mac runs its own persistent VM
from disks built on a Mac with the toolchain; see "Run it on another Mac" in
[the development VM guide](../dev-vm.md). On a Mac that received its VM that
way, the scripts live in `~/Library/Caches/breenix-devvm/breenix/scripts/`.
