# The endless canvas of Gus Kit

A drawing goes on in every direction, also to the left and up. It has no size, no frame, and no scroll bar. The window
shows a part of it, and a larger window shows more. A new drawing and a template begin in the middle of the view.

## Going about

| To | Do |
|---|---|
| Move the view | Two fingers or the wheel, and Shift with the wheel to the left and right; hold the space bar and drag; or the arrow keys, Page Up, and Page Down, while nothing is selected |
| Zoom toward the pointer | Command with two fingers or the wheel |
| Zoom in steps | Command + and Command -, or the plus and minus at the right end of the status line |
| See the true size | Command 0, or a click on the percent between them |
| See all of it | **View, Show Whole Drawing** |
| Go back to the drawing | **View, Go to Drawing**, the Home key, or a click on the arrow |

When a stroke, a shape, a polygon's corner, a text, or a drag with Select reaches the edge of the window, the view goes on
by itself. It goes faster the nearer the hand is to the edge. Drawing that begins at the edge does not move it at once.

When nothing of the drawing is in the view, a small arrow at the edge points to it.

The zoom goes from 5% to 1600%. Show Whole Drawing never enlarges, and shows the drawing at 5% at least: one that is wider
than about twenty windows does not fit, and shows a part. Sizes in the side panel are pixels of the drawing at every zoom,
and the pointer's circle is as large as what the tool paints there. The handles of Select, the marks, the pointers, the names, and
the arrows keep their size on the screen.

The view is one's own. It is no part of the drawing, of Undo, of whether there is something to save, or of an exported
picture. Each person in a session has their own, and a drawing's file keeps the one of who saved it.

**The farthest place** the view goes to is 8,388,608 pixels from the middle, each way. At true size a wheel turned
without a stop takes hours to get there. A drawing may reach twice as far, to 16,777,216, so that what is drawn at the
farthest place has room, and nothing beyond that is taken from a file or a session.

## Fill

Inside something closed, Fill colors what is inside, also when the closed line goes on outside the window. Where the color would run out
to the endless paper, it colors the paper itself, everywhere, with the color or the texture, and Undo takes that back in
one step. What was drawn keeps its own color, white strokes too. An outline whose inside is bare shows the paper, so its inside changes
with it. The eraser bares the paper in the color that it has.

A line across a shape divides it, however large the shape is: each part is filled alone, and both go along with the shape.
In a picture from elsewhere, Fill stays inside the picture, also when what it fills there is as white as the paper round it.

Slime and lava as paper move, and only what shows of them is drawn.

The search for an edge goes by pieces of 128 by 128 pixels. A piece with nothing in it is one step, and beyond the last thing
drawn there is only paper, so where the view is makes no difference. A region of more than 8 million pixels goes on by its
rows in place of its pixels.

## The picture that is exported

A drawing's file has all of it, however far it reaches. An exported PNG is exactly the used rectangle: the smallest one that holds
everything drawn, with its thickness, and no margin. What was wiped out or taken back does not count, and a white shape does.
The color of the paper fills what lies between. [Saving in Gus Kit](guskit-saving.md) has the rest.

## How it works

`guskit/scene.rs` keeps the things of a drawing, with places as signed numbers, and the paper that was poured or came from an
older file in pieces of 64 by 64 pixels. A piece that is all one paint is kept as that paint alone, so what is poured
between lines takes memory for its edge. So the memory follows what was drawn, not how far apart it is.

Undo keeps 32 steps, or as many as fit in 32 MiB beside the drawing as it is, pictures from elsewhere included. The last step
always stays, however large the picture is that it took away.

| File in `userspace/programs/src/guskit/` | |
|---|---|
| `view.rs` | The place and the zoom of the view, and how it goes on to the next |
| `travel.rs` | The wheel, the space bar, the keys, the zoom's buttons, the edge, and the arrow |
| `written.rs` | The letters of a text, found by their place |
| `tiles.rs` | The pixels of the drawing in pieces of 128 by 128, made where somebody looks |
| `screen.rs` | Those pieces on the GPU, and a frame made of them |
| `progress.rs` | What is still being drawn |

**No shimmer.** While a pixel of the drawing is more than half as wide as one of the screen, a piece holds the pixels of
the drawing. Farther out it holds squares of 2, 4, 8, or 16 pixels, and
what is drawn is painted at that size, no thinner than one square, at twice the size and then averaged. So a thin
line stays, and a square has its place on the drawing, not in the window. 64 squares always fill a whole number of the screen's
pixels, and the view moves by whole ones, so each square looks the same wherever the view is. Far in, a pixel is a crisp
square.

**60 frames a second.** The pieces round the view stay on the GPU. A frame that moves the view copies them and paints
nothing, however much was drawn. Where a piece comes in, it is made in the time that the frame has left, those in the
middle first, and shows bare paper or what the last zoom had until then. A new zoom shows the old pieces larger or
smaller at once and then sharpens. Slime and lava are drawn under holes in the pieces, and from far off as one small tile
of the pattern that repeats.

**One surface has all of it.** The pieces lie on one surface of at most 56 MB, because QEMU's graphics card takes none of
more than 16,384 separate pages. In a window that is so large that it would show more, a square is twice as wide. While a thing is
moved there is a second one with its picture, as large as the part of it that the window can show. If the card has no room for that, each move
paints the thing.

## Measured

In a running desktop on ARM64 in QEMU, with a window of 1148 by 639 at twice the pixels. "Before" is a canvas of 3000 by 2200
that the window scrolls over. Each pair is the median and the 99th percentile.

| | Before | Now |
|---|---|---|
| Making a frame while the view moves over 5,000 strokes, at 100% | 6.4 ms, 8.4 ms | 3.7 ms, 13 ms |
| The same at 400% | | 2.7 ms, 7.5 ms |
| The same at 50% | | 4.8 ms, 14 ms |
| The same at 25% | | 7.3 ms, 26 ms |
| Making a frame of lava as paper, at 100%, 41%, 11%, and 5% | | 3.1, 7.3, 7.5, and 8.0 ms, and 10 ms or 11 ms |
| The same while the view moves | | 2.2, 6.9, 8.7, and 9.4 ms, and 7 to 17 ms |
| From the pointer's event to a brush's frame, on an empty drawing | 1.2 ms, 5 ms | 1.6 ms, 5 ms |
| The same on 5,000 strokes | 1.2 ms, 5.3 ms | 1.5 ms, 7.3 ms |
| Memory of the program with nothing drawn, and with 5,000 strokes | 9.4 MB, 27 MB | 4.9 MB, 9.2 MB |
| The same with 5,000 strokes spread over 100,000 pixels | | 7.2 MB |

Lava shows a new picture 60 times a second at every one of those zooms. A moving view shows one every 8 ms in the median, and over
5,000 strokes at 25% one of a hundred frames comes later than the screen's 60 a second. The surfaces on the graphics card
take 34 to 110 MB of the 192 MB that a program may have.

On the drawing's side alone, a fill that finds its edge round 78 million pixels takes 0.11 s, one that colors the paper
0.5 ms, and a file of two dots 16,777,216 pixels apart is 6.3 KiB, nearly all of it its small picture.
