# bu-screen

Use one terminal owner per process. Open `Terminal::open()?` before
`Screen::new(std::io::stdout().lock(), true)?` so the screen drops first.
Both guards restore state on return, including error returns. The input
guard uses stdin if it is a tty and opens /dev/tty otherwise, leaving the
original pipe with the caller. It applies full raw mode. The saved termios
is also restored at normal process exit and on catchable termination and
job-control stops. Return normally to let the display guard leave the
alternate screen. SIGKILL and SIGSTOP cannot run cleanup.

Use `Terminal::open_in(InputMode::Cbreak)` for single keys with the
terminal's interrupt, quit and suspend characters active. This is the
mode for watch. `InputMode::Prompt` preserves the terminal's line-ending
translation for top and the built-in dmesg pager. Both modes keep ISIG
on across resume.
Use full raw input only when the program interprets the control bytes
itself. The profiles follow termios(3) and the watch and top PTY captures.

The built-in descriptions live in `entry`. Full-screen sessions reject
`TERM=dumb` and use the usual xterm sequences for unlisted terminals.
This fallback is local to the screen. tput can also use its installed
compiled entries.

* `Terminal::window()` reports physical rows and columns with the same
  fallback geometry, ignoring environment overrides.
* `Terminal::size()` returns (rows, columns) from the output window.
  Positive LINES and COLUMNS override the corresponding dimension.
  Missing dimensions default to the btest geometry of 24 by 80.
* `Terminal::wait(duration)` reports one `Event`. Key carries a raw byte.
  For decoded keys keep a `Decoder` and call `read(&mut tty, duration)`.
  It waits up to 50 ms for an Escape prefix, distinguishes CSI and SS3,
  and delivers bracketed paste as one byte vector. A shorter caller
  deadline leaves the prefix pending. Timeout
  uses a monotonic deadline. Eof is reported once, then the descriptor is
  excluded. Indefinite key waits still return Eof after closure. Resize means SIGWINCH arrived. Query size again before drawing.
  Signal carries INT, QUIT, HUP or TERM so the caller can return cleanly.
  On Suspend call `screen.suspend(&terminal, prompt)?` to restore the tty
  before stopping and repaint after continuation. Call `invalidate()` on
  resize even if the dimensions are unchanged.
  A 100 ms poll ceiling bounds the gap
  between checking a flag and entering the kernel.
* `Screen::new(writer, color)` selects the xterm alternate screen. Color
  enables palette setup and a frame reset. `bell()` requests BEL on the
  next draw.
* `Screen::primary(writer, color)` draws on the normal screen. On suspend
  and drop it advances below the last displayed row, scrolling if needed.
  Resume repaints on the same screen. `top` uses this mode so the final
  frame stays visible. `watch` uses `new` to restore the prior contents.
* `cursor(row, column)` and `scroll_region(top, bottom)` use one-based
  coordinates. `bracketed_paste(true)` enables paste until disabled or
  the screen closes. `columns(bytes)` measures styled text in cells.
* Keep one `Prompt` per history. Pass decoded keys to `edit` and redraw
  `line()` at the prompt, positioning the cursor at the label width plus
  `column()`. Enter returns the completed bytes and starts a new line.
  Up and Down recall history and restore the draft. Handle Escape and
  signals in the caller. Paste converts controls to spaces on this line.
* `draw(rows, columns, &lines, prompt)` takes positive dimensions and
  pre-clipped byte rows without newlines. Sanitize untrusted controls
  first. SGR styling must be self-contained within a row. The first draw
  and dimension changes clear the display. Later draws rewrite changed
  rows and erase shortened tails. Prompt leaves the cursor after the
  message. Otherwise it parks in the bottom right corner.

The interface follows termios(3) noncanonical input, poll(2),
ioctl_tty(2), terminfo(5) and console_codes(4). The xterm byte sequences
are checked against the Linux captures in the watch suite.
