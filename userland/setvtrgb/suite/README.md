The reference reads the colour file before it looks for a console, so the
captured cases cover the file forms and each refusal without one: a missing
file, an empty file or standard input, decimal rows that are short, long,
unterminated, or hold something other than a number, and hexadecimal files
with a bad colour, a gap, a missing #, or too few colours. The decimal,
hexadecimal, and vga cases read a good file and then find no console.

The suite is privileged, because btest runs `BTEST_UNPRIVILEGED` only in
one and refuses a suite that sets `BTEST_ROOT` on some cases alone. Every
case sets `BTEST_ROOT`. `not-console` runs as root and is refused by the
named device; every other case runs as the btest account, with no
supplementary groups, so the good files find no console the account may
change, and a refused file never reaches one. bcapture ran those cases as
user 65534. On a host every case runs as the invoking account (`run
unprivileged` in `hosts.tsv`), as each ends before any privileged call.

The reference's messages swap the words: "Invalid value in field 1 in line
3" names the row as the field and the value's position as the line.
setvtrgb keeps those words.

What the reference sends for a good file was observed by running it in the
same image with PIO_CMAP answered by a stand-in console, a preloaded library
that records each request and its record, as Breenix's
docs/console/requests-capture.txt describes. The host tests in
`src/tests.rs` hold the 48-byte records it sent (red, green, and blue for
each colour in turn) for decimal and hexadecimal files and for vga, how a
decimal value keeps its low byte, and how the hexadecimal form reads its
pairs. Loading the colours needs a console and root, so those cases are host
tests only.

Usage text, which bcapture does not record, and the version line, which is
Wonderland's own, are host tests in `tests/cli.rs`, with the command lines
the reference answers with its usage (no operand).
