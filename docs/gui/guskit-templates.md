# Templates in Gus Kit

**File, New from Template...** (Command Shift N) shows pictures to start from: one's own templates, and below them twelve
that come with Gus Kit: a volcano, a slime monster, a rocket, a castle with a dragon, a reef, a robot, a race track, a
haunted house, a comic page with empty panels and balloons, a night sky with Saturn, the surface of Mars, and a page of
outlines to color in. A click on one opens it, or the arrow keys and Return. Escape closes the sheet. When there are more
than have room, they scroll.

What opens is a new drawing with no name, in a tab of its own, as after New. Nothing done to it reaches the template, which
opens the same way every time. Save puts the drawing in a new file, under the first free name of `untitled-1.gus`, `untitled-2.gus`, and so
on, and Save As asks for a name. Closing a template that nobody has drawn on yet asks nothing.

The pictures of Gus Kit use what a hand has: every shape, thin and thick lines, plain colors, all the textures, and many of
the fonts. Lava and slime move and can be pulled, and a color can be poured over any part of them. Each shape, line, and
word can be moved and resized with Select ([Selecting, moving, and resizing](guskit-select.md)). Only the ground is paper, and
all of the night sky and of Mars. The ground's color goes on in every direction ([The endless canvas](guskit-canvas.md)),
so there is always room beside the picture.

## Your own templates

**File, Save as Template...** asks for a name and keeps the open drawing as a template. Its shapes stay shapes, with their
textures, texts, and fonts. The open drawing stays as it is: its name, its file, and whether it counts as saved. A template
has all of the drawing, as a saved one does, however large that is. It opens in its own size with all of it in the
view.

A template is an ordinary `.gus` file in the folder `Gus Kit Templates` of the home folder, called as its file is. So a
drawing, a PNG, or a BMP that somebody copies there, from another computer too, is a template, and so are the PNGs that an older Gus
Kit kept there. In a name, the characters that a share or
a Mac refuses become "-". A name that is taken asks, as a save does: Replace, Cancel, or Keep Both. What is replaced goes to
`Gus Kit Versions` in the home folder first ([Saving in Gus Kit](guskit-saving.md)).

In the sheet, the button with three dots beside a name has **Open**, **Rename...**, and **Delete...**. The Delete key asks
the same about the chosen one. A click on the picture only ever opens it. Deleting asks first, Return and Escape both
keep the template, and a deleted one goes to `Gus Kit Versions`, where File, Open Version... finds it. Only the file that
the card showed is deleted: when somebody has saved another template under the name meanwhile, that one stays, and the
question says so.

A file that is damaged has a card that says so. It opens nothing, and can be renamed and deleted. A file that is no
drawing and no picture is passed over.

The code is `guskit/shelf.rs`. It looks into the folder when Gus Kit starts, whenever the sheet opens, and after a change of
its own. A thread reads the files and makes the small pictures, one after another, so the sheet is there at once: a card is
white until its picture comes. That of a `.gus` file is in the file. The pictures are kept while the program runs, and made again only for a file that has changed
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
drawing on it costs what drawing on bare paper does, however many shapes it was drawn with. One operation makes it
(`DrawOp::Put`), so one Undo takes it off.

Beyond Saturn Night the paper is plain, in the color that the sky has at its edges, and has no stars. On Mars the sky and the
ground differ, so the paper has the color of the dust in the air, which lies between the two. Both go on beyond the
stage, about as far again as it is wide and high, and go over into the dust on their way. So neither has an edge, however
far out one zooms.

What is erased on a background becomes the paper's color. Fill pours into one color only, and a sky has many that differ a
little, so a fill on it covers one band of the sky, or one star.

## In a session

A template opens a drawing of one's own in another tab, also from a drawing that others have open, and changes nothing for
them. Whoever opens it gets it as any drawing: whole, with its shapes, its words as letters ([Text in Gus
Kit](guskit-text.md#in-a-session)), and its paper. Nobody else needs the template.
