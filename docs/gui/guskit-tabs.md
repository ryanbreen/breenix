# Many drawings in Gus Kit

One window has any number of drawings, with a tab for each. Every one has its own place and zoom, steps of undo, selection,
file, and mark for unsaved work. The tools, sizes, colors, and textures are the window's: they stay as they are when another
drawing comes to the front.

## Tabs

| To | Do |
|---|---|
| Begin a drawing | Command T, Command N, or the plus after the last tab |
| Go to another one | A click on its tab, Control Tab and Control Shift Tab, or Command 1 to Command 8; Command 9 goes to the last |
| Put the tabs into another order | Drag one along the strip |
| Close one | Command W, or the cross in its tab |

New, New from Template, Open, Open Version, Join Session, and a click on another member's drawing in the sidebar
([Sharing a Gus Kit canvas](guskit-sharing.md)) each open a tab. A file that is open already comes to the front in place of
opening twice. An empty drawing on which nothing was ever done makes way for what is opened.

A dot in a tab says that something in it is not saved. Under the pointer the dot becomes the cross. A tab with another
member's drawing has that member's name after the drawing's. When there are more tabs than fit, they keep a width at which
they can be read, and the wheel over the strip, or going to another drawing, brings the others into view.

Something still in hand, such as a polygon or a text, becomes a part of the drawing that it was begun on when another one
comes to the front.

## Closing and quitting

Closing a drawing asks about unsaved work, and when others have the drawing open it names them, also when all is saved. The
window closes with the last tab.

Quitting asks once, about everything unsaved, with the names. **Save All** saves one after another, and asks for a name
where there is none, with the drawing in question in front and its name in the tab offered. Cancel there goes back to the
question, about those that are left. When something changed while the others were saved, as when somebody else drew in it,
Gus Kit asks once more before it quits. What was not saved is not lost: it is open again the next time.

When you close another member's drawing, or quit with it open, Gus Kit waits up to 0.2 seconds for the owner's answer to
what you drew last. Without that answer the work may not have arrived, so a copy of the drawing goes to "Gus Kit
Versions", and when you only closed the drawing, the status line says so.

## What is open again

Gus Kit opens what was open when it was last there, whether it was quit, killed, or lost with its computer: the same tabs in
the same order, the same one in front, and each at its place and zoom. The one in front comes first, and the others
load behind it. An unsaved drawing comes back from its copy in "Gus Kit Versions" ([Saving in Gus
Kit](guskit-saving.md#a-drawing-nobody-saved)), still unsaved, and after a crash as it was at most a minute earlier. Its steps of undo are
gone. When somebody opened that copy and saved over it since, it is another drawing, so it comes back as an unsaved one without a
file, called "boat (copy)" after "boat.png", and "boat.png" stays as it is. A file that cannot be opened, as from a share that does not answer, keeps its tab with the reason, and Gus Kit tries
again when it is chosen. Another member's drawing is that member's, so it is not opened again.

`~/.config/breenix/guskit-open` has the list. One Gus Kit of a user has it. A second one that runs at the same time begins
with an empty drawing, and what is open there is not on the list.

## How it works

`guskit/tabs.rs` has the drawings. What the one in front needs is in the `App` itself, where every tool finds it. The others
rest in their `Page`: they take in what other people send and do nothing else, so they draw nothing, animate nothing, and
play nothing. The pieces of canvas on the graphics card are those of the drawing in front alone, and are made anew when
another one comes there. `guskit/restore.rs` keeps the list, and `guskit/unsaved.rs` asks. The strip is the tab bar of
`libbui`, which the Terminal has too.

## Measured

In a running desktop on ARM64 in QEMU, with a window of 1148 by 639 at twice the pixels. A drawing here has 200 strokes of 30
points each. Before there were tabs, each drawing had a Gus Kit of its own.

| | A Gus Kit for each | Tabs |
|---|---|---|
| Memory of the programs with 1 drawing | 5.9 MB | 6.5 MB |
| The same with 10 | 56 MB | 8.5 MB |
| The same with 30 | | 13 MB |
| All that the computer has less of with 1, with the surfaces | 38 MB | 39 MB |
| The same with 10, and with 30 | 455 MB | 41 MB, 45 MB |
| From the key to the other drawing's frame, with 2 drawings, and with 30 | | 31 to 41 ms, 33 to 44 ms |
| Processor time with a drawing of lava in front | | 5% of one processor |
| The same with that drawing behind another | | 0.1% |
| Frames shown a second while two people draw in one drawing | 139 to 149 | 155 to 156 |
| The same with ten shared drawings open on both sides | | 157 |
| Processor time of Gus Kit while they do | 14% to 15% | 13% to 15% |
| The same where the drawing is behind another | | 0.4% |
