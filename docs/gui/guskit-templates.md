# Templates in Gus Kit

**File, New from Template...** (Command Shift N) shows pictures to start from: one's own templates, and below them twelve
that come with Gus Kit: a volcano, a slime monster, a rocket, a castle with a dragon, a reef, a robot, a race track, a
haunted house, a comic page with empty panels and balloons, a night sky with Saturn, the surface of Mars, and a page of
outlines to color in. A click on one opens it, or the arrow keys and Return. Escape closes the sheet. When there are more
than have room, they scroll.

What opens is a new drawing with no name, as after New. Nothing done to it reaches the template, which opens the same way
every time. Save puts the drawing in a new file, under the first free name of `untitled-1.png`, `untitled-2.png`, and so
on, and Save As asks for a name. If the drawing that is open has changes, choosing a template first asks about them,
exactly as New does. A template nobody has drawn on yet asks nothing.

The pictures of Gus Kit use what a hand has: every shape, thin and thick lines, plain colors, all the textures, and many of
the fonts. Lava and slime move and can be pulled, and a color can be poured over any part of them. Each shape, line, and
word can be moved and resized with Select ([Selecting, moving, and resizing](guskit-select.md)). Only the ground is paper, and
all of the night sky and of Mars. The ground's color goes on in every direction ([The endless canvas](guskit-canvas.md)),
so there is always room beside the picture.

## Your own templates

**File, Save as Template...** asks for a name and keeps the open drawing as a template. Its shapes stay shapes, with their
textures, texts, and fonts. The open drawing stays as it is: its name, its file, and whether it counts as saved. A template
has all of the drawing, as a saved picture does, however large that is. It opens in its own size with all of it in the
view.

A template is an ordinary Gus Kit picture in the folder `Gus Kit Templates` of the home folder, called as its file is. So a
PNG or a BMP that somebody copies there, from another computer too, is a template. In a name, the characters that a share or
a Mac refuses become "-". A name that is taken asks, as a save does: Replace, Cancel, or Keep Both. What is replaced goes to
`Gus Kit Versions` in the home folder first ([Saving in Gus Kit](guskit-saving.md)).

In the sheet, the button with three dots beside a name has **Open**, **Rename...**, and **Delete...**. The Delete key asks
the same about the chosen one. A click on the picture only ever opens it. Deleting asks first, Return and Escape both
keep the template, and a deleted one goes to `Gus Kit Versions`, where File, Open Version... finds it. Only the file that
the card showed is deleted: when somebody has saved another template under the name meanwhile, that one stays, and the
question says so.

A file that is damaged has a card that says so. It opens nothing, and can be renamed and deleted. A file that is no
picture is passed over.

The code is `guskit/shelf.rs`. It looks into the folder when Gus Kit starts, whenever the sheet opens, and after a change of
its own. A thread reads the files and makes the small pictures, one after another, so the sheet is there at once: a card is
white until its picture comes. The pictures are kept while the program runs, and made again only for a file that has changed
or for cards of another size.

## How a template of Gus Kit is drawn

It is a recipe in `guskit/templates.rs`. It draws with `guskit/easel.rs`, which has the shapes, lines, and
letters of Gus Kit at places on a stage of 1000 by 600. The stage stretches over what the view shows at true size, in the middle
of the drawing. A thing with a form of its own, such as a rocket, stands at a place on the stage and grows evenly, so a wheel is
round in every window and nothing is cut off. Land and water end at the stage's edges.

To add one, write its function and its line in `TEMPLATES`. The sheet (`guskit/sheet.rs`) draws the card from the
same recipe, one card at a time while the sheet is open, and keeps the pictures while the program runs. Look at a new one
in a small, a narrow, and a large window.

### A background

Saturn Night (`guskit/saturn.rs`) and Mars (`guskit/mars.rs`) are pictures to draw on, and Select must not take a piece of
their sky or ground. Select takes things and never paper, so such a recipe ends with `Easel::press`: all that was drawn so
far becomes a part of the paper, with the same pixels. In a file and in a session it is then paper like any other, and
drawing on it costs what drawing on bare paper does, however many shapes it was drawn with. A session gets it as one
picture, as it does a template of one's own, so nobody sees half a sky or takes a piece of it.

Beyond Saturn Night the paper is plain, in the color that the sky has at its edges, and has no stars. On Mars the sky and the
ground differ, so the paper has the color of the dust in the air, which lies between the two. Both go on beyond the
stage, about as far again as it is wide and high, and go over into the dust on their way. So neither has an edge, however
far out one zooms.

What is erased on a background becomes the paper's color. Fill pours into one color only, and a sky has many that differ a
little, so a fill on it covers one band of the sky, or one star.

## In a session

New from Template works in a session, whoever chooses it, and as with New everybody gets the new drawing. The machine
where it was chosen clears the drawing and sends the picture as the operations that a hand with the tools would send,
and its words as letters ([Text in Gus Kit](guskit-text.md#in-a-session)). So the pictures are the same on every side,
and one Undo takes the template off the paper. The first operation, `DrawOp::Begin`, draws nothing and says that all of
them belong to the drawing that this machine has just cleared.

Nobody else has a template of one's own, so it is sent whole: `DrawOp::Put` carries the bytes that a file has of
a drawing, in parts of at most 60,000. Nothing of it is there before the last part, which says whether its things are
things, or all of it is paper, as with a background. Then every side puts the same under what others drew and poured
meanwhile, whose shapes stay shapes. So somebody who fills the bare paper while a template comes has that color all over the
paper, and one Undo of the fill shows the paper of the template. A drawing of more than 14 MiB in that form is refused
with a message, and the open one stays. `DrawOp::Put` came with version 6 of the session's protocol, and since version 7 a
template has no edge in a session either.

When two people open templates at the same moment, everybody gets the one that the host hears of last, whole. The host
refuses what is still to come of the other one (`libs/libcollab/src/sheets.rs`), so it has to have this Gus Kit too.
Nobody loses a drawing: each one that was replaced goes to `Gus Kit Versions`, with what somebody still had in hand on it. A
save that was under way goes on for the old drawing, and the template gets neither its name nor the leave to write
over its file. Save as Template goes on too, and asks about a name that is taken as it always does.

When a session has ended, New and New from Template begin a drawing of this window's own, and it can be drawn on at once.
