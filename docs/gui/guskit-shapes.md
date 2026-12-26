# Lines and shapes in Gus Kit

## How thick a line is

**Size** in the side panel sets the thickness for every tool that draws a line: the pen, the brush, the eraser, the
line, the rectangle, the circle, and the polygon. The three buttons (keys 1, 2, and 3) are 5, 11, and 21 pixels, and
the slider goes from 1 to 100, in steps of one pixel at the thin end and larger ones at the fat end. These are pixels of the
drawing at every zoom. The number stands beside the heading, and while the slider moves, a round spot beside it shows how large that is in
the view.

Each tool remembers its own size. The brush and the eraser start at 5 pixels and the others at 1. A texture needs
room to show, so with one a line is at least 5 pixels thick.

A line has round ends and round joints. Its thickness is the same at every angle, and half of it lies on each side of
the outline that was drawn.

## The polygon

With the **Polygon** tool (G) each click sets a corner, and a side follows the pointer from the last one. A drag sets
a corner where it ends, for a hand that draws each side. Sides may cross.

| To | Do |
|---|---|
| Close it | Click the first corner, which lights up when the pointer is near, double-click, or press Return |
| Take back the last corner | Backspace, or Undo |
| Give it up | Escape |

A polygon that is not closed yet is not lost by accident:

- A color, a texture, a size, or a style chosen meanwhile applies to it, and it stays open.
- Another tool, a save, New, Open, Host, Join, and closing the window first make it part of the drawing, closed, as
  they do with a text. One corner alone is no polygon, and goes.
- When somebody else in a session chooses New, it stays, closed, with the drawing it was begun on, in your own
  "Gus Kit Versions", and does not come to the new drawing. A stroke and a text do the same, also a text that is too
  large to be sent.
- It stays open when a session ends, and Undo takes it back once it is closed.

In the same way, a stroke whose button is still down when the tool changes ends there, drawn by the tool that began it,
and one whose pointer is taken away, as when the window is minimized, ends where it is.

Holding **Shift** keeps a line and a polygon's side to steps of 45 degrees and a rectangle square. A shortcut, such as
Command Shift S, leaves them as they show: a Shift that comes with or after Command changes nothing, and what an
earlier one made regular stays so. A circle is always round: the drag goes from its center to its edge.

## Outline, filled, or both

**Shape** offers these three for the rectangle, the circle, and the polygon, and each remembers its own. *Both* is the
color or texture inside, and round it an edge in a darker shade of its color, or in a lighter one when the color is
nearly black. Until a style is chosen, a shape is an outline in plain color and filled with a texture.

A shape is one step of Undo. The Select tool moves, resizes, and changes it afterwards
([Selecting, moving, and resizing](guskit-select.md)).

## How it is drawn

`guskit/shape.rs` turns a shape into rows of pixels with integers alone, so every side of a session and every machine
gets the same ones. A thick line is all that a round pen covers on its way: a row of it is the union of what the pen
covers along each side, which leaves no gap or bump at a corner and does not depend on the order. A fill takes every
place that the outline goes round, so a star whose sides cross has no hole.

What shows while a shape grows is made of the same rows. Plain rows go to the GPU as they are. A texture keeps one
picture of the shape in progress, and a frame changes only the pixels that differ from the frame before. While only
slime or lava moves in a shape, its rows stay as they are, and each bubble looks only at the parts near it.

A shape can stay open for long, so pens and erasers show over every shape in progress, also over somebody else's. Once
the shape is finished, it lies over what was drawn before it.

## In a session

A shape travels as one operation, `DrawOp::Shape`: the tool, its thickness, style, texture, color, and corners. A
receiver refuses one with an unknown tool or texture, more than 2,048 corners, a number of corners that does not fit the
tool, or a place beyond [the farthest one](guskit-canvas.md#going-about), and it changes nothing then. What the others see
while a shape is drawn carries the same fields.

Both sides need the same version of the session protocol ([Sharing a Gus Kit canvas](guskit-sharing.md)).
