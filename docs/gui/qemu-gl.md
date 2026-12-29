# The GL QEMU for ARM64 boots on a Mac

ARM64 Breenix boots on a Mac reach a host GPU through `virtio-gpu-gl-pci`, which Homebrew's QEMU
does not have: it has no VirGL, and its Cocoa display has no GL scanout. `scripts/build-qemu-gl.sh`
builds a second QEMU for this and installs it beside Homebrew's, which it leaves alone.

## The stack

The script builds UTM's matched host stack, pinned at UTM's dependency manifest (UTM commit
`4d73aaf0`): QEMU 10.0.12-utm with UTM's patch set, WebKit's ANGLE built for its Metal and OpenGL
backends, UTM's libepoxy and virglrenderer forks, and the SPICE server. UTM builds QEMU as a
library for its app; the script builds the same patched source as a command-line
`qemu-system-aarch64` with HVF, Cocoa, OpenGL, VirGL, SPICE, and since b11 the CoreAudio backend that a
machine's sound plays through ([sound.md](../devices/sound.md)). Every source is pinned by commit
or SHA-256 in the script, and the bundle's `PINS` file lists them.

QEMU itself comes from the private [breenix-qemu repository](https://github.com/ryanbreen/breenix-qemu),
at the full `QEMU_COMMIT` in the recipe. It contains the UTM release and patch set, renderer
attestation, renderer worker, ANGLE blob cache, Command key routing, since b12 fences that
Metal reports and submissions that share a command buffer, and since b13 the
[shared clipboard](shared-clipboard.md) and a window that is called just what `-name` says, since b14 a
display that is always on Metal, and since b15 a window without GL that keeps a replaced surface until macOS
has read it. Authenticated GitHub git
access is required to build it. QEMU's `COPYING`, `COPYING.LIB`, `LICENSE` and per-file GPL-2.0-or-later and
LGPL-2.1-or-later notices stay in that repository; Breenix carries the fetching recipe.

- **Install:** `scripts/build-qemu-gl.sh` (about 9 minutes from clean with
  4 jobs; ANGLE is about half of it). It installs `QEMU-GL.app` under
  `~/Library/Caches/breenix/qemu-gl/<pin>/`, ad-hoc signed with the hypervisor entitlement, with
  App Nap off. `--print-path` prints the executable, or says what installs it. Builds share one build
  tree under `/tmp`, so a second build waits on a lock until the first finishes.
- **Self-contained:** the bundle loads nothing from Homebrew. The Homebrew libraries the build
  links (and every Homebrew library they load) are copied in, and `PINS` records each formula's
  version, so upgrading Homebrew changes a bundle only when it is rebuilt.
- **Python modules:** virglrenderer and SPICE generate code with yaml, six, and pyparsing. The script
  fetches their pinned sources, so the build works with any Homebrew `python3`; none is bundled.
- **Licences:** `Contents/Resources/licenses/` holds the licence texts of every component (QEMU,
  libfdt, ANGLE, libepoxy, virglrenderer, the SPICE server and protocol, and each bundled
  Homebrew formula) and a copy of `PINS`, which names the exact sources.
- **Warnings:** ANGLE builds with WebKit's warnings-as-errors. Its known-warning list is
  WebKit's plus the two diagnostics this Xcode's clang adds for the pinned sources; any other
  warning fails the build.
- **Backend:** since b14, QEMU asks ANGLE for Metal by name, whatever `ANGLE_DEFAULT_PLATFORM` says, and does not
  start without it. Up to b13, ANGLE picked its OpenGL backend unless that variable said `metal`. There, EGL
  contexts of two threads share one CGL context, which only one thread may use at a time, and QEMU has two that
  draw: a QEMU started by hand without the variable crashed in Apple's driver, mostly in its first seconds.
  The launchers still set the variable, for an older QEMU that `BREENIX_QEMU_GL_BINARY` names.
- **Not built:** Venus and Neptune (Vulkan and Direct3D) in virglrenderer, which VirGL does not
  use. Libraries with no graphics code (glib, pixman, libslirp, OpenSSL, libjpeg, Opus, libpng)
  come from Homebrew.

## Booting with it

`scripts/boot-interactive.sh --gpu-gl` boots on the GL QEMU and adds `-device virtio-gpu-gl-pci`
beside the usual `virtio-gpu-device`. One binary serves both frontends:

- the window: `-display cocoa,gl=es`, UTM's QEMU drawing GL scanouts through ANGLE on Metal. The
  bundle is HiDPI: one guest pixel per device pixel, so a 2560×1600 guest fills a 1280×800-point
  window at full resolution and a 1280×800 guest shows at half that size (View → Zoom To Fit
  enlarges it);
- no window (`--no-display`): `-display none` with SPICE GL on a local socket, no client attached.

## The window's keys

While the QEMU window has the keyboard, the guest gets every key, including each Command chord (as
the Super modifier), whether the pointer is inside the window or not. These stay with the Mac:

- the chords macOS takes before any application sees them, such as Command-Tab and Command-Space;
- Control-Command-F, which enters and leaves full screen. It is the only shortcut in QEMU's menus;
- Control-Option-G and Control-Option-1 to 9, QEMU's own pointer release and console switch.

Quit, Hide, and Minimize are menu items with no key, so Command-Q in the guest cannot cut its power.
Up to bundle b7, Command chords reached the guest only with the pointer inside the window; outside
it, Command-Q opened QEMU's quit question and most other chords were dropped.

The fork's `tests/breenix/test_cocoa_command_keys.py` checks this on a built bundle, named by
`QEMU_GL_BINARY`. It sends the events inside its own QEMU process, off screen, and needs no
Accessibility permission.

## How a frame reaches the window

A thread of its own in the fork's Cocoa display hands each frame to the window, so the thread that
answers events never waits for the display:

- at most one frame is pending. A newer frame replaces one that was not shown yet, and the last one is
  always shown;
- a frame is handed over as soon as the guest flushes it, with at most two on their way to the glass at
  60 Hz and three at 120 Hz;
- the guest can be one frame ahead of the display. The fence of a present that would put it further
  ahead completes once the display has caught up, so the compositor runs at the pace the display takes,
  and its other scanout is free to draw into. No present is held for more than about 100 ms, so a covered
  or hidden window, or one that shows QEMU's own console, doesn't stop the guest.

Up to bundle b8, the window's main thread waited for the display once every 16 ms. A 60 Hz display
takes a frame every 16.7 ms, so with an app that draws all the time (Bounce) the waits piled up, and
events were answered seconds late: the beach ball. A 120 Hz display hid it.

The fork's `tests/breenix/test_cocoa_frames.py` checks this on a built bundle, named by
`QEMU_GL_BINARY`, off screen and with no guest software.

## Host renderer attestation

The run records host renderer evidence. The pinned fork's renderer attestation makes QEMU's VirGL glue write
`host-renderer.json` beside the serial log: the GL vendor,
renderer and version of the context that executes the guest's commands, read in the QEMU process
after each renderer context is created and after its first `SUBMIT_3D`.

After the VM stops, `scripts/check-host-renderer.py` judges the file, and a refused run fails the
boot. It refuses a missing or empty file, a record whose event or context id is malformed, a
`first-submit-3d` with no `context-create` of its context before it, a file with no
`first-submit-3d` at all (the guest created a context but submitted nothing), a software renderer
(llvmpipe, softpipe, lavapipe, SwiftShader, anything "Software"), any renderer other than the
Apple GPU through ANGLE's Metal backend, and a guest capset renderer string (printed as
`VIRGL_CAPSET_RENDERER=`) that the host's does not contain. A boot whose guest never creates a
VirGL context has no attestation and is refused.

Up to b13, a planted copy of the bundle, whose ANGLE rendered on Apple's software OpenGL renderer, was the
check's negative control. It needed ANGLE's OpenGL backend, so b14 cannot run it.
`tests/qemu_gl_test.py` gives the check records of software renderers instead.
