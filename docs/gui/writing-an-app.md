# Writing a desktop app

A short guide to a Breenix desktop app: a window from `breengel`, controls from `libbui`, and
an entry in the launcher. The Widget Gallery (`userspace/programs/src/bgallery.rs` and
`userspace/programs/src/bgallery/`) does each step below and is the example to copy.

## Opening a window

Ask the display for its scale (1, or 2 on a high-density display), then open the window in
device pixels: your logical size times the scale.

```rust
let scale = libbreenix::gpu::current_mode().map(|m| m.scale).unwrap_or(1).clamp(1, 2);
let mut win = breengel::Window::new(b"My App", 900 * scale, 640 * scale)?;
```

The window can be resized by the user, so read `win.width()` and `win.height()` rather than
keeping your own copy of the size.

## The event loop

`win.wait_dispatch(timeout, |delivered| ...)` sleeps until something happens and then calls
your closure once for each event. Return `Handled::Redraw` when the event changed what the
window shows, and `Handled::NoChange` when it did not. After the call:

- if anything changed, draw: `win.acquire(..)`, draw into `win.surface()`, `win.set_tree(..)`,
  and `win.present()`;
- if events arrived but the window looks the same, call `win.commit_no_change()` so the
  desktop knows you handled them;
- on `ResizeRequested`, call `win.apply_resize(w, h)` and lay out again at the new size;
- on `FontChanged`, lay out again: the user chose another font or size, and the widths you
  measured are out of date;
- on `CloseRequested`, exit, or ask first when work is unsaved. Either way, keep handling events: when a
  request stays unanswered for 5 seconds, the next close offers to force the app to quit.

Draw only after an event changed something, not on a timer.

## Laying out in logical units

Work in logical units: positions, sizes, and the theme's spacing. Pointer events
arrive in device pixels, so divide `x` and `y` by the scale before handing them to a control.
The drawing surface knows its scale (`ui_scale()`), and libbui's controls and text calls
multiply by it for you. Take sizes, colors, and type sizes from `libbui::Theme::active()`
(for example `theme.control_height`, `theme.space.m`, and `theme.text.body`)
instead of writing numbers of your own, so your app matches the others.

## Drawing text

`libbui::text` draws in the display font and size the user chose, as the controls do, and
`breengel` keeps that font current:

- `draw_in(surface, text, &rect, Align::Left, size, color, theme)` draws one line in a box,
  centered from top to bottom, and shortens it with "…" when it is too long;
- `fit(text, width, size, theme)` returns the shortened text, for a line you place yourself;
- `wrap(text, width, size, theme)` returns the lines of a paragraph, each
  `line_height_at(size, theme)` below the last.

Pass a size from `theme.text`. When a box must hold text, size it with `text::em(size)`, which
is that size scaled to the user's choice.

## Using a control

Each control in `libbui::widget` is a value you keep between frames: `Button`, `Checkbox`,
`RadioGroup`, `Switch`, `Label`, `Slider`, `TextField`, `List`, `ScrollBar`, `TabBar`, `MenuBar`, `FilePicker`, and
`FileBrowser`. Make it with its rectangle, then:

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

A `List` takes its rows as `ListItem`s: a key, a name, and if you like an icon, a second line, or
a section heading. Change them with `set_items`; the selection stays on the row with the same
key. It reports `ListEvent::Selected(row)` when the selection moves and `ListEvent::Activated(row)`
for a double-click or Return, and it scrolls by the wheel (`scroll`), its bar, and the keys. Call
`set_time` before `key` so typing can jump to a name. Give it `empty_message` for when it has no
rows, and draw a row's content yourself with `draw_with` if a name and a second line are not
enough.

## Menus and shortcuts

Turn a key press into libbui's form with `delivered.event.key_input()`. Shortcuts are written
by the letter, `Shortcut::cmd(b'q')` or `Shortcut::cmd_shift(b'g')`, and match Command or
Control with `shortcut.matches(&key)`. Give each `MenuItem` its shortcut, and let the bar find
the item for a key with `menu_bar.match_key(&key)`. Typed text comes in the key press and
again in a `Text` event: take it from one of them only. Check `shortcut::types_text(&key)`
before typing a key's text, so Command or Control chords stay shortcuts.

## The UI tree

Each frame, publish a `libbui::tree::Tree` with `win.set_tree(..)`: a root node for the window
and one node for each control, with its role, name, state, and bounds in device pixels. Tests
read the window through it. Controls give their own nodes through the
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
