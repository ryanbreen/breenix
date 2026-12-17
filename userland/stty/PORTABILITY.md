# Terminal modes by host

The input, output, control, and local flag tables are in bu-sys's
`src/os/linux.rs` and `src/os/macos.rs`. Breenix uses its own TCGETS
encoding in `src/breenix.rs`. A mode missing from a host table gives
an invalid argument diagnostic before the command publishes changes.

| Host | Modes unavailable from the other table | Reason |
| --- | --- | --- |
| macOS | `cmspar`, `iuclc`, `olcuc`, `xcase`, `lcase`, `LCASE`, and `swtch` | No mark/space parity bit, case translation flags, or switch character in the native terminal interface. The translation groups require the missing flags. |
| macOS | Nonzero `line` | The native termios record has no line discipline byte. |
| Linux | `altwerase`, `mdmbuf`, `dsusp`, and `status` | No alternate word erase or carrier flow control flags, delayed suspend character, or status character in the Linux table. |
| Linux | `7200`, `14400`, `28800`, and `76800` | No corresponding standard baud selector in the Linux table. |

The PTY driver can reject a setting even when the serial interface
defines it. Linux PTYs retain eight data bits, keep the receiver
enabled, and clear parity enable. A request that changes another flag
can succeed partially. The command compares the resulting attributes
with both the requested and original records.

## Measurements

On arm64 macOS 27.0.1 (26A434), the probe used a fresh PTY and
`/bin/stty` to set and clear each named flag. It compared the four
words from `tcgetattr`, selected the numbered fields in turn, and
assigned a single asterisk to each control character to locate byte 42.
The Mac uses 255 for a disabled character. Tab expansion uses bit 4,
separate from the two delay bits. The external processing operation
and its observed values are recorded in the macOS table.
The manual references are stty(1), termios(4), tty(4), and ioctl(2).

On arm64 Linux 7.0.14, `bcapture --linux` ran coreutils 9.7-3 in the
image identified by `suite/golden/ORACLE`. Each row in bu-sys's
`tests/linux-stty.txt` records one operand on a fresh 24 by 80 PTY.
The result is the four hexadecimal flag words from the after record,
or the control word for a speed. The `chars` capture supplies the
control indices. See termios(3), open(2), and tcsetattr(3).

The macOS stdout variants describe the native flag list and save data
for the runner's initial PTY. Its initial words in native order are
`300:3:b00:5cf`. Both speeds are 38400 (hexadecimal 9600). The save
format appends those speeds and the 20 native character slots.
Linux and Breenix encode the speeds in the control word and use 32
slots. Restore a saved record on the host that produced it.
