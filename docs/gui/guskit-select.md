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
what lies on top. A shape in the color of what it lies on is one of its own, and Undo takes back that one alone. Some of a
thing always stays on the picture, where a press finds it again: not only a part of its box, which is bare at two corners
of a slanted line.

A thing moves as it looks. What was poured into it with Fill goes with it, and what was erased from it stays erased.
It keeps its place in the order: what lay over it still does, and what lay under it shows again. A larger shape gets more
of its texture, with pixels of the same size, and the line round it stays as thick as it was. Slime and lava keep
moving during the drag. A resize is always reckoned from what was drawn, so resizing back and forth loses nothing. A dot
of the pen is as large as the pen, and so another size makes it larger or smaller about its middle.

## What a drawing remembers

`guskit/scene.rs` keeps the things of a drawing in their order. A thing is a recipe: the points it was drawn with, its
paint, the box it is in now, and marks for what was poured into it and erased from it. It has no pixels of its own but
the coverage of a text's letters. Places are signed numbers on a drawing that has no size and no edge, and the picture in
the window is one part of it. So neither a thing, nor an operation of a session, nor the chunk in a file goes by the
picture's width and height, and the bytes of a drawing say where the picture's corner lies. What a session takes is decided
in one place (`Picture` in `libs/libcollab/src/wire.rs`), which today keeps everything on the picture that is there.

The pixels of the canvas are always what the things and the paper under them give. A stroke is painted over them and
nothing else is touched. A change of a thing paints again only the things that touch its old and its new place, which
are found by the boxes round each 64 of them.

While a hand holds something, `guskit/lift.rs` keeps one canvas without it, made at the first move, and for each piece
of 64 by 64 pixels that the hand comes to, what lies over it there. A frame copies the bare canvas back where the thing was
and paints it where it is. Of a text only the part that a frame needs is unpacked and brought to its size, once.

Whether there is something to save goes by `Drawing::state`, a SHA-256 of the paper and all things in their order. Two
drawings with the same pixels can differ: one has a shape that lies hidden behind another.

These are no things and cannot be selected: a picture from elsewhere or from an older Gus Kit, which is the paper that
new shapes lie on, what Fill poured on open paper, and the background Saturn Night ([Templates in Gus Kit](guskit-templates.md#a-background)).

## The limit

A drawing keeps 20,000 things, or as many as fit in 24 MiB. Past either, the lowest one becomes a part of the paper.
No pixel changes, and it can no more be selected.

Measured with 5,000 strokes (each of five points) on a canvas of 1148 by 654:

| | |
|---|---|
| A stroke, on the drawing's side | 36 µs with 5,000 strokes below it, 41 µs with 500 |
| In the file | 589 KiB |
| Finding what lies under the pointer | 6 µs |
| One step of a drag | 0.1 ms in the middle, 17 ms at most |
| Opening the file | 0.3 s |

A shape of 940 by 520 that is dragged below a text resized to 1000 by 500 takes 18 ms for the first step and 4 ms for
each other step.

In a running desktop, from the pointer's event to the finished frame in the window:

| | Before | With Select |
|---|---|---|
| A brush on an empty drawing: median, 99th percentile | 2.5 ms, 5.1 ms | 2.5 ms, 5.6 ms |
| The same on 5,000 strokes | 2.5 ms, 4.8 ms | 2.6 ms, 5.1 ms |
| Memory of the program with 5,000 strokes | 37.1 MB | 39.7 MB |
| Dragging a short stroke that lies among 5,000 | | 4.1 ms, 8.1 ms |
| Dragging one that crosses the whole canvas | | 14.5 ms, 39 ms |

The first move of a drag on such a drawing takes 0.10 to 0.15 seconds once, for the canvas without the thing.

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

A PNG has the things in a chunk of its own beside the picture, `gkOB`: ancillary, private, and unsafe to copy, like the one
for what moves ([Textures in Gus Kit](guskit-textures.md#in-a-file)). Other programs show the plain picture. The chunk
is one byte for its version, 1, the CRC-32 of the picture's RGB bytes, and the drawing as `guskit/pack.rs` describes it.
Where the paper is as the picture shows it, the chunk does not repeat its pixels. A drawing without things has no such
chunk, unless it has more than 4 megapixels: the chunk says then that Gus Kit drew it, and may open it again.

A chunk that is damaged, or that was made for another picture, is ignored, and the picture opens as paper. So a program
that changes the picture leaves nothing wrong behind. A BMP has the picture alone.
