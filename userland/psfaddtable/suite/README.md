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

Two results differ from the reference on purpose, and are host tests:

- A character listed after a sequence. The format ends a sequence only at the
  next one or at the end of the glyph. The reference writes such a character
  where it was listed, and then reads it back as part of the sequence. Ours
  writes a glyph's characters before its sequences.
- A range of glyphs with nothing usable after it, as in `0-1` or `0-1 65-66`. The
  reference exits 1 without a message. Ours says that a Unicode range is needed
  and exits 65, as both do for `0-1 U+0041`.

An output that is also an input, by the same name, a link, or a standard stream, is
refused before anything is emptied. The host tests in `crates/bu-psf/src/tool.rs` and
psfstriptable's `tests/cli.rs` hold this.
