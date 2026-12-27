# Breenix window manager

## Window frames

A window's title is whatever its app last set, up to the kernel's 64 bytes. An app sets it with
`Ui::set_title` or `Window::set_title`, and the title bar and the app bar follow. A title is
centred on the window. A long one moves away from the controls, and is cut at a character, with
an ellipsis, only when it fills the bar. bwm remembers a closed window's place by the title the
window opened with, so a document's name in the title does not lose the place.

Close, Maximize, and Minimize light under the pointer, darken while they are held, and act when
they are released. A press dragged off a control is dropped, even if the pointer comes back.

Maximize, or a double-click on the title bar, asks the app for the size that fills the room
between the bars. The window moves when the app takes a size toward it, so an app that refuses
stays where it is, and a terminal may stop at a whole row. Maximize then becomes Restore. Dragging
a window at full size moves it and keeps its way back; resizing it by an edge gives it that size
for good. A display mode change fits a window at full size to the new screen. bwm's own windows,
the "not responding" question and the launch error, keep their size and have no Maximize.

The app bar has a button for each framed window. The buttons narrow as windows open, and at
their narrowest show a title's first letters.

## Closing a window

The close button, the close hotkey, and the launcher's hotkey when the launcher is open go
through `Closer::close`, which sends the window a `CloseRequested` event and no signal
(ruling DEV-658).

An app is stuck when it has left a close request unanswered for at least 5 seconds of UI
time. bwm reads that from the window protocol: `READ_META` gives each of the app's windows
its newest commit id and the last event serial the app has handled, and a change in
either, or a window opened or closed, means the app has answered. An app whose own
question is open still handles its events, so it is not stuck, however long the question
stays open.

Closing a stuck app again opens a bwm-owned window in front of it, which asks "NAME is not
responding" with Wait, the default, and Force Quit. Escape and the window's close button
also mean Wait. Force Quit alone sends a signal: SIGKILL, to the window's owner.
While the question is open bwm looks at the app twice a second and withdraws the question if
the app answers or its window goes; it looks once more when Force Quit is pressed, and
does not kill an app that has answered.

## Termination custody

bwm blocks SIGTERM before startup GPU work. Its handler only sets the
termination flag. The input/scene poll boundary unblocks TERM, skips the poll
if the flag is already set, and blocks TERM again before inspecting the flag.
A requested shutdown releases the compositor claim, returns the display, and
exits 0. A failure returning custody is reported and exits 1.

Hotkey launches use direct spawn while bwm keeps TERM blocked. Direct spawn
creates fresh signal state rather than inheriting bwm's blocked mask and
handler; the child starts with TERM unblocked and at default disposition.
The child takes bwm's environment and working directory, which are the logged-in
user's. The launcher and Files start programs the same way.
The recording host check in `tests/bwm_shutdown.rs` executes the hotkey and
spawn bodies for both architectures with the production signal state. It
checks delivery to the child while the parent's pending TERM stays blocked,
and that the child has the session's environment and home folder.
The suite's SIGKILL cleanup path is unchanged. ARM still needs a booted check
of this shutdown and launch behavior when ARM execution is released.

### Launch errors

A failed launch opens one bwm-owned BreenGL window. It identifies a missing executable, a fork failure, or another spawn error. A launch that has not presented a window within five seconds of UI time reports a timeout. Later errors replace its contents; closing the window dismisses it. Suite-mode point 34 can refuse one fork for a target caller.

## Dragging between windows

A drag that begins in one window can end in another. A small label with an icon, the item's name or "3 items",
and a plus when the drop will copy follows the pointer. The window under the pointer outlines the place that
will take the items. A window that hears a drag need not be in front, and a drop brings it there. Escape
cancels the drag, as does a release over a place that does not take it. Files drags to and from its own windows this way;
Option copies. The protocol is in [breengel.md, section 19.5](breengel.md#195-drags-between-windows-and-the-pointers-shape).

The pointer is an I-beam over text that a press puts the caret in, a hand over a link, and arrows over a divider
between columns, as the window under it asks.

## Moving a window, and checking frames

A pointer can report motion faster than a large window repaints. bwm takes the motions as they come, and publishes and repaints
the dragged window once per frame, at its newest place.
That repaint is one batch for the GPU, whatever windows, titles, and buttons it covers: each submission is a
round trip through the device, so sending each piece alone made a drag slower with every window open. Most batches are
one submission. libgfx splits one at 1,024 draws, before some changes to the glyph atlas, and when the device refuses it.

The login screen's bwm and the suites' desktops read each new client's first frame back from the screen and compare
it, which the boot milestones require. They wait while a window is moved or resized, or a drag's label shows. bwm in a
user's desktop session (`BREENIX_SESSION=desktop`) checks its own bare desktop as it starts, and does not check clients.

### Clipboard framing

BCLIP001 SET accepts payloads through 16 MiB inclusive. Larger payloads are
refused with E2BIG and leave the stored bytes unchanged. GET carries no payload.
The serial begins nonzero and advances on each successful SET; stored bytes do
not depend on the setting window's lifetime.

Where the Mac shares its clipboard ([shared-clipboard.md](shared-clipboard.md)), a copy made there advances the
serial too and drops the stored bytes. A GET then waits until the Mac has sent its text, or for a second,
after which it gets ETIMEDOUT and no payload. bwm does not store that text.
