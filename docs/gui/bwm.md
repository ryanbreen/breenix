# Breenix window manager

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

### Clipboard framing

BCLIP001 SET accepts payloads through 16 MiB inclusive. Larger payloads are
refused with E2BIG and leave the stored bytes unchanged. GET carries no payload.
The serial begins nonzero and advances on each successful SET; stored bytes do
not depend on the setting window's lifetime.
