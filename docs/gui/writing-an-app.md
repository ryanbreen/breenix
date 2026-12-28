# Writing a desktop app

A short guide to a Breenix desktop app: a window from `breengel`'s app runner, controls from
`libbui`, and an entry in the launcher. The Widget Gallery
(`userspace/programs/src/bgallery.rs` and `userspace/programs/src/bgallery/`) does each step
below and is the example to copy.

## The app and its window

An app is a value with four methods, and `breengel::app::run` does the rest. It opens the
window at the display's scale, waits for events, draws when something changed, publishes the
UI tree, and closes the window.

```rust
use breengel::app::{run, App, AppError, Ui, UiEvent};
use breengel::{tree::Tree, Handled, Surface, Theme};

impl App for MyApp {
    fn event(&mut self, event: &UiEvent<'_>, ui: &mut Ui) -> Handled { /* what changed? */ }
    fn draw(&mut self, fb: &mut Surface, theme: &Theme) { /* the whole window */ }
    fn tree(&self) -> Tree { /* what it shows */ }
    fn close(&mut self) -> bool { true } // optional
}

fn main() -> Result<(), AppError> {
    run("My App", (900, 640), &mut MyApp::new())
}
```

## Events

Return `Handled::Redraw` when an event changed what the window shows, and `Handled::NoChange`
when it did not, so an idle app does not draw. The events are:

- `Layout`: place everything for `ui.size()`. It comes before the first frame, after a resize,
  after the user chose another font or size, when the widths you measured are out of date, and
  after a frame was lost in the graphics, so that all of the window is drawn again;
- `Pointer`, `SecondaryPress`, and `Wheel`: the pointer, in the units you lay out in. `OtherButton` is the
  middle button, and the right one coming up. `ui.modifiers()` says which of Shift, Control, Option, and
  Command are held;
- `Key`: a key and the text it types. Typed text arrives here once;
- `Focus`: Tab or a press moved the keyboard to another stop of `ui.focus`;
- `Timer`, `Frame`, and `Poll`: what you asked for with `ui.timer`, `ui.set_animating`, and
  `ui.poll_every`. Animate only while something moves. `ui.poll_on` sends `Poll` as soon as a
  descriptor is ready: a socket, a terminal, or a child process by its `pidfd_open`. Poll at an
  interval only what has none of these, such as a file that another program changes. `Frame` stops while the window is minimized
  or nothing of it shows on the screen, and goes on when it shows again. An app that paces
  frames of its own asks `Window::hidden`.

`Ui` also holds `ui.capture`, for the control that a press belongs to, and has `set_title` and
`quit`. When the user asks to close the window, the runner calls `close`. Return false to keep
it open, for example to ask about unsaved work, and call `ui.quit()` once you are done. Do not
block in any of these methods: an app that leaves a close request unanswered for 5 seconds can
be forced to quit.

## Work that takes time

Read files, scan a folder, and wait for another program in a `breengel::job::Job`, which runs a
closure on a thread of its own while the window goes on answering:

```rust
self.scan = Some(Job::start("font-scan", move |worker| scan(&folder, worker))?);
```

The closure can report parts done with `worker.progress(done, total)`, and should stop when
`worker.cancelled()` is true. After each event, call `ui.poll_every` with `job::LOOK` while
the job is `running()`, and turn it off when it is not. On `Poll`, take the result with
`poll()`, which gives it once. After `cancel()`, or once the job is dropped, the result does not
arrive, even if the work was already done. Do not cancel a write that must finish.

## Laying out in logical units

Everything the runner gives you and takes from you is in logical units: positions, sizes, and
the tree's bounds. The drawing surface knows its scale (`ui_scale()`), and libbui's controls
and text calls multiply by it for you. Take sizes, colors, and type sizes from the theme
(for example `theme.control_height`, `theme.space.m`, and `theme.text.body`)
instead of writing numbers of your own, so your app matches the others.

Keep the part that lays out and draws in a file of its own that uses only `libbui` and
`libgfx`, as System Check does with `bcheck/view.rs`. `tools/gfx-refgen/gallery` can then draw
it on a host computer (`cargo run --bin apps-render`).

## Drawing text

`libbui::text` draws in the display font and size the user chose, as the controls do, and
the runner keeps that font current:

- `draw_in(surface, text, &rect, Align::Left, size, color, theme)` draws one line in a box,
  centered from top to bottom, and shortens it with "…" when it is too long;
- `fit(text, width, size, theme)` returns the shortened text, for a line you place yourself;
- `wrap(text, width, size, theme)` returns the lines of a paragraph, each
  `line_height_at(size, theme)` below the last.

Pass a size from `theme.text`. When a box must hold text, size it with `text::em(size)`, which
is that size scaled to the user's choice.

## Using a control

Each control in `libbui::widget` is a value you keep between frames: `Button`, `IconButton`, `Checkbox`,
`RadioGroup`, `Switch`, `Label`, `Slider`, `TextField`, `List`, `ScrollView`, `TabBar`, `MenuBar`,
`FilePicker`, `FileBrowser`, and `StatusLine`. Make it with its rectangle, then:

- pass pointer input with `update(&InputState)` (or `pointer` for the file browser) and read
  what it reports;
- pass keys with `key(&KeyInput)` while it has focus, and tell it with `set_focused`;
- draw it with `draw(surface, theme)`;
- ask `last_update_redraw()` (or `take_redraw()`) whether it needs drawing again.

Most controls also have `set_enabled(false)`, which stops them from reacting.

Buttons, check boxes, radio buttons, and switches act when the pointer is released over them, so a
press can be taken back by moving off. Give the button that Return presses `Kind::Default` and one
that loses something `Kind::Destructive`, and size a button with `preferred_width(theme)`. Use a
`Switch` for a setting that takes effect at once, and a `Checkbox` for one that waits for a button.

A `TextField` holds one line. Give it a `name`, and a `placeholder` if you like. `key` reports
`TextEvent::Changed` when the text changed and `TextEvent::Submitted` for Return. Keep passing it
the pointer while the button is down, so a drag can select past its side. Selecting, moving by words,
undo, and Command X, C, and V are the field's own work; the runner connects the desktop's
clipboard. Mark a wrong entry with `set_error(true)` and say why beside it. For a password add
`.secret()`: it shows dots, reports only its length in the UI tree, and wipes its text; read it
with `secret_bytes`.

A `List` takes its rows as `ListItem`s: a key, a name, and if you like an icon, a second line, or
a section heading. Change them with `set_items`; the selection stays on the row with the same
key. It reports `ListEvent::Selected(row)` when the selection moves and `ListEvent::Activated(row)`
for a double-click or Return, and it scrolls by the wheel (`scroll`), its bar, and the keys. Call
`set_time` before `key` so typing can jump to a name. Give it `empty_message` for when it has no
rows, and draw a row's content yourself with `draw_with` if a name and a second line are not
enough.

A `TabBar` owns its labels, which `set_label` changes, and shortens the ones that do not fit.
`.closable()` gives the tabs close buttons and `.with_add()` puts an add button after them. It
selects a tab itself and reports `TabEvent::Selected(i)`; `Close(i)` and `Add` are requests, which
you carry out with `remove_tab` and `add_tab`. Offer it each key before the rest of the window, so
Control Tab works everywhere, and pass it the wheel with `scroll_by`.

A `ScrollView` shows content larger than its rectangle. Tell it the size with
`set_content(width, height)`, where 0 does not scroll that way, lay your content out from (0, 0),
and draw it inside `draw_with`, each part where `place(part)` says it is. Give the view the pointer
first: when `update` returns true, a bar took it. `wheel` and `key` scroll, and `reveal(part)`
scrolls just enough to show a part, such as the control that takes the focus. After each event,
if `wake()` returns a delay, start a timer with it and call `tick` when it fires, so that a
press held on a bar goes on scrolling.

An `IconButton` shows a drawing you give it, with a name and a shortcut, and `set_selected` keeps
one lit, such as the tool in use. A `Tooltip` shows that name and shortcut once the pointer has
rested for half a second: pass it each pointer event with your buttons' `hint()`s, use its `wake`
and `tick` as above, call `hide` for a key or the wheel, and draw it last.

A `Popover` is a panel with an arrow, beside the control that opened it. Keep it while it is open
and give it the pointer and the keys first. When it reports `Closed`, for a press outside it or
Escape, drop it, and keep that event from your other controls. Draw it over your content, and then what
is in it, inside its `rect()`.

A `Form` is a page of settings: sections of labelled rows on cards. Describe it, and it lays itself
out, scrolls, moves the keyboard from row to row, and reports itself in the UI tree. A `Row` is a
value, a button, a switch, a check box, a field, a password field, a `Stepper`, a `Choice` (a
drop-down list), or a row you draw yourself, and a section can hold a list to select from in place
of rows. Each has a key:

```rust
form.set_sections(vec![
    Section::new("Desktop")
        .row(Row::choice("wallpaper", "Wallpaper", ["Dusk", "Dawn"], wallpaper))
        .row(Row::switch("login", "Open at login", at_login))
        .note("Changes show at once."),
]);
```

Call `set_sections` again whenever what it shows changes: a row whose key is still there keeps the
focus, the press, and the text typed in it. `update` and `key` return a `FormEvent` that names the
row, such as `Toggled("login", true)`. `step(forward)` moves the focus, and returns false past
either end, where your next control takes it. To ask for more than a line or two in a dialog, give
the form to `Dialog::with_form`, and read it when the dialog is answered. Preferences
(`userspace/programs/src/bprefs/view.rs`) uses both.

A `StatusLine` says how the last thing went. `show(StatusKind::Success, "Saved", now_ms)` has a check
mark and ends after five seconds, as a `Note` does. An `Error` stays until you show something else
or call `clear`, so the user cannot miss it. `set_rest` is what it says in between, such as a count
or a hint. Use its `wake` and `tick` as above.

## The pointer's shape

A `TextField` and a `SplitPane` ask for the I-beam and the resize arrows themselves, once you pass them the pointer. For a
part you draw, call `libbui::pointer::want(Shape::Hand)` (or `Text`, or `ResizeColumns`) while you handle a `Pointer` event over it.
With no request the pointer is the arrow.

## Dragging

`libbui::drag::Drag` turns a press into a drag inside your window; the gallery's Drag and drop page is an example. To let the
drag end in another window, call `breengel::drag::start` when it has `Started`, and drop your own `Drag` if that
succeeds. The windows that take such a drag get window events that `app::run` does not pass on yet, so an app that takes
one runs its own loop, as Files does (`userspace/programs/src/bfiles.rs`). [breengel.md, section
19.5](breengel.md#195-drags-between-windows-and-the-pointers-shape) says what to answer.

## Menus and shortcuts

Shortcuts are written by the letter, `Shortcut::cmd(b'q')` or `Shortcut::cmd_shift(b'g')`, and match Command or
Control with `shortcut.matches(&key)`. Give each `MenuItem` its shortcut, and let the bar find
the item for a key with `menu_bar.match_key(&key)`. Check `shortcut::types_text(&key)` before
typing a key's text, so Command or Control chords stay shortcuts. The runner answers Command
W and Command Q itself, by asking `close`; an app that uses them for something else, as Terminal
does, returns false from `close_keys`.

## The UI tree

`tree` returns a root node for the window and one node for each control you can see, with its
role, name, state, and bounds. Tests read the window through it. Controls give their own nodes through the
`Widget` trait (`tree_node` and `tree_nodes`). Keep the tree small: it travels in one 64 KiB
page.

## Adding the launcher entry

1. Add a `[[bin]]` for the program in `userspace/programs/Cargo.toml`.
2. Add its name to `STD_BINARIES` in `userspace/programs/build.sh`.
3. Add a line to `userspace/programs/share/applications/catalog`: the name, a short
   description, `gui`, and the program's path, separated by tabs.
4. Add the matching row to the launch check in
   `userspace/programs/src/guiapps_suite/desktop.rs`.

`tests/blauncher_catalog.rs` and `tests/gui_apps_wiring.rs` check that these agree.

## Adding a gallery page

A new shared control gets a page in the Widget Gallery:

1. Write `userspace/programs/src/bgallery/pages/<name>.rs` with a `Page` type that has
   `new()` and implements `page::Page`. Lay out a "States" section with one captioned copy
   of the control in each state, set through the control's own calls, and a "Try it" section
   with a live copy that reports what it last did.
2. Add `<name>` to the list in `userspace/programs/src/bgallery/pages/mod.rs`.

Pages draw only through libbui, so `tools/gfx-refgen/gallery` can draw them on a host
computer: `cargo run -- <folder> "<page name>"` writes the page as PNG files at scales 1 and
2, and `cargo test` checks that each page draws and publishes its controls inside the window.
