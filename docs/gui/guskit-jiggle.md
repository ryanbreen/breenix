# Pulling slime and lava in Gus Kit

The **Pull** tool (H), the hand among the tools, stretches a piece of slime or lava. Press on one and drag, and it
goes along with the pointer. It draws out into a neck, the rest of the piece leans after it, and a large piece comes along
whole. Let go, and it flows back, a little past its place, until it rests as it was drawn.
Slime is soft and moves for three or four seconds. Lava is thick, comes along slowly, and rests in about one. A slow pull
flows, and a fast one snaps back. A press beside every piece makes a small splash. All of it can be heard
([Sounds in Gus Kit](guskit-sounds.md)).

Slime and lava also flow in a thing that [Select moves or resizes](guskit-select.md#slime-and-lava-in-a-thing).

It is play. The drawing, its Undo, and what is saved stay as they are, and Pull has nothing to undo.

- A piece is all the pixels of one material that touch, and what lies enclosed in it, such as a slime monster's
  eyes, comes along. A press up to 6 pixels beside a piece takes hold of it too.
- What shows in the place that a piece leaves is the nearest of the colors common round it, taken from beyond an outline.
- When the drawing changes under a piece that still wobbles, the piece goes on as it is there now, or stops when
  it is gone. What somebody draws away from the piece costs it nothing.
- Up to eight pieces wobble at once.

## Two people

In a session both can pull at the same piece, and it stretches between them. Where a hand took hold and where it is
now travel with the pointers ([Sharing a Gus Kit canvas](guskit-sharing.md#where-the-others-point)): only the newest
counts, and none of it is in the session's log. Each side works out the wobble by itself, so the two show the same
piece in the same hands, but not every wave at the same moment.

Both sides need a Gus Kit that has the tool, and an older one is refused when it joins.

## How it works

| File in `userspace/programs/src/guskit/` | |
|---|---|
| `piece.rs` | Finds the piece at a press, and what shows in its place |
| `lattice.rs` | How the piece gives way, flows, and comes back |
| `bend.rs` | Which pixels go where |
| `relief.rs` | The light on thick places and the shade behind them |
| `jiggle.rs` | Who holds what, when the next frame is due, and the drawing |

The lattice is a grid of masses over the piece, with about 42 squares along it, so a large piece moves as a small one does.
What lies between four masses keeps its amount: pulled long it gets thin, and pushed together it makes way. The masses
beside each other pull as bands do, but a band that is held stretched gives, and is as long as that from then on. Those
are the two halves of Maxwell's model of a liquid that is also elastic. A weaker pull holds each mass to its own place. Time goes in steps of 1/240 of a second, however late a frame comes, and one
frame makes up for at most 50 ms. A piece can't fly apart or stay folded:

- The step is short beside the fastest swing that there can be, at every size of piece, and speeds, distances, and pressures
  have a limit.
- What the bands gave mends once nobody holds the piece, and no mass is ever let go of from its place, so a piece comes
  to rest just where it was drawn.
- A piece rests once every mass is within half a pixel of its place and slower than 6 pixels a second. Then it is
  forgotten, with its pictures on the GPU, and Pull has no timer.

`SLIME` and `LAVA` in `lattice.rs` hold how fast each swings, how quickly it slows down, how soon it gives, and
how closely it follows the hand.

The GPU draws a bent piece as copies of blocks of its pixels, which still move by themselves. Where it is hardly bent
a block is 64 pixels wide, and along its edge a copy is as small as a pixel. A frame aims at no more than 3,500 of those blocks,
and joins the ones beside each other that came equally far.
A large piece that is pulled about wildly needs more, so its inside is then drawn a little more roughly, up to 4 pixels
from where it belongs. A piece that is most of a window of 1020 by 548 pixels takes about 20 ms a frame while it is pulled, and
one of lava 25 ms.

The flow, the patterns, and the window have one clock, so one frame shows all three.
