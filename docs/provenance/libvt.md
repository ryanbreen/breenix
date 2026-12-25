# libvt provenance (ruling DEV-560(2), Q4)

20 Dec 2026. Tree: origin/main at 8df3b1da (#4272 merged).

DEV-560(2) Q4 relicenses `libs/libvt` under MIT OR Apache-2.0 and moves it to
Wonderland, after a provenance read confirms that it is our own clean-room code.
This document is that read.

**Verdict at the read: stopped, not relicensed.** The read found one sign of
copying, as the brief defines it: the 8-entry base ANSI palette in `src/lib.rs`
had the same eight values, in the same slot order, as the default dark-theme
ANSI palette of the VS Code integrated terminal. The brief said to stop and
report on any such sign. Everything else in the crate reads as our own code,
written from interface documentation.

**Resolution (rulings DEV-561(3) and DEV-560(2)).** DEV-561(3) took option 1 of
"What is needed": replace the palette with our own, then relicense. Both are
done in one change, recorded in "Palette replacement" and "Relicense" at the
end of this document. libvt is now licensed under MIT OR Apache-2.0. It stays
at `libs/libvt` until the Wonderland cut moves it.

**Since then.** libvt's home is Wonderland, and `libs/libvt` here is a link to it.
Breenix's own license is now GPL-2.0-only. libvt's is still MIT OR Apache-2.0.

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

At 8df3b1da, `src/lib.rs` lines 20 to 30 held these values (replaced since, see "Palette replacement"):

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
- The read added only this document, so no build or test ran for it.

## Palette replacement (ruling DEV-561(3))

Changed 20 Dec 2026, on origin/main at 27d1ed27. The eight base colors are now
our own, chosen by a rule that is written beside the table in `src/lib.rs`:

- **Black, yellow, blue, and white** take the desktop theme's own tone in that
  hue. The theme module on origin/main is `libs/libbui/src/theme.rs`, and its
  `Theme::dark()` gives `Color::BLACK`, `focus_ring` (255, 200, 60), `accent`
  (70, 130, 220), and `text_secondary` (180, 180, 180). The look the operator
  approved in DEV-544 (#4252, still a draft) keeps those three
  non-black values (3 of 3) in its libbui theme, and uses the same accent in bwm's look.
- **Red, green, cyan, and magenta** take the accent's HSL saturation (0.682)
  and lightness (0.569) at the slot's own hue: 0, 120, 180, and 300 degrees.
- **Contrast.** A color other than black that is under 4.5:1 against the
  default background (30, 30, 40) is lightened in steps of 0.01 HSL lightness,
  keeping its hue and saturation, until it reaches 4.5:1 (WCAG 2 AA for normal
  text). Red took 5 steps and blue took 2.

| Slot | Value | Hex | Contrast | Bright (+60, saturating) | Bright contrast |
|---|---|---|---|---|---|
| 0 black | (0, 0, 0) | #000000 | 1.27:1 | (60, 60, 60) | 1.50:1 |
| 1 red | (224, 91, 91) | #e05b5b | 4.57:1 | (255, 151, 151) | 7.96:1 |
| 2 green | (70, 220, 70) | #46dc46 | 9.11:1 | (130, 255, 130) | 13.04:1 |
| 3 yellow | (255, 200, 60) | #ffc83c | 10.68:1 | (255, 255, 120) | 15.59:1 |
| 4 blue | (79, 136, 222) | #4f88de | 4.65:1 | (139, 196, 255) | 9.00:1 |
| 5 magenta | (220, 70, 220) | #dc46dc | 4.68:1 | (255, 130, 255) | 7.78:1 |
| 6 cyan | (70, 220, 220) | #46dcdc | 9.86:1 | (130, 255, 255) | 13.92:1 |
| 7 white | (180, 180, 180) | #b4b4b4 | 7.97:1 | (240, 240, 240) | 14.49:1 |

- Black stays (0, 0, 0), the theme's `Color::BLACK`. It is the one color under
  4.5:1, because it serves as a background, not as text.
- The values came from the rule alone. No other terminal's palette was looked
  up or compared while choosing them.
- The bright rule (each channel plus 60, saturating), the 256-color cube, the
  gray ramp, and the default foreground and background are unchanged. The
  bright values change only because their base colors did.
- A new check-first test,
  `base_colors_other_than_black_reach_4_5_to_1_on_the_background` in
  `tests/conformance.rs`, computes each SGR 31 to 37 color's WCAG 2 contrast
  through the emulator. It failed on the old palette and passes on this one.
- The five files that spelled the old values now spell the new ones:
  `src/lib.rs`, `tests/conformance.rs`, and `tests/vt_scripts.rs` in the crate,
  and `tests/bterm_terminal_node.rs` and
  `userspace/programs/src/guiapps_suite/terminal_emulation.rs` outside it.
- Per DEV-561(3), the operator sees the new colors in the dev VM after the
  merge. A later change of taste is a theme edit.

## Relicense (rulings DEV-560(2) and DEV-561(3))

With the palette replaced, DEV-561(3) relicenses libvt as DEV-560(2) Q4
planned:

- `Cargo.toml` declares `license = "MIT OR Apache-2.0"`.
- `LICENSE-MIT` and `LICENSE-APACHE` are byte copies of `userland/`'s, the
  SPDX License List 3.27.0 texts that the Wonderland crates use.
- `NOTICE` follows `userland/NOTICE`'s form. It states the license choice and,
  per DEV-560(2) Q5, that the copyright holder also licenses the earlier
  versions of these files under the same terms. It also carries the Unicode License V3
  for the `COMBINING` table, which lists ranges from UnicodeData.txt.
- No per-file headers. In `userland/`, 4 Rust files contain
  `SPDX-License-Identifier`, 4 of 4 as license text or its tests, 0 as a header.
- `.gitignore` now allows `libs/libvt/` the way it allows the other maintained
  libraries, so the three new files are tracked.
- The README's license section names libvt.
- libvt stays at `libs/libvt`. The Wonderland cut moves it (plan section 2.1).
