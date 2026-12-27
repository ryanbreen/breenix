# Saving in Gus Kit

Gus Kit never loses a drawing to a save, a new drawing, or a closed window.

A drawing is saved as a file of its own, `cat.gus`. It has all of the drawing: the paper, every shape, text, and picture in its
order, the textures, and where you looked. No size of a picture limits it, and it opens again as it was. [The format of a .gus
file](guskit-format.md) describes it byte by byte. A PNG is a picture of a drawing for other programs, and Gus Kit exports one when
you ask for it.

Save, for a drawing without a name, takes the first free name of `untitled-1.gus`, `untitled-2.gus`, and so on in the home folder. An
empty drawing has nothing to save, and the status line says so.

A name typed in Save As without an ending gets `.gus`, and so does one that ends in `.png` or `.bmp`, in place of that. Whoever
saves wants to have the drawing again, and "cat.png" there means "cat". So Gus Kit asks nothing, and the picture is one command
away.

## A picture for other programs

**File > Export as PNG...** (Command Shift E) offers the drawing's name and folder, "cat.png" beside "cat.gus", and asks before it
replaces a file. The PNG is a plain picture with nothing hidden in it. An export is no save: the drawing keeps its file, and stays
unsaved if it was.

The picture is the used rectangle of [the endless canvas](guskit-canvas.md): the smallest one that holds everything drawn,
with its thickness, and no margin. What was wiped out completely, or drawn and taken back, does not count, and a white
shape does. The color of the paper fills what lies between, and of colored paper with nothing on it the picture shows a piece of
640 by 400. Slime and lava stand still in it, at one moment, and the status line says so.

A picture is at most 16,384 pixels wide and high, and at most 16,777,216 pixels in all, which other programs open too. When a
drawing is larger, Export says how large it is and offers a smaller picture with all of it: a half as wide and high, a quarter,
and so on. The drawing itself stays as large as it is. Gus Kit makes and writes a picture 64 rows at a time, so two dots very
far apart don't fill the memory.

## What Open takes

Open shows drawings, PNGs, and BMPs, each with a small picture of what is in it. A drawing's file has that picture near its
beginning, so a large one on a share shows at once. The list reads no more of it than that. A drawing's file without the
picture shows none, and neither does a PNG or a BMP of more than 32 MiB. Both open all the same.

- **A `.gus` file** opens as the drawing.
- **A PNG that Gus Kit saved before it had files of its own** opens as the whole drawing too, with its shapes and its view.
- **Any other PNG or BMP** opens as one thing on white paper, which can be moved like any other, with its middle in the view. It
  can be as large as a picture that Gus Kit exports.

The first save of a drawing that was opened from a picture goes to a `.gus` of the same name beside it. The picture stays as it was,
the title and the tab show the new name, and the status line says both: "Saved as “cat.gus”. “cat.png” stays as it was". When
there is a "cat.gus" already, the save asks, as below. Nothing is converted or deleted by itself.

Gus Kit looks at what is in a file and not at its name. A file from a newer Gus Kit says so, and one that is damaged says that. When
some of a damaged drawing can still be read, Gus Kit offers to open that as a new drawing without a file, and the damaged
file stays as it is.

## A file that is already there

Save, Save As, and Export ask before they write over a file that holds something else:

- **Keep Both**, the default, saves under the next free name ("cat 2.gus") and goes on with that name.
- **Replace** saves under the name. The old file goes to a folder "Gus Kit Versions" beside it first,
  with the date and time in its name: "cat (Dec 25, 7.32.10 PM).gus". If it cannot go there, the save stops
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

## A drawing nobody saved

While a drawing has unsaved changes, also ones that no pixel shows, a copy goes to "Gus Kit Versions" in the
home folder, at once and then at
most once a minute. Each drawing has one file there, named after its own file or "Unsaved drawing", with the
time of its first copy. It is a `.gus` file with all of the drawing. Going to another tab, a session that ends, Don't Save, and
closing the tab or the window each leave the last state there. An empty canvas
leaves nothing, but white slime or a white shape on it is a drawing. The copies are written on a thread of their own, and a
copy that fails is reported once in the status line.

A copy that you open and save is yours from then on: Gus Kit writes no more to it, and makes a new copy of the unsaved drawing.
In the file, an empty part `COPY` marks a copy that nobody saved over.

What was unsaved when Gus Kit ended is open again the next time, from these copies ([Many drawings in Gus
Kit](guskit-tabs.md#what-is-open-again)). Copies that an older Gus Kit left as PNGs open in the same way, and the next copy is a
`.gus` file.

**File > Open Version...** (Command Shift O) opens the picker in that folder. Gus Kit never removes a version.

The code is `guskit/files.rs` and `guskit/gus.rs` (the files), `guskit/file_io.rs` (when a save asks), `guskit/versions.rs` (names, and
the save that keeps the old drawing), `guskit/keeper.rs` (unsaved drawings), `guskit/asking.rs` (Export, and the questions), and
`guskit/glimpse.rs` (the small pictures).
