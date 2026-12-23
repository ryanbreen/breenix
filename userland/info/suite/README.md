The manuals in the fixture were written for the suite: `tea`, with a table of
nodes, an index, and a footnote; `snack`, without a table; `split`, in two files
with an anchor in the second; and three that are compressed.

The cases on a terminal read a window of 14 rows and 60 columns. Each wait names
the line that the cursor is on, because the reference draws the text, the mode
line, and the cursor one after the other. The first key waits for the first
page, or the terminal echoes it.

The reference sets the terminal's literal-next character to byte 255. macOS and
FreeBSD use that value for "disabled", and breplay prints 0 for it, so
`hosts/macos` and `hosts/freebsd` hold the same goldens with that one field
changed.

Observed, and followed:

- When the output is not a terminal, the nodes in the menus are printed too,
  each once and in the order of the menus. An index's menu is not followed. `-o`
  prints only the node, unless `--subnodes` is given.
- Without a word, only the first `dir` file on the path is printed. On a
  terminal, the menus of all of them are shown.
- A word that is no menu entry prints the last node that was found, and then the
  error, with status 1. `(manual)node` with no such node prints only the error,
  with status 0, and so does an output file that cannot be made.
- `-w` puts `./` before a path that is relative, and prints nothing for a manual
  that is not found, with status 0.
- Moving the cursor past either end of a node, by line or by character, goes on
  to the next node or the one before.

Scrolling is covered by host tests in `src/reader.rs`, with the positions that
the reference showed for the same number of lines. It scrolls by asking the
terminal to move lines, and btest's terminal shows cells left over from that, so
its screens could not be captured. The keys for `--vi-keys`, which the manual
does not list, were read from the reference's help window.

Different on purpose, and covered by host tests in `tests/cli.rs` unless another
place is named:

- With no `dir` file, the reference prints nothing, with status 0. Wonderland
  says that there is none, with status 1.
- `--index-search` prints the node that the entry names when the output is not a
  terminal. The reference prints the whole manual.
- `-a` prints every manual with the name, and follows the words, `-n`, `-O`, and
  `--index-search` in each of them. When several manuals match, the reference prints
  the first one from its top, whatever the words.
- `-a -w` prints each file once. The reference prints a file twice when its
  directory is relative.
- The welcome line, the help page, and the head of the merged `dir` page are in
  Wonderland's own words, so no case has them on its screen.
- When it quits, the reference clears the last line of the screen that was there
  before, and leaves the cursor on it. Wonderland leaves that screen as it was,
  so the cases do not compare it.
- `-v`, `-x`, `-R`, `--init-file`, `--restore`, `--dribble`, `--speech-friendly`,
  counts before a command, and more than one window are not provided.
