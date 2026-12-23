The fonts and tables were made for this suite. They cover both forms of PC
Screen Font, with 256 and 512 glyphs, with and without a table, with sequences,
12 pixels wide, and with a header longer than 32 bytes. The output fonts are
compared byte for byte through the tree.

The reference's messages about a damaged font or a line of a table carry its
source location, as in "ERROR psffontop.c:287 kfont_read_psffont:"; ours leave it
out. Those cases are host tests: the parsers' in `crates/bu-psf/src`, and the
messages' in `tests/cli.rs`. The usage line and the version line are there too,
because bcapture does not record usage text and the version is Wonderland's own.
The reference answers -V with its version, and takes --help, --version, and -h
for operands. Ours answer all four when one is the only argument.

-it with -ot is refused even when the font has a table (`replace-and-get`), which
is what the reference does, although its manual does not say so.

An output that is also an input, by the same name, a link, or a standard stream, is
refused before anything is emptied. So are two new outputs whose names are one file, or
cannot be compared, before either is made. The host tests in
`crates/bu-psf/src/tool.rs`, `tests/cli.rs`, and psfstriptable's `tests/cli.rs` hold
this.
