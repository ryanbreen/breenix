# macOS PTY expectations

On ARM64 macOS 27.0.1, the system `stty` set modes on fresh private PTYs.
The `breplay` test `replay_native_settings` reads the master after the
change. The field names come from termios(4), stty(1), and cfgetospeed(3).
The record uses the output and control words of the shared Linux captures.

| Input | Observation with system `stty -g` | Replay word |
|---|---|---|
| `tabs`, `-tabs`, or `tab3` | Output 3, 7, or 7 | 5, 1805, or 1805 |
| `tab1` or `tab2` | Output 403 or 803 | 805 or 1005 |
| `cr1`, `cr2`, or `cr3` | Output 1003, 2003, or 3003 | 205, 405, or 605 |
| `cs5`, `cs6`, or `cs7` | Control 4b00 becomes 4800, 4900, or 4a00 | 8f, 9f, or af |
| `evenp` or `oddp` | Control 4b00 becomes 5a00 or 7a00 | 1af or 3af |
| `parenb` or `-cread` | Control 4b00 becomes 5b00 or 4300 | 1bf or 3f |
| `9600` or `0` | Both speeds change from 38400 to the requested rate | bd or b0 |

Flag words are hexadecimal. The observation started with `38400 tabs cs8
-parenb -parodd cread cr0` on a new PTY. The runner starts without HUPCL.
The parity group requests even parity and seven bits. The eight successful
control cases require status 0, empty stderr, and the measured state.

The system command rejected `cmspar`, `iuclc`, `olcuc`, `xcase`, `swtch ^H`,
`lcase`, and `LCASE` with status 1 and unchanged settings. These cases keep
the original argv and require the command's exact invalid-argument diagnostic,
status 1, and unchanged PTY. The error text follows the shared `invalid` case.

For `controls`, the numeric EOL byte ff is the macOS disabled character
(bu-sys `screen_modes`), represented as `0` in the replay record.
For `restore`, the input comes from the native `save.out` capture, including
both speeds and the native character slots. The expected result stays shared.
