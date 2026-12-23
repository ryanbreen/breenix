The reference is a shell script, whose text was not read. It leaves a terminal
that is not a virtual console alone, and the captured cases show that for
standard input that is no terminal, whatever the operands. On a terminal of
another kind the message names it, as in "/dev/pts/0". That name changes from run
to run, so the names it takes and skips are host tests in
`crates/bu-keyboard/src/unicode.rs`.

What it does on a console was observed by replacing, inside the container, the
commands it runs with ones that record their arguments: it sets the keyboard mode,
converts the keymap, sets iutf8, and runs setfont with the font and, after -u, the
map. unicode_start makes the same changes itself, except that it leaves the keymap
alone. Its manual page says so. With three operands on a console, the reference
makes the changes, prints its usage, and exits 0; ours prints the usage, changes
nothing, and exits 64.

The reference treats --help and --version as fonts. Wonderland's own are host
tests in `tests/cli.rs`.
