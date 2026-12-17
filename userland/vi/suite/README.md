Capture with bcapture --linux and the btest PTY driver. VIMINIT selects
Vim's multi-level undo for the reference. The command prompt provides a
stable cursor position after each edit.

The signal cases use the same capture steps and image as edit. They are
manual because the reference leaves the PTY raw on signal death. Retain
its screen, during settings, stderr and signal status, and require after
to match before as the terminal contract requires. No job monitor resets
the terminal for the child.

For the full-disk case, mount the static editor and driver read-only in
the reference container and run tests/full-disk.sh with a fresh one-page
tmpfs. From the userland directory after the Linux builds, for example

```sh
bin="$PWD/target/aarch64-unknown-linux-musl/debug"
nice -n 15 docker run --rm --network none --read-only --tmpfs /work:size=4096 \
  -v "$bin/vi:/editor:ro" -v "$bin/examples/bcapture-pty:/pty:ro" \
  -v "$PWD/vi/tests/full-disk.sh:/case:ro" breenix-bcapture-linux /bin/sh /case
```

See [the stage 3 reference notes](../POSIX.md) for the manual screens
and the board's option counts. Run `sh userland/vi/tests/recovery.sh`
from the checkout root after building the native ex binary.
