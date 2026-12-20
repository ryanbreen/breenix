# libvt provenance (ruling DEV-560(2), Q4)

20 Dec 2026. Tree: origin/main at 8df3b1da (#4272 merged).

DEV-560(2) Q4 relicenses `libs/libvt` under MIT OR Apache-2.0 and moves it to
Wonderland, after a provenance read confirms that it is our own clean-room code.
This document is that read.

**Verdict: stopped, not relicensed.** The read found one sign of copying, as
the brief defines it: the 8-entry base ANSI palette in `src/lib.rs` has the
same eight values, in the same slot order, as the default dark-theme ANSI
palette of the VS Code integrated terminal. The brief says to stop and report
on any such sign, so libvt's license is unchanged by this document. Everything
else in the crate reads as our own code, written from interface documentation.
The decision in "What is needed" below is the coordinator's or the operator's.

## Files

At 8df3b1da the crate has six tracked files:

| File | Lines | What it is |
|---|---|---|
| `Cargo.toml` | 10 | Manifest. No `license` field, so the repository's root license applies. One dependency, bu-locale. |
| `Cargo.lock` | 14 | Lock file, path packages only. |
| `src/lib.rs` | 1,046 | The emulator: cell grid, parser, screen editing, modes, replies, scrollback, and the RIS unit test. |
| `tests/conformance.rs` | 320 | Table-driven conformance rows (input bytes, expected screen, cursor, and attributes). |
| `tests/scrollback.rs` | 41 | Scrollback retention and view tests. |
| `tests/vt_scripts.rs` | 65 | Scripted terminal screens. |

## Who wrote it

34 of the 34 commits that touch `libs/libvt` have the repository owner as
author (`git log --format=%an -- libs/libvt`). The co-author column comes from
each commit's trailer, and a dash means that its trailer names no model. PR
numbers are from `gh api repos/<owner>/breenix/commits/<sha>/pulls`.

| Period | Commits | PR | Co-author | What came in |
|---|---|---|---|---|
| 13 Feb 2026 | acf1f022 | #211 | Claude Opus 4.6 | The first terminal grid, in `userspace/programs/src/bwm.rs`: the `Color` values, the `ANSI_COLORS` table, `Cell`, and a small ANSI state machine. |
| 9 Mar 2026 | 5efde89c | #251 | Claude Opus 4.6 | The grid moves into bterm. |
| 9 Nov 2026 | a2d0d78b to 2293944e (22 commits) | #2832 | GPT-6.1 Sol | Check-first tests pin bterm's behavior, the grid is extracted into `libs/libvt` (0f4e333a), and then character decoding, screen editing, modes, attributes, replies, key encoding, scrollback, clipboard paste, and scripted screens are added. |
| 11 to 12 Nov 2026 | be83e114, c6b13fac | #2888, #2898 | GPT-6.1 Sol | Selection and copy. |
| 16 Dec 2026 | e742a6e1, 4d179ce2, 71b7e7cc | #3906 | - | Wide cells, undecodable bytes kept as raw bytes, and driving PTY suites through libvt. |
| 16 Dec 2026 | 4dc08131, c2ba602d | #3913 | - | XTWINOPS 14 and 18 replies for record and replay. |
| 17 to 18 Dec 2026 | b6252122, 3d91bf63 | #4031, #4077 | Claude Code (3d91bf63) | Stable-Rust build, and the combining table's input moved into `userland/data/unicode`. |
| 18 Dec 2026 | a76a97af, 84a3f189, 75ab9003 | #4112 | Claude Opus 5.5 (two of three) | RIS (`ESC c`). |

## What it was written from

The commit messages and comments name these references, and no others:

- **XTerm Control Sequences** (`ctlseqs`, invisible-island.net), cited in
  e0b52f13, f23bb36d, and 354b8aad as interface documentation for tab stops,
  DECAWM, pending wrap, alternate screen 1049, IND/RI, IL/DL, and DECSC. 354b8aad
  records that xterm's license (MIT/X Consortium) was checked, and 3 of those 3
  messages say that no implementation source was copied.
- **ECMA-48 and the VT100** for RIS (the comment on `reset`).
- **The PTY window-size convention** (`TIOCGWINSZ`, 0 for unknown pixels) for
  the XTWINOPS 14 reply.
- **UnicodeData.txt** (Unicode License V3, in `userland/data/unicode`) for the
  `COMBINING` table of Mn and Me ranges, as its comment says. Its order is
  ascending code point, which is the data file's order.

## Signs of copying looked for

Each item below was checked across `src/lib.rs`, the three tests, the 34
libvt commit messages, and the two predecessor commits acf1f022 and 5efde89c.

| Sign | Result |
|---|---|
| A commit saying it ported, adapted, or copied something | 0 of the 34 messages say "ported from", "copied from", "based on", or "adapted from". 3 of 34 cite ctlseqs and say that no implementation was copied. |
| A comment copied from another emulator | Not found in the 25 comment lines (24 in `src/lib.rs`, 1 in `tests/scrollback.rs`). They are short and describe this crate's own choices (pending wrap, RIS keeping queued replies, the OSC title escape). |
| An unusual identifier from another project | Not found. The names (`TermEmu`, `AnsiState`, `Cell`, `SavedCursor`, `MainScreen`, `pending_wrap`, `scroll_generation`) are generic or our own. |
| A table in another project's exact order | **Found: `ANSI_COLORS`, see below.** |
| The 256-color cube (0, then 55 + 40n) and the gray ramp (8 + 10n) | These are the widely documented xterm 256-color values, given as formulas, not a copied table. Not counted as a sign. |
| The bright colors | Our own: each base channel plus 60, saturating. They do not match the VS Code bright palette. |
| Default foreground and background | Background `(30, 30, 40)` is our own. Foreground `(204, 204, 204)` is `#cccccc`. It was not checked against any project's defaults. |
| The `ESC [ ? 1 ; 2 c` device-attributes reply | The VT100-with-AVO reply that ctlseqs documents. |

### The palette

`src/lib.rs` lines 20 to 30:

```text
0 black   (0, 0, 0)        #000000
1 red     (205, 49, 49)    #cd3131
2 green   (13, 188, 121)   #0dbc79
3 yellow  (229, 229, 16)   #e5e510
4 blue    (36, 114, 200)   #2472c8
5 magenta (188, 63, 188)   #bc3fbc
6 cyan    (17, 168, 205)   #11a8cd
7 white   (229, 229, 229)  #e5e5e5
```

- A web search for the six hex values of slots 1 to 6 returned them as the dark
  defaults of the VS Code integrated terminal. The search results also showed
  slots 0 and 7 as `#000000` and `#e5e5e5` in that palette. The iTerm2 color
  scheme collection ships the same palette as "Dark+". No source file was opened.
- The values arrived unchanged in acf1f022 (#211, 13 Feb 2026). That commit
  names no source for them. They moved from bwm.rs to bterm.rs (5efde89c) and
  into libvt (0f4e333a) unchanged.
- The slot order is the standard ANSI order (SGR 30 to 37), so the order is
  not itself a sign. The eight exact values are.
- VS Code is distributed under the MIT license, and eight color values are a
  small, factual table. This document does not decide whether that needs
  attribution, replacement, or no action. It records that the brief's stop
  condition is met.

A `git grep` for the values finds them in five files: `src/lib.rs`,
`tests/conformance.rs`, and `tests/vt_scripts.rs` in the crate, and
`tests/bterm_terminal_node.rs` and
`userspace/programs/src/guiapps_suite/terminal_emulation.rs` outside it.

## What is needed

One decision, then the relicense can go ahead as DEV-560(2) Q4 planned:

1. **Replace the palette (recommended).** Choose eight base colors of our own,
   from a stated rule or design choice written down beside the table, and
   update the five files that carry the old values. The change alters the
   colors bterm draws, so it is the desktop owner's call too. The
   relicense follows in the same lane.
2. **Keep it with attribution.** Rule that the palette may stay, with a NOTICE
   line crediting the VS Code terminal's default colors under MIT, then relicense.
3. **Keep it without attribution.** Rule that eight color values carry no
   copyright and need no notice, then relicense.

## Method

- Ledger rulings read: DEV-560, DEV-558, DEV-402, DEV-534(4)(f), and DEV-295(5).
- Plan read: the Wonderland repository plan, in full.
- Read in full: the 6 tracked files in `libs/libvt` at 8df3b1da.
- History: `git log --follow` on each libvt file, `git log -S` for the palette
  values to find their first commit, `git show` of the extraction commit and of
  acf1f022, and the 34 libvt commit messages scanned for porting language and
  emulator names.
- One web search, for the six hex values only. No other project's source was
  read.
- This change adds one document, so no build or test ran for it.
