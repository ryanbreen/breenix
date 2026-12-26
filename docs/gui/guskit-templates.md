# Templates in Gus Kit

**File, New from Template...** (Command Shift N) shows ten pictures to start from: a volcano, a slime monster, a
rocket, a castle with a dragon, a reef, a robot, a race track, a haunted house, a comic page with empty panels and
balloons, and a page of outlines to color in. A click on one opens it, or the arrow keys and Return. Escape
closes the sheet.

What opens is a new drawing with no name, as after New. Nothing done to it reaches the template, which is part of the
program and not a file: it opens the same way every time. Save puts the drawing in a new file, under the first free name
of `untitled-1.png`, `untitled-2.png`, and so on, and Save As asks for a name. If the drawing that is open has
changes, choosing a template first asks about them, exactly as New does. A template nobody has drawn on yet asks nothing.

The pictures use what a hand has: every shape, thin and thick lines, plain colors, all the textures, and many of the
fonts. Lava and slime move and can be pulled, and a color can be poured over any part of them. Each shape, line, and word
can be moved and resized with Select ([Selecting, moving, and resizing](guskit-select.md)). Only the ground is paper: its
color goes on in every direction ([The endless canvas](guskit-canvas.md)), and so there is always room beside the picture.

## How a template is drawn

A template is a recipe in `guskit/templates.rs`. It draws with `guskit/easel.rs`, which has the shapes, lines, and
letters of Gus Kit at places on a stage of 1000 by 600. The stage stretches over what the view shows at true size, in the middle
of the drawing. A thing with a form of its own, such as a rocket, stands at a place on the stage and grows evenly, so a wheel is
round in every window and nothing is cut off. Land and water end at the stage's edges.

To add one, write its function and its line in `TEMPLATES`. The sheet (`guskit/sheet.rs`) draws the card from the
same recipe, one card at a time while the sheet is open, and keeps the pictures while the program runs. Look at a new one
in a small, a narrow, and a large window.

## In a session

New from Template works in a session, whoever chooses it, and as with New everybody gets the new drawing. The machine
where it was chosen clears the drawing and sends the picture as the operations that a hand with the tools would send,
and its words as letters ([Text in Gus Kit](guskit-text.md#in-a-session)). So the pictures are the same on every side,
and one Undo takes the template off the paper. The first operation, `DrawOp::Begin`, draws nothing and says that all of
them belong to the drawing that this machine has just cleared.

When two people open templates at the same moment, everybody gets the one that the host hears of last, whole. The host
refuses what is still to come of the other one (`libs/libcollab/src/sheets.rs`), so it has to have this Gus Kit too.
Nobody loses a drawing: each one that was replaced goes to `Gus Kit Versions`, with what somebody still had in hand on it. A
save that was under way goes on for the old drawing, and the template gets neither its name nor the leave to write
over its file.

When a session has ended, New and New from Template begin a drawing of this window's own, and it can be drawn on at once.
