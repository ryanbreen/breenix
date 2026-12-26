# Textures in Gus Kit

**Texture**, under Color in the side panel, chooses what the tools paint with: plain (the default), crayon,
chalk, spray paint, bricks, stripes, dots, grass, wood, lava, or slime. Lava and slime move. Choosing a texture
or a color leaves the tool as it is.

| Tool | With a texture |
|---|---|
| Pen | The smallest brush, because one pixel shows nothing of a texture |
| Brush | A stroke of it; crayon, chalk, and spray paint leave specks of the paper bare |
| Fill | The area of one paint round the press: a wall of bricks is one area, whichever of its shades was pressed |
| Line | As wide as the brush size chosen |
| Rectangle and circle | Painted whole, not only the outline |
| Text | Letters of it ([Text in Gus Kit](guskit-text.md)) |
| Eraser | No difference |
| Pull | Stretches slime and lava that are there, and paints nothing ([Pulling slime and lava](guskit-jiggle.md)) |

A texture takes the color chosen, with lighter and darker shades of it. Lava always looks like lava.

A pattern belongs to the canvas, not to the stroke, so two strokes side by side join without a seam.

## What stays still

A still texture's pixel is an integer function of its place, the color, and the texture (`guskit/textures.rs`),
and is written into the picture like any other pixel. Every side of a session computes the same bytes. A new
texture is one entry at the end of `TEXTURES` and one function, and `TEXTURES` in `libs/libcollab/src/wire.rs`
goes up by one.

## What moves

The canvas holds a second layer beside its pixels, one material number for each (0 stays still), and there is
no layer while nothing moves. The pixel under a material holds the color it was painted with. The layer belongs
to the canvas: undo, the digest that a session compares, the fill, the eraser, and painting over it all treat it.

How a material looks is a function of place, color, and time (`guskit/materials.rs`). It is drawn for the screen
and never stored. A new material is one entry in `MATERIALS` and one function, which knows nothing of the shape
it fills. It draws a square tile that repeats without a seam, at each of the 128 moments of a loop, 33 ms apart.

`guskit/living.rs` puts it on the screen:

- The CPU computes a tile once for each moment, the first time round the loop. After that a frame is copies on
  the GPU. Tiles take at most 64 MiB; a material beyond that has its tile computed for each frame.
- A material in more than 256 pieces, as under a scribble of crayon, is copied whole, and the still pixels go
  over it from a picture with holes. So a frame costs about the same however the lava is cut up.
- Only the parts of the window where something moves are drawn again.
- A drawing where nothing moves has no timer, no layer, and no tile. The panel shows a texture still; in the
  open popover lava and slime move.
- While the window is minimized, or one window covers all of it, nothing is drawn. The desktop has no event for
  that, so Gus Kit asks for the list of windows four times a second, and only while something moves.
- At most 24 combinations of material and color move at once. An area of one more shows its plain color.

## In a session

A drawing operation carries the texture with the color, and the first copy sent to somebody who joins carries the
layer. A texture or a material that this Gus Kit does not know, or a layer of the wrong size, is refused before
it is used. Each side runs its own clock, so the lava is the same shape on both but not at the same moment.

## In a file

A PNG holds one moment as its picture, which every program can show, and a chunk that brings the movement back
in Gus Kit. The chunk is `gkMT`: ancillary, private, and unsafe to copy, so a program that changes the picture
drops it. All numbers are big-endian:

| Bytes | |
|---|---|
| 1 | The chunk's version, 1 |
| 4, 4 | Width and height |
| 4 | The CRC-32 of the picture's RGB bytes |
| 5 or 8, repeated | A run of pixels, row by row: the material, the count in 4 bytes, and unless the material is 0 its color in 3 |

A chunk that is damaged, that was made for another picture, or that names an unknown material is ignored, and the
still picture opens.

A BMP holds the one moment only. When something in the drawing moves, the status line says so after the save.
