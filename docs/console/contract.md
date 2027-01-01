# The screen console contract

This is the contract of the `console` effort (`docs/efforts/path.json`): the boot logo, the text console and
its eight virtual terminals on the firmware or boot framebuffer of each target, or, where the GPU core owns the
display, on the kernel's scanout target the core shows (ruling F25). Lanes build to it, and the
`console` suite (`docs/suites/console.json`) measures it. A lane that needs a decision this document does not
make records it here in the same pull request as its code.

**Sources.** The contract is written from published specifications and documentation only: the UEFI Graphics
Output Protocol, the Intel SDM (PAT), the virtio specification (GPU 2D, input), POSIX.1-2024 (terminals),
`console_ioctl(2)`, `vcs(4)`, `chvt(1)`, `keymaps(5)`, and the device numbers in the published `devices.txt`.
Request numbers come from [ioctl_list(2) in Debian buster](https://manpages.debian.org/buster/manpages-dev/ioctl_list.2.en.html). Layouts follow `ioctl_console(2)` and
`ioctl_tty(2)`. Section 9 defines the keyboard contract. Where those documents are silent, this contract chooses
and says so; it does not claim to behave as another system does. Lanes do not read Linux, BSD or vendor
source, and they do not open `kernel/src/drivers/usb/` (#1743). The legacy VMware
implementation formerly at `kernel/src/drivers/vmware/svga3.rs` (#1770) is deleted
on this branch; its history remains excluded as a clean-room implementation source.

**Lanes named here:** V1 console core, V2a logo art, V2b splash, V3 emulation, V4 virtual terminals (kernel),
V4u virtual terminals (userspace), V5 input core and keys, V6 host keys, V7 ARM64 USB keyboard. A lane named
beside a rule owns its implementation.

---

## 1. The virtual terminal model

### 1.1 Terminals and devices

There are eight virtual terminals, `tty1` to `tty8` (`VT_COUNT = 8`). Each is a terminal device
with its own line discipline, termios, session, foreground process group, blocked-reader wait queue, screen
grid, cursor, attributes, scrollback, keyboard mode, pending accent and Caps Lock, KD mode and VT mode (section 4).

| Node | Device number (major, minor) | What it is |
|---|---|---|
| `/dev/tty0` | 4, 0 | The foreground terminal at the time of each operation: writes, reads and ioctls go to whichever VT is in the foreground then. Root's at 0600 |
| `/dev/tty1` .. `/dev/tty8` | 4, 1 .. 4, 8 | Six login terminals and two spares |
| `/dev/console` | 5, 1 | tty1: the same device as `/dev/tty1` |
| `/dev/tty` | 5, 0 | The caller's controlling terminal: a VT, tty1 through `/dev/console`, or a pseudo-terminal; ENXIO without one |
| `/dev/vcs`, `/dev/vcsa` | 7, 0 and 7, 128 | The foreground VT's screen, resolved at each `read` (section 3) |
| `/dev/vcs1` .. `/dev/vcs8` | 7, 1 .. 7, 8 | VT *n*'s screen text |
| `/dev/vcsa1` .. `/dev/vcsa8` | 7, 129 .. 7, 136 | VT *n*'s screen text with attributes |

`/dev/tty` already resolves the controlling terminal through `syscall/fs.rs::handle_devfs_open` and
`tty/ctty.rs`. V4 extends that resolution from `TtyId::Console` to a numbered VT (`TtyId::Vt(n)`), keeps its
pseudo-terminal and ENXIO behaviour, and moves the console-specific job-control branches to apply to each VT.

The terminal nodes keep the owner and mode `/dev/console` has today. The `vcs` nodes are owned by root with
mode 0600.

tty1 through tty6 are present from boot. tty7 and tty8 have names but no getty. First open of
the numbered terminal allocates its line discipline, screen buffers and history in process context.
Screen reads and switch requests leave allocation unchanged. See `VT_DISALLOCATE` in section 4.1.

**Terminal I/O** follows `termios(3)` and `ioctl_tty(2)`. Breenix `TCGETS` and `TCSETS` use four
32-bit flag words (input, output, control, local), a discipline byte and 19 control bytes
(`VTIME` at index 5 and `VMIN` at 6). Getty resets TIME to 0 and MIN to 1.
A canonical read stops at one line, including during a paste. The 4,096-byte line limit
includes the delimiter. At capacity the discipline still processes editing and signal keys.
With `ICANON` clear, the same rule applies to a VT and a pseudo-terminal slave. MIN = TIME = 0
poll immediately. MIN alone waits for that many bytes or a full request. TIME alone limits the
wait for the first byte. With both set, the timer starts on the first byte and restarts on each
new arrival. TIME is in tenths of a second. `OPOST` enables `ONLCR` newline expansion. With `TOSTOP`,
background writes to the controlling terminal follow the SIGTTOU job-control rules.

A read takes its bytes from the queue in one step, then copies them to user memory with no terminal
lock held. An address range outside user space fails with EFAULT, and on a pseudo-terminal it leaves
the queue intact. A later fault loses the bytes past it. A pseudo-terminal read then returns the copied
prefix, or EFAULT if that is empty. The pseudo-terminal `TCXONC` priority queue sends START and STOP best effort.

### 1.2 tty1 is the console

- tty1 is the device that is `/dev/console` today (TTY 0 in `tty/driver.rs`). It has two sinks, serial and
  the screen, and two sources, serial and the keyboard. tty2 to tty8 have the screen and the keyboard only.
- **Serial input goes to tty1** whichever VT is in the foreground. **Keyboard input goes to the foreground
  VT.**
- tty1's output goes to serial regardless of which VT is in the foreground, and into tty1's grid. Output of
  tty2 to tty8 does not go to serial.
- The `shell`, `console` and `default` boot modes and C4's getty keep using this device.
- `/dev/console-serial` (root, write-only, 0200) sends bytes to the console's serial line as tty1's output goes
  there (LF as CR LF), and not to the screen or the kernel log. ARM64's `/usr/libexec/breenix/heartbeat` writes its
  `[heartbeat]` and `[net-rx-counters]` lines there, and init writes the sshd readiness and desktop
  receipts there, so serial readers keep them and a held console does not show them (ruling DEV-235).

**Console redirection (DEV-442 D5).** `TIOCCONS(2const)` describes redirecting writes to
`/dev/console` and `/dev/tty0`. Breenix redirects their screen output and keeps the
boot harness's serial copy. Effective UID 0 supplies the privilege for installing or resetting
the route. A numbered terminal receives the output directly. Either side of a pseudo-terminal
selects its slave. A second route fails with EBUSY. Issuing the request on either console alias
resets the route. It ends on last close of the installing open file description. Direct writes
to numbered terminals, `/dev/tty` and the kernel's initial tty1 standard streams stay private.
The initial streams count as open tty1 descriptors for `VT_GETSTATE` and `VT_OPENQRY`.
`TIOCCONS` on those streams returns ENOTTY. Serial gets each attempted write before
the screen or PTY can block. The target determines the write result, including a short
count, EAGAIN on a nonblocking write, or interruption. A caller retrying a suffix
sends that suffix to serial again. While tty1 is stopped, x86 queues the routed copy separately
for the COM1 transmitter. Backspace and DEL each produce BS, Space, BS. The routed FIFO
holds 4,096 wire bytes, with room reserved for a whole unit of up to 128 input bytes and its
line prefix before insertion. Getty binds its session to the
numbered terminal so a shell inherits that terminal directly. A revoked target or hung-up
PTY falls back to normal output. Reset or last close releases the reservation. This request leaves reads,
settings and the kernel-message destination alone.

### 1.3 The kernel log on the screen

The message terminal defaults to tty1. Root can select another allocated VT or follow the
foreground using `TIOCLINUX` (section 4.1). The console level (`syslog(2)`, initially INFO
and above) and DEV-235 apply at that destination. While a session other than init's owns it,
even warnings and errors stay off that screen. Serial retains the records independently.
Panic output goes to the foreground regardless of either setting or session ownership.
Screen records select the main screen, use the default pen and full-screen
scrolling, and discard control bytes other than LF (which starts a new line). TTY parser state and drawing
modes are preserved; an active alternate screen is left so warnings remain visible. Records written while
another VT is in the foreground go into the selected terminal's grid and scrollback and are not drawn over the foreground VT. While the splash is up, records go into tty1's grid, so
Shift+PageUp after the hand-over shows the boot log.

**Diagnostic records are not drawn on the screen**, on ARM64 or x86-64: census and trace lines the kernel
writes for gates and debugging (`diag_println!`: the `[syscall] exit` trace, the `TTBR0_ASID_CENSUS`
census, the `PT_ROOT_CUSTODY` and `TOMBSTONE_CENSUS` censuses, the process-creation and `[spawn]` traces). They are DEBUG records: serial and the kernel log
(`/proc/kmsg`) keep them, and the INFO-and-above rule above keeps them off tty1. On x86-64 only `log`
records reach the screen; serial lines do not.

Process lifecycle paths (fork, exec, exit) write no per-process record to the UART at the default log
level (F4, `docs/plans/speed-gap-plan-20261130.md` M4). On ARM64 the `[syscall] exit` trace goes to the
kernel log only, and to serial as well when the log level is DEBUG; it is in `/proc/kmsg` by the time a
reader opens it. An exit's `TTBR0_ASID_CENSUS` line is written to serial, with the counters' values at that
time, ahead of the next record any writer puts on the UART, or by the idle loop if none comes; exits in
between share it. Fork's phase breadcrumbs are written only at the DEBUG level, and only when the UART is
free. A process killed by a signal writes one `[signal] Process N ... terminated by signal` line; the
other threads its death or `exit_group` kills write none. claim-lint:ok: the `serial_lifecycle_` cases in
tests/fixtures/serial_line_cases.rs and tests/lifecycle_records_test.py check these.

### 1.4 Terminals in the background

A VT that is not in the foreground is a terminal like any other; only its screen is not shown.

- Its processes keep running and are scheduled as before.
- Writes to it complete as they would in the foreground: the output goes into its grid and scrollback and is
  on screen when the VT returns. Visibility does not make a write block or fail.
- A read on it waits for input as on any terminal. Keyboard input reaches it only while it is in the
  foreground; a blocked read stays blocked across switches and completes when input arrives.
- Switching sends no signal to any process (no `SIGTTOU`, `SIGTTIN`, `SIGSTOP`, `SIGCONT` or `SIGWINCH`), and
  leaves each VT's session and foreground process group unchanged. Job control on each VT is unchanged by
  visibility: a VT's foreground group is the one its session set, whoever reads it, and a read by another
  group of that session gets `SIGTTIN`, or EIO where POSIX says so (`vt-devices/job-control-read`).
- The suite cases `vt-devices/background-*` and `vt-devices/switch-sends-no-signal` measure these points (V4).

### 1.5 Sizes, fonts, and screen modes

The display starts with Breenix's console font at the size in section 2. Each terminal retains its
own font and Unicode map. The VTs share the cell dimensions chosen by the last font load
or reset. When another VT has different glyph dimensions, its glyphs scale to the shared
cells. The panel keeps the display's built-in font metrics.

The five KD numbers come from [ioctl_list(2)](https://manpages.debian.org/buster/manpages-dev/ioctl_list.2.en.html).
The structures, glyph limits, and pair fields come from [ioctl_kd(2)](https://man7.org/linux/man-pages/man2/ioctl_kd.2.html).
On both Breenix targets, fields are native-endian, and pointers are 64 bits, aligned to eight bytes.

| Request | Number | Argument and result |
|---|---|---|
| `GIO_FONTX` | 0x4B6B | `consolefontdesc` with capacity in characters. Returns the count, height, and 32 bytes per slot. Breenix reports a count and height of 0 for its own font. |
| `PIO_FONTX` | 0x4B6C | `consolefontdesc` with 256 or 512 characters and height 1 through 32. Loads the font, clears the explicit map, and resizes the grid. |
| `GIO_UNIMAP` | 0x4B66 | `unimapdesc` with capacity in pairs. Returns the count and pairs in Unicode order. |
| `PIO_UNIMAP` | 0x4B67 | `unimapdesc` replaces the explicit map. Duplicate Unicode keys and positions outside the font fail with EINVAL. |
| `PIO_UNIMAPCLR` | 0x4B68 | `unimapinit` clears the map. Breenix uses a sorted table and ignores the three hash hints. |
| `VT_FONTRESET` | 0x56B1 | Breenix request following `VT_SCROLLVIEW`. No argument. Restores Breenix's font, clears the map, and applies section 2 to the current display. |

- `consolefontdesc` contains `charcount` and `charheight` (u16 each), four padding bytes, and
  `chardata` (pointer). Each glyph is 8 pixels wide, with one byte per row in a 32-byte slot.
  Breenix draws the high bit on the left and reserves the two cursor rows below the glyph.
- `unimapdesc` contains `entry_ct` (u16), six padding bytes, and `entries` (pointer to
  `unipair` records of `unicode` and `fontpos`, both u16). `unimapinit` contains
  `advised_hashsize`, `advised_hashstep`, and `advised_hashlevel` (u16 each).
  Unmapped characters use their own position, falling back to `?` when unavailable.
  With Breenix's font, positions 0 through 511 name characters by code point.
- Breenix returns ENOMEM with the required count and no partial payload for short reads,
  EFAULT for inaccessible memory, and EINVAL for invalid font dimensions. Following
  `ioctl_console(2)`, changes require root or the descriptor's VT as the caller's controlling
  terminal. Only root may change the shared layout. On their own VT, other callers
  may update Unicode maps and load or reset a font only if the resulting shared
  font selection is unchanged. Permission failures return EPERM. Reading requires
  only a VT descriptor.
- Breenix GPU `SET_MODE` (existing operation 11) takes the `index` from `MODES` and
  three reserved words set to 0 (four u32 fields). Only root can change the text mode while the kernel
  console owns the display. An unlisted index fails with EINVAL. The graphics owner's
  existing mode operation is unchanged. A mode change recalculates the built-in font's size or
  retains the loaded cell size.

Breenix prepares screens, any extra history columns for allocated terminals, and new renderer
storage before committing the layout under the console lock. tty1 uses its static screens and
history whenever they fit. A concurrent first open of a spare can return EBUSY. On allocation
failure, the old font, map, and geometry remain. Concurrent writers can receive EBUSY.
Both screens retain overlapping columns and rows, keeping the cursor visible. Main-screen
lines displaced above the top enter history. New cells are blank.

Each history ring keeps its original row stride across resizes. A wider grid reserves a
second strip for columns beyond that stride through `MAX_COLS`. Returning to the original
width or narrower releases the strip after unlock. Narrowing clips the valid length of
each row. The renderer fills the rest with blanks, so widening cannot reveal clipped text.
Commit appends displaced main-screen rows once and leaves existing history cells in place,
including output written during preparation. It skips terminals without a matching plan slot.

Following `ioctl_tty(2)`, `TIOCGWINSZ` returns the grid in `ws_row` and `ws_col`, with
`ws_xpixel` and `ws_ypixel` equal to the grid dimensions in pixels. A row or column
change sends `SIGWINCH` to each affected VT's foreground process group after publication.
`TIOCSWINSZ` accepts the current size and returns EINVAL for a different size.

`VT_RESIZE` (0x5609) and `VT_RESIZEX` (0x560A) (K60) set a smaller grid inside the display, at the
current font, for each VT. Following `ioctl_vt(2)`, they do not change the video mode, and a field of
0 leaves that size as it is. `struct vt_sizes` is `v_rows`, `v_cols`, and `v_scrollsize` (u16 each, 6 bytes);
Breenix ignores `v_scrollsize`. `struct vt_consize` is `v_rows`, `v_cols`, `v_vlin`, `v_clin`, `v_vcol`, and
`v_ccol` (u16 each, 12 bytes). For each axis, a character size (`v_ccol`, `v_clin`) other than the
current cell fails with EINVAL, because only a mode change could give another cell. A pixel size
(`v_vcol`, `v_vlin`) without a count gives the count `pixels / cell`, and with a count must give that
same count (EINVAL otherwise, since `ioctl_vt(2)` requires the fields to agree). A count of 0 after that, or one
larger than section 2's grid for the display and font, fails with EINVAL. Only root may resize
(EPERM). The grid change goes through the layout transaction above, so it sends `SIGWINCH` and
`TIOCGWINSZ` reports it. The display area outside the smaller grid is drawn in colour 0. Asking for
section 2's own grid removes the limit, and so do a mode change and root's `PIO_FONTX` or `VT_FONTRESET`,
which select the shared font and re-size the grid. A font load that changes only one VT's face keeps the limit.

### 1.6 Scrollback

- 1,000 lines per VT, retaining output from the first output, including interrupt-generated echo.
  tty1 uses static storage because its boot output begins before the heap exists. The others reserve
  their history when their screens are initialized, before keyboard input can reach them; allocation
  runs in thread context. If allocation fails, the VT runs without scrollback and the kernel
  logs `[console] ttyN scrollback unavailable` once.
- Once tty2 to tty6 have their screens and scrollback, the kernel logs what they took from the heap,
  measured, beside the size they add up to, and the heap's high-water mark (plan Q10): `[console]
  terminals: tty2 to tty6 took <n> KiB of the kernel heap, measured (calculated: ...); heap high-water <n>
  KiB of <heap size> KiB`. `/proc/meminfo`'s `KernelHeapPeak` gives the high-water mark at any later time.
- Lines enter the scrollback when they scroll off the top of the main screen: full-screen scrolling, or a
  scroll region whose top is the screen's first row. Erasing the screen does not move lines into it.
- **Shift+PageUp** and **Shift+PageDown** move the foreground VT's view back and forward by half a screen
  (`rows / 2`, rounded down): the `Scroll_Backward` and `Scroll_Forward` actions `keymaps(5)` names.
  `VT_SCROLLVIEW` (section 4.1) moves any VT's view by a number of lines, for programs and the suite.
- New output does not move a scrolled-back view. A key that sends input to the VT returns the view to the
  live screen. The cursor is not drawn while the view is scrolled back.
- Each VT's scrollback and view position survive switches.
- The alternate screen (section 5.4) has no scrollback: lines scrolled off it are discarded, and Shift+PageUp
  has no effect while it is active.

---

## 2. The size rule and the screen layout

**The font size `S` is the largest of 16, 20, 24 and 32 whose grid is at least 128 columns by 36 rows.** The
font is `libs/console-font`, drawn by `tools/console-font`, in the regular and bold weights. A cell is the glyph width by `S + 2`
pixels; the two extra pixel rows at the bottom of each cell are the cursor band. The glyph widths are 7, 9,
11 and 14 pixels for sizes 16, 20, 24 and 32.

- `columns = min(floor(width / cell_width), 255)` and `rows = min(floor(height / cell_height), 255)`. The cap
  keeps the `vcsa` header exact (section 3); pixels past the grid are margin.
- A display too small for 128 by 36 at size 16 (under 896 by 648) uses size 16 with whatever grid fits.
- The grid's origin is the framebuffer's top-left pixel; the margin is on the right and at the bottom, in the
  background colour.
- The logo scale `k` (pixels per design unit, section 6) follows `S`: 2 for sizes 16 and 20, 3 for 24, 4 for
  32.
- On a boot that runs a suite, the kernel console reserves a bottom status panel on both
  architectures (B36, docs/gui/breengel.md section 23.7). Apply the font selection above to
  the full display, then set `rows = min(floor(panel_top / cell_height),255)`. Columns are
  unchanged. Every other boot has no panel, and its rows are those of the full height.
  The text scroll region, main and alternate grids, `vcs`, `vcsa`, `TIOCGWINSZ` and cursor
  addressability end at those rows. Partial cell rows above the panel are background margin.
  The kernel reserves the panel before PID 1 starts, so START and DONE resize nothing.
- On `1280s` by `800s` whole-scale stage displays, the panel top is `704s`. Its exact
  rectangles, scaled text and colours are section 23.7's table; the thin ribbon is
  `(112s,772s,1152s,6s)`, with two-stage-unit gaps, replacing the old overlay band.
- On other native raster sizes, let `W,H` be physical pixels, `G` the selected font's
  glyph width and `L=S+2` its line height. The panel is `P=2L+48` pixels tall and starts
  at `T=H-P`. The heading uses size S and the `Boot stages` label uses size S.
  In the table below, coordinates and sizes are physical pixels, without stage scaling.
  Segment i of m covers x from `14G+floor((W-16G)i/m)` to
  `14G+floor((W-16G)(i+1)/m)`, with its last two pixels background. Native progress
  intervals use physical track pixels. The segment fill is clipped at its start when
  a segment is narrower than the gap; it cannot underflow.

| Native panel element | Rectangle `(x,y,width,height)` |
|---|---|
| Reserved panel | `(0,T,W,2L+48)` |
| Heading | `(2G,T+8,W-4G,L)` |
| Progress track | `(2G,T+L+16,W-4G,8)` |
| `Boot stages` label | `(2G,T+L+32,11G,L)` |
| Stage ribbon | `(14G,T+L+32+floor((L-6)/2),W-16G,6)` |

The native panel needs `W>16G` and `H>=2L+48`, with positive glyph width and line
height at least 6. Below these dimensions it is omitted and text uses the full height.
The suite's `screen/size-class` and `screen/scanout-grid` checks derive the reserved
text rows from this geometry after selecting the font from the full display; they run in
suite boots.
The screen read-back check (section 8) must check the panel's pixels independently of
the text raster, including background and segment gaps. It does not exempt the panel
from read-back. No-suite appearance and serial-derived counts follow section 23.7.

| Display | Where | `S` | Cell | Text grid | In a suite boot | Panel top | `k` |
|---|---|---|---|---|---|---|---|
| 1024x768 | Native GOP | 16 | 7x18 | 146x42 | 146x38 | 684 | 2 |
| 1280x800 | Stage scale 1 | 20 | 9x22 | 142x36 | 142x32 | 704 | 2 |
| 1280x960 | Native raster | 20 | 9x22 | 142x43 | 142x39 | 868 | 2 |
| 1280x1024 | Native raster | 20 | 9x22 | 142x46 | 142x42 | 932 | 2 |
| 1920x1080 | Native raster | 24 | 11x26 | 174x41 | 174x37 | 980 | 3 |
| 1920x1200 | Native raster | 24 | 11x26 | 174x46 | 174x42 | 1100 | 3 |
| 2560x1600 | Stage scale 2 | 32 | 14x34 | 182x47 | 182x41 | 1408 | 4 |

The console enables the font crate's `size_20`, `size_24`, `size_32`, `bold`, `unicode-latin-1-supplement`
and `unicode-latin-extended-a` features (V1).

---

## 3. The `vcs` and `vcsa` projection

After a resize (section 1.5), the next screen snapshot uses the new dimensions for
both device lengths and the `vcsa` header. `vcs` remains headerless. The next rendered
`/proc/console/check` reports the new display extent, font metrics, and grid and checks
the pixels against the foreground VT's font and map.

The cells hold more than `vcs(4)`'s two-byte words carry. This is how a VT's screen is projected onto those
devices; tests read cells through them, and the kernel's pixel read-back (section 8) stays the kernel's own
check.

- **What is projected:** the VT's live screen as displayed: the alternate screen while it is active, and the
  live screen even while the view is scrolled back. Scrollback is not projected.
- **`/dev/vcsN`:** one byte per cell, rows top to bottom, each row left to right, with no line separators.
  Its size is `rows * columns` bytes.
- **`/dev/vcsaN`:** a four-byte header, then two bytes per cell in the same order. Its size is
  `4 + 2 * rows * columns` bytes.
  - Header bytes, in order: rows, columns, cursor column, cursor row (0-based). Each fits in one byte because
    the size rule caps the grid at 255 by 255 (section 2).
  - Each cell is a little-endian 16-bit word: the low byte is the character byte, the high byte is the
    attribute byte.
- **The character byte** is the cell's character when its code point is U+0000 to U+00FF (Latin-1 maps to
  itself), and `?` (0x3F) for any other character, including Latin Extended-A and box drawing. A blank cell
  is a space (0x20).
- **The attribute byte** is the colour pair as displayed: bits 0-3 are the foreground palette index and bits
  4-7 the background palette index (0-15, section 5.2), after reverse video is applied. A cell drawn
  invisible (SGR 8) has its foreground index equal to its background index. Bold and underline are not
  represented. This layout is Breenix's: the palette order is the SGR colour order, not a hardware palette's.
- **Reads:** each `read` copies from one consistent snapshot of the grid, taken under the console lock at the
  time of that call. `lseek` with `SEEK_SET`, `SEEK_CUR` and `SEEK_END` works against the size above; a read
  at or past the end returns 0.
- **Writes** fail with EINVAL: the devices are read-only in this effort.
- `/dev/vcs` and `/dev/vcsa` resolve the foreground VT at each `read`.

---

## 4. Ioctls

### 4.1 The requests

TIOCLINUX subcodes 11 (set the message terminal), 12 (get the foreground terminal)
and 17 (get the message terminal) are Breenix-defined values for our `setlogcons`.
The names and operations follow `ioctl_console(2)`. The subcode numbers are our own.

Request numbers follow Debian buster `ioctl_list(2)` and layouts follow `ioctl_console(2)` unless specified here. They work on a descriptor for
`/dev/tty1` .. `/dev/tty8`, `/dev/tty0`, `/dev/console`, or `/dev/tty` when the controlling terminal is a VT.
On a pseudo-terminal or any other device they fail with ENOTTY. "The descriptor's VT" means VT *n* for
`/dev/ttyN`, tty1 for `/dev/console`, and the foreground VT at the time of the call for `/dev/tty0`.

| Request | Number | Argument | Does | Errors |
|---|---|---|---|---|
| `TIOCCONS` | 0x541D | unused | Install or reset the screen route (section 1.2) | EPERM, EBUSY |
| `TIOCLINUX` | 0x541C | `unsigned char *` | Byte 0 selects the request. For 11, root sets the message VT from byte 1 (0 follows foreground). Requests 12 and 17 return the foreground and configured message VT respectively. 14 blanks and 4 unblanks the foreground VT, and 15 returns the blanked VT or 0 (K71, below) | EPERM, EFAULT, ENXIO, EINVAL for other subcodes |
| `VT_DISALLOCATE` | 0x5608 | VT number by value | Release an unused spare, or clear the screen and history of an unused login VT. 0 acts on each unused terminal | EBUSY, ENXIO, EPERM |
| `VT_OPENQRY` | 0x5600 | `int *` | Writes the lowest VT number that no process has open, or -1 when eight are open | EFAULT |
| `VT_GETMODE` | 0x5601 | `struct vt_mode *` | Writes the descriptor's VT's mode | EFAULT |
| `VT_SETMODE` | 0x5602 | `const struct vt_mode *` | Sets the descriptor's VT's mode (section 4.4) | EFAULT, EINVAL, EPERM, EBUSY |
| `VT_GETSTATE` | 0x5603 | `struct vt_stat *` | Writes the foreground VT and the open VTs | EFAULT |
| `VT_RELDISP` | 0x5605 | value | Answers a release or acquisition (section 4.4) | EINVAL, EPERM |
| `VT_ACTIVATE` | 0x5606 | value: VT number | Requests a switch to that VT and returns (section 4.4) | ENXIO, EPERM, EBUSY |
| `VT_LOCKSWITCH` | 0x560B | ignored | Root only. Lock the foreground globally (section 4.4). | EPERM |
| `VT_UNLOCKSWITCH` | 0x560C | ignored | Root only. Allow switching again. | EPERM |
| `VT_WAITACTIVE` | 0x5607 | value: VT number | Blocks until that VT is active (section 4.5) | ENXIO, EINTR |
| `KDSETMODE` | 0x4B3A | value: `KD_TEXT` 0 or `KD_GRAPHICS` 1 | Sets the descriptor's VT's KD mode (section 4.3) | EINVAL, EPERM, EBUSY |
| `KDGETMODE` | 0x4B3B | `int *` | Writes the descriptor's VT's KD mode | EFAULT |
| `VT_SCROLLVIEW` | 0x56B0 | value: signed line count | Breenix's own: moves the descriptor's VT's view that many lines back (positive) or forward (negative), within its scrollback, and returns how many lines back from the live screen the view then is; 0 only asks | EPERM |
| `KIOCSOUND` | 0x4B2F | value: a period in ticks of 1,193,182 Hz | Plays that tone until the next request. 0 stops it. ENOTTY on a machine without a sound device ([sound.md](../devices/sound.md)) | EPERM |
| `KDMKTONE` | 0x4B30 | value: the period in the low 16 bits, and milliseconds in the next 16 | Plays that tone for that long and returns at once. A period or a time of 0 stops it | EPERM |
| `KDGETLED` | 0x4B31 | `char *` | Writes the lights the descriptor's VT shows: `LED_SCR` 0x01, `LED_NUM` 0x02, `LED_CAP` 0x04 (K56) | EFAULT |
| `KDSETLED` | 0x4B32 | value | Sets the descriptor's VT's lights to the low three bits, or, with any higher bit set, returns them to its lock flags | EPERM |
| `KDGKBLED` | 0x4B64 | `char *` | Writes the lock flags of the descriptor's VT, `K_SCROLLLOCK` 0x01, `K_NUMLOCK` 0x02, and `K_CAPSLOCK` 0x04, and above them, from bit 4, those that a reset gives it | EFAULT |
| `KDSKBLED` | 0x4B65 | value | Sets both. The lights show the flags again, as after a key | EINVAL (a bit other than those six), EPERM |
| `KDKBDREP` | 0x4B52 | `struct kbd_repeat *` | Root sets the keyboard repeat; writes back the setting in force (K57, below) | EFAULT, EPERM |
| `GIO_CMAP` | 0x4B70 | 48 bytes | Writes the 16 palette colours, red, green, and blue for each, in SGR order (section 5.2, K58) | EFAULT |
| `PIO_CMAP` | 0x4B71 | 48 bytes | Root loads the palette the VTs are drawn in | EFAULT, EPERM |
| `GIO_SCRNMAP` | 0x4B40 | `E_TABSZ` (256) bytes | Writes the user-defined screen map (K59, below) | EFAULT |
| `PIO_SCRNMAP` | 0x4B41 | `E_TABSZ` bytes | Root loads the user-defined screen map | EFAULT, EPERM |
| `GIO_UNISCRNMAP` | 0x4B69 | `E_TABSZ` u16 values | Writes the same map as Unicode values: 0xF000 and the place in the font for one that `PIO_SCRNMAP` set | EFAULT |
| `PIO_UNISCRNMAP` | 0x4B6A | `E_TABSZ` u16 values | Root loads it so | EFAULT, EPERM |
| `VT_RESIZE` | 0x5609 | `struct vt_sizes *` | Root limits the grid (section 1.5, K60) | EFAULT, EINVAL, EPERM, EBUSY |
| `VT_RESIZEX` | 0x560A | `struct vt_consize *` | As `VT_RESIZE`, with pixel and character sizes (section 1.5) | EFAULT, EINVAL, EPERM, EBUSY |

- **Layouts.** `struct vt_mode` is 8 bytes: `mode` (u8, offset 0: `VT_AUTO` 0, `VT_PROCESS` 1), `waitv` (u8,
  offset 1), `relsig` (i16, offset 2), `acqsig` (i16, offset 4), `frsig` (i16, offset 6). `struct vt_stat`
  is 6 bytes: `v_active`, `v_signal`, `v_state` (u16 each, offsets 0, 2, 4). `VT_ACKACQ` is 2.
  `relsig` and `acqsig` are valid from 1 to 64.
- **`VT_GETSTATE`:** `v_active` is the foreground VT (during a pending switch, the VT still in the
  foreground); `v_signal` is 0; bit *n* of `v_state` is set while VT *n* is open, and bit 0 is clear. A VT is
  open while an open file description exists for `/dev/ttyN`, for `/dev/console` (tty1, as are the console
  standard streams the kernel gives a process it creates), or for `/dev/tty` resolved to it. Descriptors
  for `/dev/tty0` and the `vcs` devices do not count. A blocked read or a queued
  SCM_RIGHTS message keeps the description open through the last reference.
  `VT_OPENQRY` uses the same counts.
- **`VT_DISALLOCATE`** leaves open, foreground, session-owned and switching terminals alone.
  The selected log terminal is also busy, including when the argument is 0. Naming a busy
  terminal fails with EBUSY. Freeing a spare revokes it before reuse and wakes its
  readers and writers. A blocked `/dev/tty0` read or write stays bound to the original
  terminal, even after the foreground changes. On revocation the read returns EOF, and
  the write fails with EIO. Freeing a login terminal resumes output that `TCXONC` stopped,
  as `vhangup` does. Echo that stopped output held back is discarded, so the next session does not see it.
- **Stopped output.** While `TCXONC` or `^S` stops a terminal's output, a write waits, or fails with
  EAGAIN with `O_NONBLOCK`, and poll(2) does not report the terminal as writable. A signal ends the wait. A
  write that is stopped in the middle goes on from there, or returns the count of the bytes that went out; other
  terminals are written to meanwhile. While `TIOCCONS` redirects a console alias, all of this is the target's.
- **Rights fixture.** The Breenix `text/spare-revoke` case queues one descriptor
  over a local stream socket. Its native message has a null address and
  address length 0 (u32), a pointer to one byte vector (base and native length)
  and a native count of one, a control pointer and native length, and flags set to 0
  (i32). The control record uses a native length of 20, socket level 1 and
  SCM_RIGHTS type 1 (i32), one i32 descriptor and four padding bytes, 24 bytes total.
- **`VT_SCROLLVIEW`** is a Breenix request. Its
  argument is the line count as a signed `long`. A view on the alternate screen does not move.
- **Permission.** The requests that change state (`VT_SETMODE`, `VT_ACTIVATE`, `KDSETMODE`, `VT_DISALLOCATE`, `VT_SCROLLVIEW`) need root, or a
  controlling terminal that is a VT; `VT_SETMODE` and `KDSETMODE` without root also need that controlling
  terminal to be the descriptor's VT. Otherwise they fail with EPERM. `VT_RELDISP` is answered only by the
  VT's `VT_PROCESS` owner (EPERM for any other process, root included). The read-only requests and
  `VT_WAITACTIVE` need only the descriptor.
- **Unavailable terminals.** `VT_ACTIVATE` and `VT_WAITACTIVE` fail with ENXIO for a VT number outside 1 to 8 or an unallocated spare.
  `console_ioctl(2)` lists EINVAL for an invalid argument in general; Breenix answers ENXIO because the
  argument is well formed and names a terminal that does not exist, the meaning ENXIO has for `open`.
- **Lights (K56).** Numbers and bits come from `ioctl_list(2)` and `ioctl_kd(2)`. Each VT shows its own
  lock flags (Caps Lock per VT, Num Lock and Scroll Lock shared) until `KDSETLED` sets its lights, and
  again after a `KDSETLED` with a bit above 0x07. `KDSETLED`, `KIOCSOUND`, and `KDMKTONE` follow the `KDSETMODE` permission rule.
  The foreground VT's lights go to each HID boot keyboard's LED report (Num Lock bit 0, Caps Lock bit 1,
  Scroll Lock bit 2). PS/2 keyboards' lights are not driven.
- **Keyboard repeat (K57).** `kbdrate(8)` names `KDKBDREP`; its number and `struct kbd_repeat`
  (`delay` and `period`, i32 each, in milliseconds) come from the black-box capture in
  `docs/console/requests-capture.txt`. A negative field leaves that setting as it is, so
  `{-1, -1}` only asks. A field equal to the whole milliseconds it reports also leaves the setting as it
  is, and a field equal to the default's whole milliseconds sets the default exactly (the 33 ms period is
  1/30 s); requests set whole milliseconds only, so writing back a saved answer restores that setting
  exactly, even after other sets. A period of 0 turns repeating off, and a held key stops repeating. The kernel's
  software repeat for HID boot keyboards uses the setting; it is global, not per VT, so only root may
  change it (any VT descriptor may ask). The default is a 500 ms delay and a 33 ms period, about 30 per
  second. PS/2 keyboards repeat in their own hardware, which Breenix does not reprogram.
- **Colour map (K58).** The VTs share one palette, and `PIO_CMAP` replaces the one section 5.2 gives
  at boot. The read-back check draws and checks with the palette taken with each frame, and
  `/proc/console/check` reports it (section 8). Section 5.2's 256-colour and 24-bit mapping still
  measures against the boot palette.
- **Screen map (K59).** The `ioctl_kd(2)` user-defined (fourth) table is stored and returned, identity
  at boot. Breenix's console is UTF-8 only, and `console_codes(4)` does not use the mapping tables in
  UTF-8 mode, so the table does not change what the screen shows.
- **Blanking (K71).** Subcodes 14 (`TIOCL_BLANKSCREEN`) and 15 (`TIOCL_BLANKEDSCREEN`) follow
  `TIOCLINUX(2const)`; 4 (unblank) comes from Debian buster's `console_ioctl(4)`. The subcodes
  `setterm(1)` sends are in `docs/console/requests-capture.txt`. 14 and 4 follow the `VT_ACTIVATE`
  permission rule; 15 needs only the descriptor. A blanked VT is drawn in colour 0 with no text and no
  cursor, through the built-in font so no loaded glyph shows; its grid, `vcs`, and output go on as before.
  The status panel stays: it is there only in a suite boot, and a blank covers the text grid, which
  `/proc/console/check` reports as `console ink: 0` (section 8). Keys do not unblank it. A switch, a change
  of its `KDSETMODE` mode (including the text mode its graphics owner's exit restores), or subcode 4 does.
  Blanking follows display ownership: the kernel blanks only a screen it draws, so 14 fails with EBUSY
  while the foreground VT is in `KD_GRAPHICS` or a process holds the display, and 15 then returns 0.
  Subcode 10 (VESA blanking mode) fails with EINVAL: Breenix displays have no
  power-saving states.
- **Other VT and KD requests** fail with ENOTTY. (`KDGKBMODE`, `KDSKBMODE`, `KDGKBMETA`, and `KDSKBMETA` are section 9.3's.)

### 4.2 Display ownership

The **display owner** is the process holding the screen through `sys_take_over_display`. On boots whose
display the GPU core owns (Parallels with the core, ARM64 QEMU with `--gpu-gl`) the take-over makes the
VT bookkeeping below and then pushes the caller on the GPU display ownership stack
(`kernel/src/gpu/display.rs`), whose top is the owner; giving the display back pops it, and an empty stack
shows the kernel's screen, which the console redraws.

- Taking the display puts the owner's VT into `KD_GRAPHICS` with the owner as its graphics owner. The owner's
  VT is its controlling terminal when that is a VT, else tty1. Taking the display is refused with EBUSY while
  the owner's VT is not the foreground.
- **Switching away from the display owner's VT is refused with EBUSY unless the owner chose `VT_PROCESS`**,
  so a desktop or a suite panel is not left half-switched. With `VT_PROCESS`, the release protocol of
  section 4.4 applies.
- **After its VT is released, the owner keeps its ownership but loses presentation authority:** what it
  draws, presents or flushes does not reach the screen, and a direct framebuffer mapping it holds no longer writes
  to the displayed pixels. Its calls succeed; their effect is not shown. When its VT is acquired again the
  owner's authority returns, the kernel sends `acqsig`, and the owner redraws: the kernel does not restore
  its pixels. On `--gpu-gl` boots the GPU effort implements this suspension of its ownership stack and the
  restoration of the owner's mode and target (Q8); V4 implements it for the framebuffer path. There, an
  owner's `fb_mmap` mapping is a pane the kernel copies at each flush, not the scanout, so the suspension
  is of the framebuffer draw and flush requests (`fbdraw`): they return success without drawing, and a
  switch away waits for any of them already under way before the new VT is drawn. Where the GPU core owns
  the display, a framebuffer owner's flush copies its pane into a private scanout target retained for that owner
  and presents it as the owner's frame; while the owner's VT is released the console presents the
  foreground VT through the kernel's own target;
  suspending an owner's own GPU `PRESENT` is the GPU effort's (Q8).
- A panic or fatal fault takes the screen regardless of VT state.

### 4.3 KD mode

- `KD_TEXT`: the kernel draws the VT from its grid while it is in the foreground. `KD_GRAPHICS`: the kernel
  does not draw the VT; output to it still goes into its grid and scrollback, and the screen belongs to its
  graphics owner while it is in the foreground.
- `KDSETMODE(KD_GRAPHICS)` makes the caller the VT's graphics owner. `KDSETMODE(KD_TEXT)` redraws the VT if it
  is in the foreground. Any other value fails with EINVAL.
- `KDSETMODE` on the display owner's VT by any other process fails with EBUSY: that VT stays in
  `KD_GRAPHICS` until its owner gives the display back or exits.
- **When the graphics owner exits** (normally or by a signal), its VT returns to `KD_TEXT` and `VT_AUTO`, the
  display is released if it held it, the kernel redraws the VT if it is in the foreground, and the kernel logs
  `[console] ttyN owner gone: mode reset`.
- During the splash, tty1 reads `KD_GRAPHICS` with the kernel as its graphics owner, and any `KDSETMODE` on
  tty1 ends the splash (section 7).

### 4.4 Process-controlled switching (`VT_PROCESS`)

**Per VT:** a VT mode (`VT_AUTO` or `VT_PROCESS`), its owner, `relsig` and `acqsig`. **For the console:** the
foreground VT `fg`, whether its acquisition is complete, and at most one pending switch `{from, to, phase, source, deadline}`, where phase is
`releasing` or `acquiring`. The console lock protects both. Deadlines: `VT_RELEASE_TIMEOUT_MS = 3000` and
`VT_ACQUIRE_TIMEOUT_MS = 3000`.

**`VT_SETMODE`.**
- `VT_PROCESS` makes the caller the VT's owner. `relsig` and `acqsig` must be valid signal numbers; `frsig`
  and `waitv` are ignored. A `mode` other than 0 or 1, or an invalid signal, fails with EINVAL.
- When another live process already owns the VT in `VT_PROCESS`, the call fails with EBUSY.
- `VT_AUTO` from the owner returns the VT to automatic switching; from any other process it fails with EPERM.
- When the owner exits, the VT returns to `VT_AUTO` (and to `KD_TEXT` if the owner was also its graphics
  owner).

**Switch lock** (console_ioctl(2)). Effective UID zero can set or clear the lock
from any VT. Both operations are idempotent. Locking discards queued switches,
cancels a pending release, and tells the releasing owner to resume with `acqsig`.
The current foreground may finish acquiring. After permission and range checks,
a locked foreground accepts requests for itself, consumes switch keys, and
refuses a different target with EBUSY. Unlocking never replays a blocked key.

**A switch request** (a key, `VT_ACTIVATE`, or `chvt`) to VT `to`:

1. Permission and range are checked; `VT_ACTIVATE` fails at once with EPERM or ENXIO.
2. **With no switch pending:**
   - `to == fg`: no switch is made; `VT_ACTIVATE` returns 0.
   - `fg` has a display owner in `VT_AUTO`: refused. `VT_ACTIVATE` fails with EBUSY; a key is consumed and the
     kernel logs `[console] switch to ttyN refused: ttyM display owned (<source>)`.
   - `fg` is `VT_AUTO`: the switch is made at once: `fg := to` (the acquiring step below), and `VT_ACTIVATE`
     returns 0.
   - `fg` is `VT_PROCESS`: the kernel records the pending switch in phase `releasing` with a deadline, sends
     `relsig` to `fg`'s owner, and `VT_ACTIVATE` returns 0. `fg` does not change yet.
3. **With a switch pending in `releasing`:**
   - `to` differs from the pending `from`: **the latest request wins**: the pending target becomes `to`, and
     `VT_ACTIVATE` returns 0. The owner is not signalled again.
   - `to == from`: **the pending switch is cancelled**: it is cleared, `fg` stays, the kernel sends `acqsig` to
     the owner so an owner that already stopped drawing resumes, and `VT_ACTIVATE` returns 0.
4. **With a switch pending in `acquiring`:** the request is held as the next switch (latest wins) and starts
   when the acquisition completes; `VT_ACTIVATE` returns 0.

**Answers from the owner of `from` (`VT_RELDISP`) in `releasing`:**
- `1` (release): the switch proceeds to the acquiring step.
- `0` (refuse): the pending switch is cleared and `fg` stays. The kernel logs
  `[console] switch to ttyN refused by ttyM owner`.
- **No answer by the deadline:** treated as a refusal, logged `[console] switch to ttyN cancelled: ttyM owner
  did not release`.
- **The owner exits:** treated as a release (its VT has been reset by then, section 4.3).
- `VT_RELDISP(0)` or `VT_RELDISP(1)` with no release pending (after a cancellation or a timeout) fails with
  EINVAL.

**The acquiring step**, under the console lock: mark acquisition incomplete and record phase `acquiring`
before setting `fg := to`; the pending `from` loses presentation authority if it has a display owner
(section 4.2); the render thread is woken at normal priority.
- `to` in `KD_TEXT`: the render thread redraws each row of `to` from its grid into the shadow, copies it to the
  screen (and, on virtio-gpu, transfers and flushes it). This redraw must finish before acquisition completes.
- A `VT_PROCESS` destination, in either KD mode, receives `acqsig` and an acquisition deadline. Its owner
  answers `VT_RELDISP(VT_ACKACQ)`; the answer, deadline or owner's exit satisfies the owner part of acquisition.
  For `KD_TEXT`, both the redraw and the owner part must finish; either may finish first. For `KD_GRAPHICS`,
  only the owner part is required: the kernel does not draw. `VT_ACKACQ` with no acquisition pending, or after
  the owner part has already finished, fails with EINVAL.
- `to` in `KD_GRAPHICS` with a `VT_AUTO` graphics owner: the acquisition is complete at once; the kernel does
  not draw. A `KD_TEXT` destination in `VT_AUTO` needs only the redraw.
- Once the required redraw and owner acknowledgement finish, under the console lock mark acquisition complete,
  clear the pending switch
  and wake `VT_WAITACTIVE` waiters. An owner's exit resets its mode as in section 4.3; if this makes the
  destination `KD_TEXT`, the resulting redraw must finish too.
- A held next switch then starts as a new request.
- **While the boot splash is up**, tty1's screen is the splash's: a switch is recorded at once (`fg := to`),
  and its acquisition completes with the first frame drawn after the splash gives way (V4).

### 4.5 `VT_WAITACTIVE`

- `VT_WAITACTIVE(n)` returns 0 at once only when `n == fg` and its acquisition is complete (including while
  a switch away from `n` is pending in `releasing`). Testing this condition and registering a waiter use the
  console lock, so completion cannot race with going to sleep.
- Otherwise it blocks until a switch to `n` completes its acquisition (section 4.4): for a text VT, after the
  new screen has been copied to the display (and, on virtio-gpu, transferred and flushed); for any `VT_PROCESS`
  VT, also after `VT_ACKACQ`, the acquisition deadline or the owner's exit. Waiters are woken in that
  order, before the switch's read-back check runs (section 8).
- A refused or cancelled switch does not wake a waiter; it keeps waiting.
- A signal ends the wait with EINTR, or restarts it when the handler has `SA_RESTART`.
- The waiter blocks as `BlockedOnIO`, because a key-driven switch is requested from interrupt context and
  interrupt-context wakes move only `BlockedOnIO` threads.

---

## 5. Cells, colours and emulation (`TERM=breenix`)

### 5.1 Cells

A cell holds one character from the repertoire, a foreground and a background palette index (0-15), and the
attribute bits bold, underline, reverse and invisible. The repertoire is:

- from the font, U+0020-U+007E, U+00A0-U+017F, and the marks that programs draw their screens with, which
  `libs/console-font/src/marks.rs` lists: dashes, quotation marks, arrows, mathematical signs, the VT100's scan
  lines, squares, triangles, circles, check marks, and crosses;
- generated geometrically at each cell size by Breenix's own code, lines (U+2500-U+257F), blocks and shades
  (U+2580-U+259F), and Braille (U+2800-U+28FF).

A malformed UTF-8 sequence and a character outside the repertoire are shown as one cell of `?`. Characters are one
cell wide, so a wide one (an ideograph, an emoji) leaves what follows it one column too far to the left. Combining
accents (U+0300-U+036F), joiners and marks without a width (U+200B-U+200F, U+2060, U+FEFF), and variation selectors
(U+FE00-U+FE0F) are not shown and take no cell. U+00A0 draws as a space; U+00AD draws as a hyphen
in this fixed grid. Erased, inserted and scrolled-in cells are spaces with the current colour pair and no
attribute flags.

- **Bold** draws the font's bold weight; it does not brighten the colour. **Reverse** swaps the pair as drawn.
  **Invisible** draws the background colour for the glyph. **Underline** fills the cell's first cursor-band
  pixel row in the foreground colour.
- **The cursor** fills the two cursor-band pixel rows of the cursor cell in the cell's displayed foreground
  colour. It does not blink, so a read-back sees one state.
- **Antialiasing:** a font sample `a` (0-255) blends the displayed foreground `fg` and background `bg`
  per channel as `(fg * a + bg * (255 - a) + 127) / 255`, integer division. Lines, blocks, and Braille
  use the whole cell, including the cursor band, to join adjacent rows, with binary coverage except for the three
  shades, which are flat at 64, 128, and 192. Their shapes are in `kernel/src/console/boxdraw.rs` (V3).

### 5.2 Palette

The default foreground is 7 and the default background is 0. Colour 0 is the splash's field, so the console
continues the splash's background. The table is the palette at boot; root may load another with `PIO_CMAP`
(section 4.1, K58).

| Index | Name | RGB | Index | Name | RGB |
|---|---|---|---|---|---|
| 0 | black | 15, 20, 35 | 8 | bright black | 90, 100, 125 |
| 1 | red | 205, 70, 70 | 9 | bright red | 245, 110, 110 |
| 2 | green | 70, 200, 120 | 10 | bright green | 120, 230, 160 |
| 3 | yellow | 215, 180, 70 | 11 | bright yellow | 245, 215, 110 |
| 4 | blue | 70, 120, 215 | 12 | bright blue | 120, 165, 245 |
| 5 | magenta | 175, 95, 200 | 13 | bright magenta | 215, 140, 240 |
| 6 | cyan | 60, 175, 185 | 14 | bright cyan | 110, 215, 225 |
| 7 | white | 205, 215, 235 | 15 | bright white | 245, 248, 255 |

**Mapping 256-colour and 24-bit colours to the 16:** an index `n` below 16 is itself. For 16 to 231,
`n - 16 = 36r + 6g + b` and each component is `0` when 0, else `55 + 40 * component`. For 232 to 255, each
component is `8 + 10 * (n - 232)`. The RGB colour (from that, or given directly by `38;2;r;g;b`) maps to the
palette entry with the smallest squared distance `dr² + dg² + db²`, the lowest index on a tie.

### 5.3 SGR

| Parameter | Effect |
|---|---|
| 0 or empty | Reset attributes and colours to the defaults |
| 1 / 22 | Bold on / off |
| 4 / 24 | Underline on / off |
| 7 / 27 | Reverse on / off |
| 8 / 28 | Invisible on / off |
| 30-37, 90-97 | Foreground 0-7, 8-15 |
| 40-47, 100-107 | Background 0-7, 8-15 |
| 38;5;n, 48;5;n | Foreground, background: 256-colour index `n`, mapped (5.2) |
| 38;2;r;g;b, 48;2;r;g;b | Foreground, background: RGB, mapped (5.2) |
| 39 / 49 | Default foreground / background |

Other parameters are parsed and have no effect.

### 5.4 Control functions

| Sequence | Name | Effect |
|---|---|---|
| BS, HT, LF, VT, FF, CR | C0 | Back one column; next tab stop; line feed (VT and FF as LF); carriage return |
| BEL | | No effect |
| CAN, SUB | | Abort the sequence in progress |
| `ESC c` | RIS | Full reset: screen cleared, cursor home, attributes, tab stops, modes, scroll region and alternate screen reset |
| `ESC 7`, `ESC 8` | DECSC, DECRC | Save, restore cursor position and attributes |
| `ESC D`, `ESC E`, `ESC M` | IND, NEL, RI | Index, next line, reverse index (scrolling the region at its edge) |
| `ESC H` | HTS | Set a tab stop at the cursor column |
| `CSI n A/B/C/D` | CUU, CUD, CUF, CUB | Cursor up, down, forward, back |
| `CSI n E/F` | CNL, CPL | Cursor next, previous line |
| `CSI n G`, `CSI n d` | CHA, VPA | Cursor column, row |
| `CSI r ; c H`, `CSI r ; c f` | CUP, HVP | Cursor position (1-based) |
| `CSI n J` | ED | Erase in display: 0 below, 1 above, 2 the whole screen |
| `CSI n K` | EL | Erase in line: 0 right, 1 left, 2 the whole line |
| `CSI n L/M` | IL, DL | Insert, delete lines in the scroll region |
| `CSI n @/P/X` | ICH, DCH, ECH | Insert, delete, erase characters |
| `CSI n S/T` | SU, SD | Scroll up, down in the scroll region |
| `CSI n g` | TBC | 0 clears the stop at the cursor, 3 clears each stop |
| `CSI t ; b r` | DECSTBM | Scroll region (1-based, inclusive); the cursor moves home |
| `CSI s`, `CSI u` | | Save, restore cursor position |
| `CSI 5 n` | DSR | Answers `ESC [ 0 n` on the VT's input |
| `CSI 6 n` | DSR (CPR) | Answers `ESC [ row ; col R` (1-based) on the VT's input |
| `CSI ? 25 h/l` | DECTCEM | Cursor shown, hidden |
| `CSI ? 7 h/l` | DECAWM | Autowrap on (default), off |
| `CSI ? 1049 h/l` | | Alternate screen on, off, saving and restoring the cursor; the alternate screen starts cleared |
| `CSI m` | SGR | Section 5.3 |

- Parameters: up to 16 per sequence, the rest ignored; each value is clamped to 65535; a missing value takes
  the function's default (1 for movement and counts, 0 for selectors).
- Autowrap: printing in the last column leaves the cursor there with a wrap pending; the next printable
  character first moves to the start of the next line (scrolling the region at its bottom). A cursor movement
  clears the pending wrap. With autowrap off, characters past the last column overwrite it.
- Tab stops start at each 8th column. HT moves to the next stop, or to the last column.
- **Reports** (the DSR answers) are the VT's input, as keys are: they join the VT's keyboard queue behind the
  keys already in it and go through its line discipline, so in canonical mode an answer becomes part of the
  line being typed and is read with it (`keys/report-joins-typed-line`). tty1's output also goes to serial,
  where a terminal could answer the same request. **On tty1 the screen is the one terminal that answers**,
  because tty1's window size is its grid's: while the render thread runs to deliver answers, the serial copy
  of tty1's output leaves out each request the screen answered (control characters inside it still go), so
  a terminal on serial is not asked. Any other escape sequence reaches serial whole and in order, held back
  only until it ends. A request the screen does not answer, because it came before the render thread ran,
  its answer did not fit the VT's reply queue, or it was longer than 64 bytes, goes to serial unchanged.
- Sequences not listed are consumed without effect.
- Login and init set `TERM=breenix`. A terminfo source entry is added when a curses library arrives.

### 5.5 Keyboard input bytes

The initial console keymap is the US layout (§9.3). Ctrl with a letter sends that letter's control code. Alt with a key
that has no console action sends `ESC` followed by the key's bytes.

| Key | Bytes | Key | Bytes |
|---|---|---|---|
| Up, Down, Right, Left | `ESC [ A`, `B`, `C`, `D` | F1-F4 | `ESC O P`, `Q`, `R`, `S` |
| Home, End | `ESC [ H`, `ESC [ F` | F5-F8 | `ESC [ 15 ~`, `17 ~`, `18 ~`, `19 ~` |
| Insert, Delete | `ESC [ 2 ~`, `ESC [ 3 ~` | F9-F12 | `ESC [ 20 ~`, `21 ~`, `23 ~`, `24 ~` |
| Page Up, Page Down | `ESC [ 5 ~`, `ESC [ 6 ~` | Backspace, Enter, Tab, Esc | 0x7F, CR, HT, ESC |

On a text VT, Super does not change a key's bytes. On a graphics VT, a key pressed with Super held carries its
modifiers in its bytes, so that a window manager reading the VT knows which modifiers each key had. The
modifier value `m`, in decimal, is 1 plus Shift 1, Alt 2, Ctrl 4 and Super 8. A key that sends one byte `c`
sends `ESC [ c ; m u` with the byte's value in decimal (Super+Enter sends `ESC [ 13 ; 9 u`, Super+Ctrl+M `ESC [ 13 ; 13 u`); a
key that sends `ESC [ p X` or `ESC O X` sends `ESC [ p ; m X`, with `p` 1 for a key that sends no parameter (Super+Up
sends `ESC [ 1 ; 9 A`, Super+F1 `ESC [ 1 ; 9 P`, Super+F5 `ESC [ 15 ; 9 ~`). Alt adds 2 to `m` rather than an
`ESC`. A repeat has `m:2` in place of `m`. Ctrl is not Super: Ctrl+Enter and Ctrl+M send CR.

### 5.6 Terminal input limits and signals

The canonical line discipline has `MAX_CANON = 4096`, including its delimiter
(`kernel/src/tty/line_discipline.rs`). Its 4095-byte input budget is shared by
the incomplete line and completed, unread input; with no unread input, a line
accepts 4095 ordinary bytes. Further ordinary bytes are discarded with an audible
BEL for each rejected byte, preserving room for the delimiter.
Erase, kill-line and EOF still work at the limit: erase permits a replacement
byte, kill-line permits a fresh line, and newline delivers the retained line.
The next line starts normally. This is Breenix's canonical overflow policy;
it does not impose a line length on an application reading a noncanonical byte stream.

With IEXTEN set, Ctrl-V (LNEXT) takes the next byte as it is, whatever that byte is otherwise for, and Ctrl-R
(REPRINT) shows the line typed so far again on a line of its own. With ECHOPRT, for a terminal that prints on paper,
the erased characters are shown between `\` and `/`. These are as `stty` has them on Debian 13. DISCARD (Ctrl-O) can be
set and does nothing, as there.

With ISIG set, INTR, QUIT, and SUSP send their signal, and with ECHO set the terminal
echoes `^C`, `^\`, or `^Z` without a newline: the cursor stays after the two characters.
A program may choose another byte for one of them, and a byte that is not a control character echoes as itself.
[termios(3)](https://man7.org/linux/man-pages/man3/termios.3.html) gives ECHO the typed character and does
not describe a newline for either flag. NOFLSH decides only whether the unread input is kept. A shell that wants its prompt
on a new line writes the newline itself when a foreground job ends by SIGINT or SIGQUIT.

A console read waiting for input is interruptible. SIGKILL terminates its process;
SIGTERM follows the process's disposition: default termination, ignore, a handler
ending the read with EINTR, or a handler with SA_RESTART resuming it. These follow
[POSIX signal actions](https://pubs.opengroup.org/onlinepubs/9799919799/functions/V2_chap02.html).

---

## 6. The boot logo

### 6.1 Geometry

The logo is defined in **design units**; at scale `k` a unit is `k` pixels. Shapes are filled with one colour,
except the badge's gradient. The geometry table in `libs/breenix-logo` (V2a) is this section as data, and the
operator reviews the rendered look; V2b may implement and draw the proposed design in the kernel while
that review is pending (F2). Approval does not block implementation. A change of art changes this section
and that table together.

**Colours.** Field (the screen's background) 15, 20, 35. Badge gradient from 52, 92, 190 (top) to 34, 150, 160
(bottom). The B 236, 241, 250. Cursor block 70, 200, 120. Wordmark 205, 215, 235. Bar track 40, 50, 75 and
fill 70, 200, 120. Running dot 230, 170, 65. Pending-dot outline 115, 135, 170. Dim text 110, 120, 145.

**Shape kinds.** Here `rect(x, y, w, h)` uses position and size, as does the crate's table; its closed box is
`x <= px <= x + w, y <= py <= y + h`. `rrect(x, y, w, h, r)` is that box with rounded corners: clamp the
point to the inner box `[x+r, x+w-r]` by `[y+r, y+h-r]` and include it when the squared distance to the
clamped point is at most `r²`. `half_annulus(cx, cy, R, r)` is `px >= cx` and
`r² <= (px - cx)² + (py - cy)² <= R²`. `quad(p0, p1, p2, p3)` is the convex quadrilateral with those
corners in order, its edges included. `disc(cx, cy, r)` is `(px - cx)² + (py - cy)² <= r²`, and
`ring(cx, cy, R, r)` is `r² <= d² <= R²`. Fractional coordinates below are exact: the table stores
integers in thirds of a design unit.

**The badge** (64 by 64 units, origin at its top-left):

| Layer | Shapes | Colour |
|---|---|---|
| Badge | `rrect(0, 0, 64, 64, 13)` | Gradient |
| B spine | `rect(16, 14, 6, 36)` | B |
| B upper bowl | `half_annulus(22, 23, 9, 4)` | B |
| B lower bowl | `half_annulus(22, 39, 11, 5)` | B |
| Cursor | `rect(38, 45, 13, 5)` | Cursor block |

**The wordmark "BREENIX"** has ink bounds x=19..157, y=80..104 in the composition: 138 by 24 units.
Its ink centre is x=88, on the badge/bar axis. B, R, E and N are 16 units wide; the I is 10 and
X is 18. Straight stems are 4 units wide. B and R share one upper bowl, using the badge's upper
bowl radii at two-thirds scale; B's lower bowl likewise uses the scaled badge radii. Straight
shoulders extend the bowls to the wordmark's proportions. The badge itself retains its geometry.
Letters below use local coordinates relative to their listed left edge and y=80, in table order:

| Letter | Left | Shapes |
|---|---|---|
| B | 19 | `rect(0, 0, 4, 24)`, `rect(0, 0, 26/3, 10/3)`, `half_annulus(26/3, 6, 6, 8/3)`, `rect(0, 26/3, 26/3, 14/3)`, `half_annulus(26/3, 50/3, 22/3, 10/3)`, `rect(0, 20, 26/3, 4)` |
| R | 42 | `rect(0, 0, 4, 24)`, `rect(0, 0, 26/3, 10/3)`, `half_annulus(26/3, 6, 6, 8/3)`, `rect(0, 26/3, 26/3, 10/3)`, `quad((4, 11), (9, 11), (16, 24), (11, 24))` |
| E | 64 | `rect(0, 0, 4, 24)`, `rect(0, 0, 16, 4)`, `rect(0, 10, 13, 4)`, `rect(0, 20, 16, 4)` |
| E | 84 | as above |
| N | 104 | `rect(0, 0, 4, 24)`, `quad((0, 0), (4, 0), (16, 24), (12, 24))`, `rect(12, 0, 4, 24)` |
| I | 126 | `rect(3, 0, 4, 24)`, `rect(0, 0, 10, 4)`, `rect(0, 20, 10, 4)` |
| X | 139 | `quad((0, 0), (5, 0), (18, 24), (13, 24))`, `quad((13, 0), (18, 0), (5, 24), (0, 24))` |

The bounding-box gaps B-R, R-E, E-E, E-N, N-I and I-X are 7, 6, 4, 4, 6 and 3 units.
These are optical gaps: the bowls recede, E has open sides, I's stem is inset, and X's diagonals
recede toward its waist. The spacing is judged from the rendered contours rather than a fixed pitch.

### 6.2 Layout on the screen

The crate draws a 176 by 136 unit composition. In pixels, with `W` by `H` the framebuffer,
`cx = floor(W / 2)` and `top = floor(2 * H / 5) - 32k` (the badge's centre at 40% of the height),
pass composition origin `(left, top) = (cx - 88k, top)` to `render`. Positions below are relative to that
origin unless given as screen coordinates:

| Element | Position and size |
|---|---|
| Badge | `(56k, 0)`, 64 by 64 units |
| Wordmark | local letter coordinates from 6.1, top `80k` |
| Progress bar | `(0, 114k)`, 176 by 4 units: track `rrect(0, 114, 176, 4, 2)` |
| Milestone dots | centre x `k * [3, 37, 71, 105, 139, 173][i]`, centre y `130k`, radius `3k` |
| Stage name | console font size `S`, dim, centred on screen `cx`, screen top `top + 141k` |
| Boot mode, status | console font size `S`, dim, centred on screen `cx`, tops `H - 3(S + 2)` and `H - 2(S + 2)` |

- **The bar's fill** has width `f = floor(176 * min(reached, total) / total)` design units; total 0 gives
  width 0. When `f > 0`, draw `rrect(0, 114, f, 4, min(floor(f / 2), 2))` in green over the track.
  Both layers have antialiased rounded edges. Width is quantized in design units before scaling by `k`.
  `reached` and `total` count the kernel stages of the six milestones below.
- **The dots** are the boot path's milestones `arch-bringup`, `interrupts-time`, `devices`, `filesystems`,
  `scheduler` and `first-userspace`, over their arch's stage lists in `docs/boot-path.json`, less stages
  printed after PID 1 starts. A dot is a fill `disc` in the fill colour when each of its stages is reached,
  in the running colour while some are, and a `ring(…, 3k, 2k)` in the pending colour while no stage of it is.
- **The stage name** is the latest stage reached. The boot-mode line reads `Boot mode: <mode>` and the status
  line names the next step, as today's boot screen does. Text is outside the crate's composition.
- **The stages counted (V2b).** ARM64 counts the 25 kernel stages of those milestones in
  `docs/boot-path.json` that the kernel reaches before PID 1 (each but `User work ran on every online
  CPU`), and `Starting PID 1` for `first-userspace`: 26 in all, by dot 4, 5, 4, 5, 7 and 1. The four
  `devices` stages are the device-class stages `kernel/src/drivers/device_class.rs` reports. x86-64's lists
  are long and mostly in-kernel tests, so it counts 13 catalog stages that `main.rs` reaches at the
  milestones' boundaries: `Kernel entry point`, `Serial port initialized`, `GDT and IDT initialized`,
  `Kernel heap initialized`; `Interrupt controller initialized`, `Timer initialized`; `PCI bus
  enumerated`, `Network stack initialized`; `procfs initialized`; `Threading subsystem ready`, `Process
  management ready`, `Kernel initialization complete`; and `Starting PID 1`, when the production kernel
  launches its first process. A testing kernel's last stage is labelled `Starting test programs`.
  claim-lint:ok: the one 'every' above is inside a stage name quoted from docs/boot-path.json.
- **The cursor block blinks:** drawn during the first 500 ms of each second since the splash was first
  drawn, and not drawn (the badge shows) in the second 500 ms; held lit after boot hand-over.

### 6.3 Rasterization

Each pixel `(px, py)` of a shape's layer has a coverage `c` from 0 to 16: the number of its 16 sample points
inside the layer's shapes (a point inside any of them counts once). The sample points are at
`((8(px - left) + 2i + 1) / (8k), (8(py - top) + 2j + 1) / (8k))` in composition units,
for `i` and `j` from 0 to 3. Shape boundaries are included as specified in 6.1.

- **Layer grouping and order:** enumerate badge, badge B, wordmark, visible cursor, track, nonempty fill,
  and dots left to right. Adjacent shapes with the same resolved RGB colour on the current pixel row
  form one layer, with unioned sample coverage. A colour change ends the layer; a later occurrence of
  the same colour starts another layer. Table order is part of the specification.
- **Blending:** start with the field and blend layers in that order, per channel:
  `out = (src * c + under * (16 - c) + 8) / 16`, integer division. Text is drawn afterwards.
- **The gradient's colour on a badge pixel row** `row` (0 at the badge's top pixel) uses
  `d = 64k - 1` and `t = clamp(row, 0, d)`. Per channel the colour is
  `(top_c * (d - t) + bottom_c * t + floor(d / 2)) / d`, integer division. This rounds to nearest and
  includes both endpoint colours at rows 0 and `64k - 1`.
- Text is drawn from the font's glyphs as the console draws them.
- **Pixel formats:** RGB or BGR order, 3 or 4 bytes per pixel; the fourth byte is written 255 (opaque).
- Pixels outside the framebuffer are clipped. The renderer writes the composition rectangle, including
  its field pixels, and leaves pixels outside it and row padding untouched. The caller fills the rest
  of the screen with the field colour.

### 6.4 The oracle

`expected_at(px, py, state)` returns the exact colour of a pixel of the logo block from this section alone: it
evaluates the 16 sample points of each layer by the shape inequalities, with no code shared with the
rasterizer's scanline filler, and blends as above. `state` is the crate's `Frame`: completed/total stage
counts, six milestone states and the cursor's blink phase. The oracle takes local composition pixel
coordinates and scale `k`; V2b maps stage masks to this frame. The geometry table and the colour formulas
are the specification both sides share; the rasterization code is not. Because coverage is defined exactly,
the oracle covers antialiased edges and the wordmark as well as interiors.

---

## 7. The splash and its hand-over

The splash is tty1 in `KD_GRAPHICS` owned by the kernel. It is drawn as soon as the target has a framebuffer:
at `fbcon::init_early` on x86-64 (written straight to the framebuffer until the render thread owns it), when
`arm64_fb` initializes the GOP path on Parallels and VMware, and when `virtio-gpu-device` is up on ARM64
QEMU. Where the GPU core owns the display, the console's render thread draws it on the kernel's scanout
target when it first runs (presents wait on the device, which the boot thread may not); on Parallels the GOP
shows the early splash until then. Stages are recorded lock-free from the first instruction, so stages reached before the screen exists
show as reached when it is first drawn.

**It gives way to tty1's text on the first of these triggers**, once; later triggers have no effect:

| Reason | Trigger |
|---|---|
| `reader` | A process reads from tty1: getty reading a login name, or bsh reading a command |
| `kd-text` | `KDSETMODE(KD_TEXT)` on tty1 (section 4.1's permission rule) |
| `key` | A key press on the keyboard; that key is consumed and not delivered |
| `display-taken` | A process takes the display (suite, probe and program panels, the desktop), or `KDSETMODE(KD_GRAPHICS)` on tty1; the process gets the screen |
| `panic` | A panic or fatal fault; the diagnostics screen takes the screen |
| `backstop` | 10 seconds after PID 1 starts |

- **Init issues `KDSETMODE(KD_TEXT)` on tty1 in `default` mode only**, immediately before it prints
  `[init] Boot script completed`. In `shell` and `console` modes it does not; the `reader` trigger hands
  over.
- A testing kernel (`tests` mode) keeps the splash until the backstop or the end of the run: there the
  `reader`, `kd-text` and `key` triggers have no effect.
- **The two read-backs (V2b).** The boot thread makes the first once the screen shows the whole shadow,
  preserving that sample when the render thread takes over. The second is made on the first boot or
  render pass where the stages reached, the bar's width and
  the cursor's phase each differ from the first's. When a trigger arrives after the boot has moved the bar
  past the first read-back's but before the second read-back, the hand-over waits up to 520 ms (half a
  blink and a pass) so it can still be made; it does not wait otherwise. The bar is the boot's progress,
  not the last frame drawn, so a trigger that arrives in the pass making the first read-back waits too.
- **A process taking the display waits for the splash (ARM64).** `sys_take_over_display` asks the
  splash to give way (`display-taken`) and blocks until the render thread has made its read-backs and
  handed over, at most 1000 ms, before the caller gets the display. On the GPU core only the render thread
  draws the splash, and init's desktop starts bwm before the splash's first frame. When the 1000 ms run
  out, the display is taken anyway and the kernel log gets one line, `[splash] display taken before the
  splash gave way: its read-backs were not done after 1000 ms`.

**Markers** (V2b lands the exact strings with its code and the stage catalog, replacing the stub in
`docs/boot-path.json`):

| Marker | Printed |
|---|---|
| `[splash] logo drawn: ` | Once, when first drawn, with the resolution, `S`, `k` and the badge's rectangle |
| `[splash] progress shown: ` | Once the bar and dots have been drawn, with the stage count |
| `[splash] logo read back: ` | The first read-back check, when it matched (section 8) |
| `[splash] progress read back: ` | A second read-back check that matched, made at a later stage count and the other blink phase, with both stage counts and bar widths; not printed when the counts or widths are equal |
| `[splash] logo read back differs: ` | Either check failed: fatal |
| `[splash] console took the screen: <reason>` | At the hand-over, in thread context |

**The `boot-logo` boot-path milestone** requires the four kernel stages (drawn, progress shown, read back,
progress read back) on both architectures. Its `shell` list requires those four and
`[splash] console took the screen: reader`, and its `default` list those four and
`[splash] console took the screen: kd-text`. A mode list replaces the architecture list, so each override
repeats the kernel stages, and neither override accepts another reason: a default boot that hands over only at
the backstop does not pass.

---

## 8. Read-back checks and switch logging

- **The read-back** compares the displayed pixels with the shadow, which must be byte-identical, and a set of
  probe pixels with the oracle: `expected_at` for the splash (a lattice of each 8th pixel over the logo
  block's bounding box, plus each pixel of one row through the B and one through the wordmark), and the font
  oracle for console cells. It reports the probe count, the mismatches (which must be 0) and the shadow's
  SHA-256. The render thread runs it; no part of it runs in interrupt context.
- **What is read** (V1): VRAM through the mapping on x86-64, GOP and VMware. On ARM64 QEMU and Parallels VirGL
  boots, the guest backing of the resource bound to the scanout, after a completed transfer and flush of each
  row checked; the check names that resource as the device reported it at the last `SET_SCANOUT` and the flush
  it read after, and fails when the backing read is not the bound resource's or the flush had not completed.
  Marker lines on those boots say `backing after flush`. Where the GPU core owns the display, the guest
  backing of the kernel's scanout target (`kernel/src/gpu/screen.rs`), after the core presented the whole
  screen and required that target to be the completed binding of scanout 0, filled with a poison and then
  transferred back from the device: what is read is what the device scans out. Marker lines say
  `backing after flush <n> of resource <id> bound to scanout 0, transferred back from the device`.
- **A switch logs** `[console] foreground ttyN (<source>)` (`key alt-f2`, `key ctrl-alt-f2`, `ioctl`, or
  `chvt`, which is a `VT_ACTIVATE` from a process whose command is `chvt`) once its acquisition completes,
  then the check's verdict: `[console] ttyN shown: read back identical; digest <first 16 hex digits of
  the shadow's SHA-256>; <ms> ms after the switch` or `[console] ttyN shown: read back differs: <first
  mismatch>; <ms> ms after the switch` (fatal). When a display owner or graphics mode takes ttyN's screen
  before the check reads it, the check compares no pixels and the verdict is `[console] ttyN shown: not read back:
  display ownership changed; <ms> ms after the switch`, which is not a difference. The time runs from the moment ttyN became the foreground
  to the verdict (plan Q25); `vt-switch/switch-readback` requires it under that case's 2000 ms. **A switch
  does not log screen contents:** terminals can show secrets, and serial and boot logs are retained.
- **`/proc/console/check`** (root only, mode 0400) is how a case or a metal script reads the screen. Reading it
  runs the check on the foreground VT and returns:

  ```text
  console foreground: tty3
  console display: <width>x<height> <what draws it>, font <S> (<w>x<h> pixel cells), grid <columns>x<rows>
  console logo scale: <k>
  console scanout: <what was read>
  console check: shadow and screen identical
  console oracle: cells=<n> mismatches=0
  console sha256: <64 hex digits>
  console palette: <96 hex digits>
  console ink: <n>
  console row: <text>
  ```

  with one `console row:` line per non-blank row of the foreground VT as drawn (no lines while it is blanked),
  top to bottom, trailing blanks removed, and `console check: shadow and screen differ at x=<x> y=<y>` when
  they differ. `console palette:` is the 16 colours the frame was drawn and checked in, red, green, and blue
  for each in SGR order, as `GIO_CMAP` returns them. `console ink:` counts the pixels of the grid's cells,
  outside the status panel, that read back in a colour other than colour 0; a blanked screen has 0.
- **`/proc/fbcon/check`** and its `fbcon check:` and `fbcon row:` lines stay on x86-64 until Metal 4's consumers
  move to `/proc/console/check`, in the same pull request that moves them (V1).

---

## 9. Keys

### 9.1 Default bindings

Key codes are the Breenix input ABI values the input core uses (V5). Either Alt key and either
Ctrl key counts; Shift and Super do not change a binding. Only a press (value 1) acts: repeats (value 2) of a
binding's key have no effect, and the release of a consumed press is consumed too.

| Chord | `keymaps(5)` action | On a text VT | On a graphics VT, no grab | Under a compositor grab |
|---|---|---|---|---|
| **Ctrl+Alt+F1 .. F8** | `Console_1` .. `Console_8` | Switch | Switch (section 4.4; refused while a `VT_AUTO` display owner holds) | **Reserved:** reaches the console and switches; the grab holder sees neither the press nor the release |
| **Ctrl+Alt+F9 .. F12** | (no action) | Consumed, no effect | Consumed, no effect | Reserved: consumed, no effect |
| **Alt+F1 .. F8** | `Console_1` .. `Console_8` | Switch | Delivered to the VT as input (`ESC` then the F-key's bytes) | Delivered to the grab holder |
| **Alt+F9 .. F12** | (no action) | Consumed, no effect | Delivered to the VT as input | Delivered to the grab holder |
| **Alt+Left / Alt+Right** | `Decr_Console` / `Incr_Console` | Previous / next VT, wrapping among allocated terminals | Delivered to the VT as input | Delivered to the grab holder |
| **Shift+PageUp / PageDown** | `Scroll_Backward` / `Scroll_Forward` | Scroll the view (1.6) | Delivered to the VT as input | Delivered to the grab holder |

- A switch key for an unallocated spare is consumed without switching.
- A text VT is one in `KD_TEXT`. A switch key that acts is consumed: no VT sees it as bytes.
- Ctrl+Alt+F1..F12 are reserved so that applications keep Alt+Fn, and so that raising `VT_COUNT` later takes
  no shortcut from an application.
- The foreground VT owns the keyboard: its line discipline gets the bytes, Ctrl+C signals its foreground
  process group, and Caps Lock state is kept per VT.
- **Choices this table leaves open (V5).** Alt+Left and Alt+Right act only without Ctrl, and Shift+PageUp and
  Shift+PageDown only without Ctrl or Alt; with them, those keys send their bytes (section 5.5), Alt first
  adding `ESC`. A repeat of a key delivered as input sends its bytes again. A key that acts, the splash's
  ending press included, sends no bytes. Num Lock is one state for the console, off at boot: with it off the
  keypad's digit keys send the navigation key each is labelled with (keypad 5 sends no bytes), with it on
  their digits. Scroll Lock toggles only its LED. A key's switch is requested by the render thread, not in the
  interrupt that reported it; a second switch key before that request is made replaces the first, and Alt+Left
  and Alt+Right count from the terminal the first named.

### 9.2 Grabs

The compositor's grab (window-manager `input-core`, GUI plan section 5.4) takes key events from the console
consumer, except the reserved chords above. **A grab is effective only while the grab holder's VT is the
foreground:** when its VT is released, the input core sends the grab holder releases for each key it holds
and delivers it no further events until its VT is acquired again, when the grab resumes with pressed state reset;
meanwhile key events go to the console consumer for the foreground VT. V5 builds the routing point in the
input core's first slice (`kernel/src/input/mod.rs`): it marks an event reserved when it is a Ctrl+Alt+F1..F12
press, or a repeat or release of such a press whatever modifiers are held by then, and the console acts on
that mark. The grab itself, and the case that measures the reserved chords under it
(`window-manager/input-core/grab`), belong to the window-manager effort.

### 9.3 Loadable text keyboard (K12)

The requests use the VT descriptors and resolution in §4.1. See
[ioctl_list(2)](https://manpages.debian.org/buster/manpages-dev/ioctl_list.2.en.html) for request
numbers and [ioctl_kd(2)](https://man7.org/linux/man-pages/man2/ioctl_kd.2.html), the keyboard
part of [ioctl_console(2)](https://man7.org/linux/man-pages/man2/ioctl_console.2.html), for modes
and layouts. The shared Rust definitions are in `libs/libbreenix/src/kd.rs`. Integers are native
endian. An invalid pointer gives EFAULT and an invalid value gives EINVAL.

| Get / set | Numbers | Wire object in field order |
|---|---|---|
| KDGKBMODE / KDSKBMODE | 0x4B44 / 0x4B45 | Get writes an i32. Set takes the mode by value. |
| KDGKBMETA / KDSKBMETA | 0x4B62 / 0x4B63 | Get writes an i32: `K_METABIT` 3, where Meta sets the high bit, or `K_ESCPREFIX` 4, where it sends Escape first, as at the start. Set takes it by value. |
| KDGKBENT / KDSKBENT | 0x4B46 / 0x4B47 | `kbentry` has table u8, keycode u8, action u16. Get takes the first two fields as input. |
| KDGKBSENT / KDSKBSENT | 0x4B48 / 0x4B49 | `kbsentry` has a zero-based function u8 followed by 512 bytes including a mandatory NUL. Get takes the function as input. |
| KDGKBDIACR / KDSKBDIACR | 0x4B4A / 0x4B4B | `kbdiacrs` has count u32 followed by 256 triples of u8 (accent, base, result). At most 256 triples are live. Set replaces the whole table. |
| KDGETKEYCODE / KDSETKEYCODE | 0x4B4C / 0x4B4D | `kbkeycode` has scancode u32, keycode u32. Get takes the scancode as input. |

**Authority.** The older [console_ioctl manual](https://manpages.debian.org/unstable/manpages/console_ioctl.4.en.html)
lists EPERM for insufficient permission. It does not assign privileges per KD operation.
Breenix allows reads with a live VT descriptor. Writing the shared map, strings, accents or scan
assignments requires effective UID 0 because they affect other users' terminals, including login.
KDSKBMODE requires that privilege or the descriptor's VT as the caller's controlling terminal.
Revocation and spare retirement restore XLATE and clear a pending accent. A mode setter that
loses its VT lifetime during authorization fails with EIO. A nonblocking terminal that refuses
a function string byte receives no further bytes of that expansion. PTYs reject the requests
with ENOTTY.

**Modes and scan positions.** Each VT starts in K_XLATE (1). It emits Latin-1 bytes, dropping
characters outside that range. K_UNICODE (3) encodes characters as UTF-8. Strings remain byte
strings. K_OFF (4) suppresses input. K_RAW (0) sends PC set-1 make and break bytes before scan
remapping. USB events use the same positions as PS/2. See the character tables under INT 09h in
[Phoenix, System BIOS for IBM PC/XT/AT Computers and Compatibles](https://bitsavers.org/pdf/ibm/pc/ps2/bios/System_BIOS_for_IBM_PC_XT_AT_Computers_and_Compatibles_198908.pdf#page=180)
and the [Scan 1 make table](https://learn.microsoft.com/en-us/windows/win32/inputdev/about-keyboard-input#scan-codes)
for the GUI keys. Positions 1–88 map to themselves and are fixed. Breenix encodes an E0 position
as its make byte plus 128 when indexing the table. On the wire the E0 prefix precedes the make
byte, with bit 7 of the latter set for release. Unrepresented keys have no RAW output and keep
their input keycode in other modes. Positions 89–255 can map to any u8 keycode, with 0 meaning
unassigned. K_MEDIUMRAW (2) sends the mapped keycode with bit 7 set for release. For 128–255
Breenix sends a make/release marker (0 or 128), then the high and low seven-bit groups, each with
bit 7 set. Keyboard bytes still pass through termios. Serial and the desktop bypass this map.

**Actions.** These u16 values belong to Breenix. Symbol spelling, modifier weights, function
numbers and the plus prefix follow [keymaps(5)](https://man7.org/linux/man-pages/man5/keymaps.5.html).
The map has 256 tables. The table index is the sum of active modifier weights. The original physical
Ctrl+Alt+Fn chord takes precedence over scan translation, the map, grabs and the five keyboard modes.

| Value (hex) | Meaning |
|---|---|
| 0000–D7FF, E000–FFFF | A Unicode scalar, including U+0000 |
| D800 | VoidSymbol (K_HOLE), no action |
| D801–D808 | Shift, AltGr, Control, Alt, ShiftL, ShiftR, CtrlL, CtrlR with weights 1, 2, 4, 8, 16, 32, 64, 128 |
| D810–D812 | Caps_Lock, Num_Lock, Scroll_Lock |
| D820–D823 | Decr_Console, Incr_Console, Scroll_Backward, Scroll_Forward |
| D830–D837 | Console_1 through Console_8, subject to allocation |
| D900–D9FF | F1 through F256, thus F31 is D91E |
| DA00 + byte | Dead accent, e.g. dead_circumflex uses 5E |
| DB00 + byte | Latin-1 letter (`+a` etc.). Caps Lock toggles the Shift bit for lookup. |
| DC00 + byte | Meta byte, prefixed by ESC |
| DD00 + keycode | Breenix built-in US action for the named input key under the current modifiers, including keypad and navigation |
| DE00–DEFF | F1 through F256 prefixed by ESC for a nonempty string |

Other surrogate-range values are invalid. A physical modifier uses its plain binding. Extra
modifiers on ordinary keys retain the press action until release. Both Alt keys initially mean
Alt. The initial F1 through F12 strings are in §5.5. Others start empty. An accent waits on its
VT for the next character. The first matching Latin-1 pair gives the result. Otherwise the accent
and base are emitted separately, except that Space or the same accent emits the accent alone.
Changing mode cancels composition.

A writer copies the active tables into the inactive bank after its last reader leaves, edits the
copy and publishes the bank index atomically. A key pins and validates one bank for lookup, then
releases it before delivery. Neither locking nor heap allocation is part of translation.
The four `text` keyboard cases use `/dev/uinput` on tty2. The parent saves the settings before
the child runs and restores the changed objects after the child exits or times out.

---

## 10. Host-injected keys (`HOSTKEY`)

A case that needs a real key from outside the guest asks for it on serial, the launcher injects it, and the
case reads its effect back in the guest. The host key is the input; the in-guest read-back is the evidence.

- **The request** is a suite record, written like VALUE and WAIT (one write starting with a newline, through
  a `breenix_suite::suite` helper, between the suite's START and DONE):

  ```text
  SUITE console HOSTKEY <category>/<case> seq=<n> keys=<chord>[,<chord>...] [ticket=<u64>]
  ```

  `breenix_suite::suite::hostkeys(chords)` emits the record and returns its sequence;
  `hostkey_method()` exposes the declaration. The helper rejects an absent method
  or a chord containing a declared missing key. Sequence ranges are reserved in
  the parent before each case forks, and `--hostkeys` is retained across a suite sequence.

  The optional `ticket` correlates an acknowledged request with its guest case.
  HOSTPOINTER records likewise allow a trailing `ticket=<u64>` after `wheel=<n>`.
  A ticket is transport metadata; it cannot replace the case's read-back or result.

  The acknowledged helpers open an independent `/dev/input/events` observer before
  emitting a native-device request. Keys complete after the requested presses
  and releases; absolute motion completes after a matching complete motion batch and
  pointer-state observation. The returned guest timestamp anchors the delivery bound.
  The serial host channel instead retains its correlated ticketed ACK. Native
  keyboard/tablet transports do not need to synthesize serial ACKs.

  `seq` increases across the run, so a launcher that sees a line twice (a serial replay) injects it once. A
  chord is modifiers and one key joined by `-`: modifiers `ctrl`, `alt`, `shift`, `super` (left keys) and
  `rctrl`, `ralt` (right keys); keys `a`-`z`, `0`-`9`, `f1`-`f12`, `left`, `right`, `up`, `down`, `pageup`,
  `pagedown`, `home`, `end`, `insert`, `delete`, `enter`, `tab`, `backspace`, `esc`, `space`, `capslock`.
  Each chord is pressed in order (modifiers first, then the key) and released in reverse; chords are sent in
  order.
- **The launcher** watches the serial for HOSTKEY records of its run and injects each within one second: QMP
  `send-key` on ARM64 and x86-64 QEMU, `prlctl send-key-event` on Parallels, and the result of the VMware VNC
  spike on VMware (Q5, recorded here by V6). It logs each injection in its own records, not on the guest's
  serial. The x86-metal boot loop uses the shared serial host channel
  (`kernel/src/input/host.rs`), under E21 ruling W1: suite input enters the same kernel-owned virtual devices
  on both x86 and ARM. A suite target declaring `hostkeys` creates a host keyboard and absolute pointer.
  The serial transport accepts `BXKEY <report>[,<report>...]` and numbered
  `BXKEY @<sequence:16 lowercase hex>:<crc32:8 lowercase hex> <reports>` lines. Each report is the same
  eight-byte HID boot keyboard report; `hid_boot/report.rs` decodes it into shared input-core key events.
  CRC-32 covers the sixteen sequence digits, one space and the report text. Numbered sequences start at one;
  a retransmission is acknowledged with `BXKEY_ACK <sequence>` without delivering it twice. An invalid,
  out-of-order, busy or full-queue packet is refused without advancing sequence or acknowledging it.
  The bounded channel admits a whole line before acknowledging it; decoding, stream/console delivery and
  ACK output run in the input task; receive interrupts only admit packets. With no compositor reader, the console
  keymap consumes this keyboard as it does any other. x86's serial task and ARM's PL011 receive path call
  the same `host::serial_line`; the PL011 path is built but unbooted. The attached USB keyboard's production
  completion path is exercised separately by the USB milestone and the input replay control, not by HOSTKEY.
  `BXPTR` uses the same channel and is specified in [input.md](../gui/input.md).
- **The launcher declares its path before the suite starts**, so a case knows what to expect: QEMU passes
  `-fw_cfg name=opt/breenix/hostkeys,string=<method>[;missing=<key>,...]`, the disk launchers write the same
  value as a `hostkeys` field of `/etc/breenix/boot-target`, and the kernel passes it to the suite as
  `--hostkeys <value>` beside `--case`. `missing=` names keys the path cannot send; QEMU, Parallels and VMware
  declare no missing keys. V6 owns the declaration, the runner's argv,
  the kernel's forwarding and `scripts/suite-verdict.py`'s acceptance of HOSTKEY records.
- **A case fails, and does not skip,** with `no host key path` when no method was declared, with
  `no host key path for <chord> on <method>` when a key it needs is missing, and with
  `host key seq=<n> not received within <ms> ms (<method>)` when the effect does not arrive in time. A case
  waits on its effect (usually `VT_WAITACTIVE` in a child bounded by `case_ms_left()`), then reads back.

### V6 backend findings

On Parallels 27.0.3 the watcher (`prlsdk`) calls the Parallels Virtualization
SDK that ships inside Parallels Desktop, through its published C API. Keys are
Parallels virtual key codes (`PRL_KEY`, `PrlKeys.h`), sent one event at a time
with `PrlDevKeyboard_SendKeyEventEx`; `prlctl send-key-event` takes the same
codes but refuses a bare extended scancode, and its JSON batches lost a
chord's releases in 1 of 20 chords in one probe VM. A probe boot of V7's USB
keyboard showed the reports: Left (usage 0x50), Right (0x4F), Page Up (0x4B),
Page Down (0x4E), Home (0x4A), Shift+Page Up as modifier 0x02 with 0x4B,
Alt+Left as 0x04 with 0x50, and the GUI, right Ctrl and right Alt modifier
bits. That is the extended-key route #1791 asked for.

**VMware spike (Q5):** the earlier Fusion probe reported an RFB handshake,
framebuffer updates and accepted key events after enabling the built-in VNC
server, but no observed guest key effect. The guest reported
`XHCI command IRQ unavailable`. This is transport evidence only, predates the
final HOSTKEY format, and is not a successful VMware keyboard self-test.
For current console suite boots, `run.sh` enables Fusion's VNC server on a free
port bound to `127.0.0.1` with `RemoteDisplay.vnc.ip`, declares the VNC key path
in the guest boot target and starts the serial key watcher. This also applies
when console appears in a multi-suite list. `BREENIX_VMWARE_VNC_PORT` overrides
the selected port and can enable VNC for other boot modes. The server is
unauthenticated and remains bound to loopback, so console suite boots assume
a trusted local host: any local process can send guest input through that server.
It stops with the owned VM, and cleanup reaps the watcher's recorded PID.
Relative pointer motion remains a VMware host limitation: with the absolute
tablet disabled, Fusion's VNC path supplies the USB mouse's buttons and wheel,
but supplies no motion (the launcher records this limitation beside its
`BREENIX_VMWARE_POINTER=relative` configuration).

---

## 11. Userspace

- **`chvt N`** (V4u): opens `/dev/tty0`, calls `VT_ACTIVATE(N)` then `VT_WAITACTIVE(N)`, and exits 0. It exits
  1 with `chvt: <error>` on stderr when a call fails or `N` is not a number.
- **`getty <tty>`** (V4u): `getty tty3` opens `/dev/tty3`, calls `setsid` and `TIOCSCTTY`, and runs C4's
  prompt and checks. Without an argument it uses `/dev/tty1`. It is agetty under its older name, from
  `userland/crates/bu-login`, with agetty's options.
- **`init console`** starts a getty on tty1 through tty6, each respawned independently with
  C4's rate limit. While root has a password, the one on tty6 runs sulogin(8) in place of login(1), and asks for that alone. **`init shell`** keeps bsh on tty1, as the leader of a session that tty1 controls, and
  starts no process on tty2 to tty6, so `VT_OPENQRY` answers 2. **`init` (default mode)** issues `KDSETMODE(KD_TEXT)` on tty1 as section 7 says.
- The `getty` cases replace `/etc/passwd` and root's `/etc/shadow` entry on their disposable
  disk copy with per-run random SHA-512-crypt credentials and `/sbin/suite-console` as root's
  session-witness shell. They restore the original files (or absence) on normal completion.
  A deadline kill prevents `Drop` restoration: the retained writable image can still contain
  these credentials. HOSTKEY records disclose the password in the retained serial log; treat
  that image and log together as disposable test artifacts; do not use the image as an installed system.
  No distributed image ships a known password.
- `getty/logout-reacquires` and `getty/independent-sessions` each have a named 30-second
  allowance: two logins require about 39 host keys and two SHA-512-crypt verifications;
  logout also waits for init's one-second respawn delay. Other cases keep the default limit.

---

## 12. The suite

`docs/suites/console.json` lists the cases; `/sbin/suite-console` runs them. Each category is one effort
milestone's measure, built by the lane named here:

| Category | Milestone | Lane |
|---|---|---|
| `screen` | `screen` | V1 |
| `emulation` | `emulation` | V3 |
| `vt-devices`, `vt-switch`, `scrollback` | `virtual-terminals` | V4 (the scrollback view keys with V5) |
| `chvt`, `getty` | `chvt-getty` | V4u |
| `keys` | `keyboard` | V5, with V6's host keys and, on Parallels and VMware, V7's USB keyboard |

`keys/alt-left-right-wrap` and `keys/shift-pageup` are scored on Parallels like
the other cases, through the `PRL_KEY` path above (#1791).

- **Until its layer exists, a case fails naming it:** `missing <layer> (<lane>): <what the kernel answered>`.
  The suite asks the kernel each time: `/proc/console/check` for the screen layers, and `VT_GETSTATE` on
  `/dev/console` for the terminal layers. Once the kernel answers, a case whose check has not been written yet
  fails saying so. No case skips. A lane writes a case's check from this contract in its own commit, before
  the implementation it measures.
- **The suite takes the display only after its last case** (Q17), so its cases run on the console itself.
  That
  is the `Suite::defer_display()` runner option, supplied by D0 and enabled by the console skeleton. The runner
  neither takes nor maps the display and draws no panel during cases; it opens the display for the final panel
  after the last case. Before the first case it ends the splash with `KDSETMODE(KD_TEXT)` on tty1 and waits
  until `/proc/console/check` no longer reports the splash (V2b). Other suites keep their live panels.
- The suite is `timingSensitive`: its cases wait on switches and on host keys.
