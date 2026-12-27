# Selecting, moving, and resizing in Gus Kit

**Select** is the arrow, the first of the tools (V). It takes hold of what is already on the drawing: lines, rectangles,
circles, polygons, texts, and the strokes of the pen and the brush.

| To | Do |
|---|---|
| Select | Press on it. A box appears round it, with a handle at each corner and side |
| Move it | Drag it, or use the arrow keys: one pixel, or ten with Shift |
| Resize it | Drag a handle, the line of the box, or the outline of the shape. The nearest side or corner goes with the hand, and the opposite one stays |
| Keep its proportions | Hold Shift while resizing |
| Move one corner of a polygon, or one end of a line | Drag the round mark on it |
| Change its color, texture, size, or style | Choose another in the side panel. Your own color comes back when you let go of the shape |
| Remove it | Delete or Backspace |
| Put it back in the middle of a drag | Escape |
| Let go of it | Press on nothing, press Escape, or choose another tool |

One drag is one step of Undo, and so is a removal, a choice in the panel, or an arrow key held down, also when Shift is
let go before it.

The topmost thing under the pointer is taken. An empty shape is taken by its edge, and by its inside when nothing else
is there. The selected shape can be dragged also where something lies over it; a press there that moves nothing selects
what lies on top. A shape in the color of what it lies on is one of its own, and Undo takes back that one alone. A line
whose end is dragged, or a shape that gets smaller, never disappears in what was erased from it: it stops at the last size
at which some of it shows, where a press finds it again. What was erased stays erased.

A thing moves as it looks. What was poured into it with Fill goes with it, and what was erased from it stays erased.
It keeps its place in the order: what lay over it still does, and what lay under it shows again. A larger shape gets more
of its texture, with pixels of the same size, and the line round it stays as thick as it was. A shape can become as large as
the canvas is, and at the edge of the window the view goes on with the hand. A resize is always reckoned from what was drawn, so resizing back and forth loses nothing. A dot
of the pen is as large as the pen, and so another size makes it larger or smaller about its middle.

## Slime and lava in a thing

The outline goes exactly with the hand, and what is inside has weight. Move a thing with slime in it, and the slime stays
behind, runs up against the far side, and sloshes back. Pull an edge out, and it streams into the new room, thin and
bright at first. Push an edge in, and it bunches up there. Once the hand lets go it sloshes on, less each time, for three to
four seconds. Lava is heavier: it cracks open and glows where it is stretched, crowds its crust where it is
pushed together, and rests in about one. Both are heard while they do ([Sounds in Gus Kit](guskit-sounds.md)).

It is only for the eye. The drawing has the thing as the hand made it from the first moment, so a file, an Undo, and a
session know nothing of the flow. Each side of a session finds it from the things that somebody holds, and
sees it whoever drags.

`guskit/slosh.rs` does it, on the masses that [Pull](guskit-jiggle.md#how-it-works) has too, with the outline as walls:
what lies at a wall goes along with it and can slide on it, but not leave. The window fills just the pixels that the thing
has of a material with the skin as those masses bend it, and lays the bubbles on it, each as round as ever. At most eight things
flow at once.

## What a drawing remembers

`guskit/scene.rs` keeps the things of a drawing in their order. A thing is a recipe: the points it was drawn with, its
paint, the box it is in now, and marks for what was poured into it and erased from it. It has no pixels of its own but
the coverage of a text's letters. Places are signed numbers on a drawing that has no size and no edge, and the picture in
the window is one part of it. So neither a thing, nor an operation of a session, nor a file goes by a
picture's width and height. What a session takes is decided
in one place (`DrawOp::valid` in `libs/libcollab/src/wire.rs`): everything on [the endless canvas](guskit-canvas.md).

The pixels of the canvas are always what the things and the paper under them give. A stroke is painted over them and
nothing else is touched. A change of a thing paints again only the things that touch its old and its new place, which
are found by the boxes round each 64 of them.

While a hand holds something, `guskit/tiles.rs` keeps two pictures for each piece of 32 by 32 pixels that the hand comes to:
what lies under the thing there, and what lies over it. A frame paints the thing alone between them, and of a shape that gets
another size only the pieces where it looks otherwise than before.

What is only moved keeps its pixels, so it is painted once, alone, on a surface of its own. Where nothing else lies, the
graphics card copies it from there, and a move paints nothing again, however large a text is. A text that is resized gets such a picture
in each size, and shows in that size once all that is seen of it is made. So it is always whole and sharp. From far off, where a pixel of the
window is several of the drawing, a moving thing goes by whole pixels of the window, and lies exactly where it is once the
hand has rested for 80 ms. `guskit/written.rs` has a text's letters with an index by place, so that a part of them is found without
a look at the rest.

Whether there is something to save goes by `Drawing::state`, a SHA-256 of the paper and all things in their order. Two
drawings with the same pixels can differ: one has a shape that lies hidden behind another.

A picture from elsewhere is a thing too. It can be moved, resized, and removed, and a larger one shows its pixels as squares.

These are no things and cannot be selected: the picture of an older Gus Kit, which is the paper that new shapes lie on,
what Fill poured on paper between several shapes, and the backgrounds Saturn Night and Mars ([Templates in Gus Kit](guskit-templates.md#a-background)).

## The limit

A drawing keeps 20,000 things, or as many as fit in 24 MiB. Past either, the lowest one becomes a part of the paper.
No pixel changes, and it can no more be selected.

Measured with 5,000 strokes (each of five points):

| | |
|---|---|
| A stroke, on the drawing's side | 0.6 µs, with 5,000 strokes below it and with none |
| In the file, before it is packed | 589 KiB |
| Finding what lies under the pointer | 2.1 µs |
| One step of a drag | 1.1 ms in the median, 3.2 ms at most |
| Opening the file | 5 ms |

[The endless canvas](guskit-canvas.md#measured) has the times in a running desktop, and these are a frame's own work there
while a hand drags, in the median and at most, in a window of 1596 by 908 pixels:

| | Before | Now |
|---|---|---|
| Moving a text as large as most of the window | 72 ms, 84 ms, and never whole | 5.9 ms, 13 ms |
| Resizing it | 1,553 ms, 1,761 ms | 12 ms, 18 ms |
| Moving a text of many lines | 69 ms, 78 ms, and never whole | 6.4 ms, 15 ms |
| Resizing it | 3,495 ms, 8,049 ms | 16 ms, 31 ms, with a new size 21 times a second |

And with slime and lava, in one of 1020 by 548, where before nothing flowed:

| | Before | Now |
|---|---|---|
| Resizing slime that is most of the window | 11 ms, 20 ms | 10 ms, 18 ms |
| The same with lava | 14 ms, 21 ms | 14 ms, 29 ms |
| After the hand let go, slime and lava | 2.3 ms and 0.9 ms | 5.4 ms and 1.0 ms |

## In a session

A move, a resize, another look, and a removal are one operation, `DrawOp::Change`. It names the thing and says how it is
afterwards, not by how much it changed. Everybody has the same things under the same numbers: whoever began a thing and
that person's count, or for those from before the session their place in the order.

While a hand moves something, the others see it move, about 30 times a second. This goes the way of the pointers: it is
not in the session's log, and one message that is late is dropped.

When two people take the same shape at once, each sees their own hand. The host puts the changes in one order, and the last
one stays, for everybody. A change to something that was removed meanwhile does nothing, and neither does the rest of a
long stroke or a text that was still on its way then. So a shape is never there twice, and never lost. What somebody draws, pours, or erases over a shape that another is moving is applied in the
same order on every side.

Each person has their own selection, which nobody else sees. Undo takes back one's own steps only.

`tests/guskit_collab.rs` runs random work of two sides through random delays, with a third one who joins in the middle,
and compares the drawings at the end.

## In a file

A drawing's file, `cat.gus`, has the color of the paper and all the things in their order, with their places, as
`guskit/pack.rs` packs them. [The format of a .gus file](guskit-format.md) has each byte. So everything can be selected again
when the drawing is opened. An exported PNG is a plain picture, and opens as one thing.

A PNG of an older Gus Kit has the drawing in a chunk beside its picture, `gkOB`, and still opens as that drawing. A chunk that is
damaged, or that was made for another picture, is ignored, and the picture opens as one thing. So a program that changed the
picture left nothing wrong behind.
