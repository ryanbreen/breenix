# The format of a .gus file

A `.gus` file is one drawing of Gus Kit, with all of it: the paper, every line, shape, text, and picture in its order, with
textures, and where somebody last looked. A PNG is what Gus Kit exports for other programs, and [Saving in Gus
Kit](guskit-saving.md) says when it writes which.

`guskit/gus.rs` writes and reads the file, and `guskit/pack.rs` the paper and the things in it. `tests/guskit_files.rs` checks
both.

## The file

| Bytes | |
|---|---|
| 4 | `89 47 55 53`: the byte 137, which is no letter, and `GUS` |
| 1 | The format's version, 1 |
| the rest | Parts, one after another |

All numbers of the file and of its parts' heads are whole numbers without a sign, with the highest byte first. Each part is:

| Bytes | |
|---|---|
| 4 | Its type, four letters |
| 1 | What it says of itself. Bit 0: a reader that does not know the part cannot open the file. Bit 1: the body is packed, as zlib (RFC 1950). The others are 0 |
| 4 | How long the body is in the file |
| 4 | How long the body is unpacked, which for one that is not packed is the same |
| as many as it says | The body |
| 4 | The CRC-32 of all of the part before it, as in a PNG |

A part is packed when that makes it shorter. The parts are, in this order:

| Type | Must be known | Body |
|---|---|---|
| `COPY` | no | Nothing. It marks a copy of unsaved work that Gus Kit made by itself, and nobody saved over |
| `VIEW` | no | 4, 4, and 4 bytes: the place in the middle of the view, across and down, each with a sign, and the zoom in 256ths of true size |
| `TINY` | no | A PNG of the drawing, at most 480 pixels wide and high, for lists of files. It is not packed again |
| `PAPR` | yes | The paper, below. There is exactly one |
| `THNG` | yes | Some of the things, below. A part ends with the thing that brings it to 1 MiB or more, so a large drawing has several, and damage in one leaves the others |
| `ROOM` | no | Zeros, which only make the file longer ([Memory](#memory)) |
| `DONE` | yes | 4 bytes: how many things the drawing has. It is the last part, and nothing follows it |

`COPY`, `VIEW`, `TINY`, and `ROOM` can be missing, and a drawing without things has no `THNG`.

## What a reader does

- **The version is another one:** a newer Gus Kit made the file, and this one says so.
- **A part has a type or a bit that it does not know:** it passes over the part, unless bit 0 says that it must be known. Then
  a newer Gus Kit made the file.
- **A part has the right checksum, but says something that the reader does not know,** such as a texture: the same.
- **A checksum is wrong, a part is cut off, `PAPR` or `DONE` is missing, the number in `DONE` is another one, or
  something follows `DONE`:** the file is damaged. Gus Kit offers what it can read of it as a new drawing.

So something new that an older Gus Kit can do without goes into a part of its own without bit 0. Something that changes how the
drawing looks goes into one with bit 0, or into what is there already with a new number. The version changes only when the
parts themselves do.

## Memory

A small file can unpack to a very large one. So a file of *n* bytes may have at most 64 *n* + 16,777,216 bytes in its unpacked
parts, and at most 64 *n* + 33,554,432 pixels that have a color for each: those of its pictures from elsewhere, and
those of the pieces of paper on which something is. A reader stops at the first part that goes beyond that, before it
unpacks the part. Few drawings need more, such as several large pictures of one color. For those the writer adds a `ROOM` as
long as it takes, so whatever is saved opens again.

A drawing has at most 20,000 things, and if there is more than one, they take at most 25,165,824 bytes in memory. A thing takes
160 bytes there, and 8 for each of its points, 40 for each part of its letters and the bytes of that, 64 for each mark, 8
for each point of an eraser, and 12 for each stretch that was poured. Gus Kit itself makes the lowest things a part of
the paper before there is more, so it writes no such file, and it refuses one. Otherwise somebody who joins a session would have
fewer things than the one who opened the file.

## The paper and the things

What is packed into `PAPR` and `THNG` is written in the same way as in a message of a session (`libs/libcollab/src/wire.rs`):

| Name here | Bytes |
|---|---|
| count | A whole number from 0, in as few bytes as it needs: seven bits in each, the lowest first, and the highest bit says that another byte follows. At most 32 bits |
| int | One with a sign, as a count: twice the number, or for one below 0 twice what it lies below 0, less 1 |
| place | Two ints, across and down, each from -16,777,216 to 16,777,216 |
| box | The place of its upper left corner, and its width and height as another place |
| points | A count, and each point as a place, by how far it lies from the one before. The first lies from (0, 0) |
| paint | 1 byte for the texture, 0 for a plain color, and 3 for red, green, and blue ([Textures](guskit-textures.md)) |
| ink | A paint, and a place: how far the thing had been moved when it got the paint, so that a texture goes along with it |

**`PAPR`** has a paint, which is the paper's own and goes on without an end. Then come the pieces of 64 by 64 pixels on which
something else was poured or is left from an older file: a count, and for each its place, in pieces and not in pixels, and
its runs.

A run is a count, which is 8 times its pixels plus its kind, and what the kind needs. The runs of a piece go row by row and
cover its 4,096 pixels exactly:

| Kind | | Then |
|---|---|---|
| 0 | The paper shows | |
| 2 | One color | 3 bytes |
| 3 | Something that moves | 1 byte for the material, 3 for the color, and a place where its pattern begins |
| 4 | A color for each | 3 bytes for each pixel |
| 5 | All of the piece in one paint, as its only run | A paint, and a place where its pattern begins |

**`THNG`** has a count, and as many things, the lowest first. The things of the next `THNG` lie over those. A thing is:

| | |
|---|---|
| 1 byte | Its form: 0 a stroke, 2 a line, 3 a rectangle, 4 a circle, 7 letters, 8 a picture from elsewhere, or 9 a polygon |
| what the form needs | For 0, 2, 3, 4, and 9: points, of which 2, 3, and 4 have two. For 7: a count, and for each part a box, a count of bytes, and those, which say how much a letter covers of each pixel (`libs/libcollab/src/coverage.rs`). For 8: the width and the height as a place, and the runs of its pieces of 64 by 64 pixels, row by row, as those of the paper |
| 1 byte | How thick its line is, from 1 |
| 1 byte | What it has. Bit 0: a line. Bit 1: an inside. Bit 2: an edge round its letters. Bit 3: a fill went over the line, so that it leaves no specks of the paper bare. A picture has 0 here, and every other thing bit 0 or 1 |
| what it has | The ink of the line, the ink of the inside, and for the edge 1 byte for how thick it is, and its ink |
| a box | Where it lies now, which for one that was resized is another box than round its points |
| a place | How far it was moved in all |
| a count, and marks | What was erased from it and poured into it, in order |

A mark begins with the box that the thing lay in at that time, and 1 byte:

| | Then |
|---|---|
| 0, erased | 1 byte for how thick the eraser was, and points |
| 1, poured into what is bare of it, or 2, poured over its line | An ink, a count, and as many stretches of pixels, by rows: for each a place, by how far it lies from the one before, and a count for its length |

Letters are pixels, and not a text with a font, so a drawing looks the same where the font is another.

## Pictures of before

Before it had files of its own, Gus Kit saved PNGs, with the drawing beside the picture in a chunk `gkOB`. The oldest have only
what moves, in one called `gkMT`. Every one of them still opens as the drawing that it is, and `guskit/files.rs` has their
bytes. Gus Kit writes neither any more.
