# Saving in Gus Kit

Gus Kit never loses a drawing to a save, a new drawing, or a closed window.

## What is in the picture

A picture is the used rectangle of [the endless canvas](guskit-canvas.md): the smallest one that holds everything drawn,
with its thickness, and no margin. What was wiped out completely, or drawn and taken back, does not count, and a white
shape does. The color of the paper fills what lies between, and of colored paper with nothing on it a picture shows a piece of
640 by 400. An empty drawing has nothing to save, and the status line says so.

A PNG opens again as the same drawing, with its shapes, its paper, the place of everything, and the view on it. Other
programs see a plain picture. A BMP, and a picture from elsewhere, opens as one thing on white paper, which can be moved like
any other, with its middle in the view.

A picture is at most 16,384 pixels wide and high, and at most 16,777,216 pixels in all, which other programs open too. When a
drawing is larger, Save says how large it is, and offers a smaller picture of it: a half as wide and high, a quarter, and so on.
The PNG still has the whole drawing beside that picture, so in Gus Kit it opens as large as it was, and nothing is lost.
Gus Kit makes and writes a picture 64 rows at a time, so two dots very far apart don't fill the memory.

## A file that is already there

Save and Save As ask before they write over a file that holds another drawing:

- **Keep Both**, the default, saves under the next free name ("cat 2.png") and goes on with that name.
- **Replace** saves under the name. The old drawing goes to a folder "Gus Kit Versions" beside it first,
  with the date and time in its name: "cat (Dec 25, 7.32.10 PM).png". If it cannot go there, the save stops
  and says so, and the old file stays as it was.
- **Cancel** saves nothing.

Save asks nothing when no file has the name, or when the file there already holds this drawing, with the shapes
that lie hidden behind others too. It also asks nothing over the drawing's own file, while that holds what
this window last opened or saved there. Gus Kit
knows it by its SHA-256, because a size and a time can stay the same on a share. Save asks when the file
holds anything else, which somebody else has saved. Save As asks over any other file.

The first save over a drawing that was opened from a file moves the opened one to "Gus Kit Versions", once
for each time it is opened. The saves after it, and those of a drawing that began in this window, replace
this window's own last save and add no version.

A question is about the drawing in front, and no other one comes there before it is answered.

In a session that somebody else hosts, a save has all that this window's user drew and wrote, also what the
host has not answered yet.

What another machine saves to a shared folder counts too. A save replaces only the one file it looked at, or
the question was about: when another file has come since, Save asks again. A save writes a temporary file,
renames the old drawing to its version, and gives the new one the name with a rename that refuses to replace
anything (`RENAME_NOREPLACE`, which the SMB server decides in one step). So when two machines save the same
name at the same moment, the second one to finish asks. An old drawing that is not kept takes a version's
name too, but beside the new one, and is removed when the new one is on the disk. It stays there if the save
is cut off, or if somebody else's file takes the name in that moment.

If the share goes away in the middle, the save fails with the reason, and the drawing stays open with its
unsaved changes. When that happens after the old drawing was renamed, the message says where it is.

A version keeps its name's characters except those a share or a Mac refuses, which become "-".

A template that is replaced or deleted goes to the home folder's "Gus Kit Versions" in the same way
([Templates in Gus Kit](guskit-templates.md#your-own-templates)).

A PNG keeps lava and slime moving, and a BMP keeps them as a still picture, which the status line says after the save
([Textures in Gus Kit](guskit-textures.md)). A PNG also keeps the shapes, so that they can still be selected when it is
opened again ([Selecting, moving, and resizing](guskit-select.md#in-a-file)).

Open takes a picture as large as Save writes one, wherever it comes from.

## A drawing nobody saved

While a drawing has unsaved changes, also ones that no pixel shows, a copy goes to "Gus Kit Versions" in the
home folder, at once and then at
most once a minute. Each drawing has one file there, named after its own file or "Unsaved drawing", with the
time of its first copy. It is always a PNG, also when the drawing was opened from a BMP, so lava and slime go on
moving in it. It has all of the drawing, and beside that a small picture of at most 1,024 pixels each way, because writing a full
one of lava took seconds and 30 MB. Going to another tab, a session that ends, Don't Save, and closing the tab or the window each leave the
last state there. An empty canvas
leaves nothing, but white slime or a white shape on it is a drawing. The copies are written on a thread of their own, and a copy that
fails is reported once in the status line.

A copy that you open and save is yours from then on: Gus Kit writes no more to it, and makes a new copy of the unsaved drawing.
In the file, an empty chunk `gkCP` marks a copy that nobody saved over.

What was unsaved when Gus Kit ended is open again the next time, from these copies ([Many drawings in Gus
Kit](guskit-tabs.md#what-is-open-again)).

**File > Open Version...** (Command Shift O) opens the picker in that folder. Gus Kit never removes a version.

The code is `guskit/versions.rs` (names, and the save that keeps the old drawing), `guskit/file_io.rs` (when a
save asks), and `guskit/keeper.rs` (unsaved drawings).
