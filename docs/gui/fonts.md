# The fonts of a Breenix machine

`fonts/` is what `/usr/share/fonts` holds: an image has all of its `.ttf` files, and a sync of programs brings those
that a machine lacks or has in another version. `THIRD_PARTY_NOTICES` names each file's source, copyright, and license,
and links to the license's text, which goes to the machine too.

Fifty-one files take 34 MB. Thirty-six of them, 16 MB, are one upright weight of a family each. The other fifteen,
18 MB, are what a desktop and a browser need besides:

| Files | For | Bytes |
|---|---|---|
| `NotoSans-Bold`, `-Italic`, `-BoldItalic` | Text without serifs | 1,321,192 |
| `NotoSerif-Bold`, `-Italic`, `-BoldItalic` | Text with serifs | 1,508,600 |
| `DejaVuSans-Bold`, `-Oblique`, `-BoldOblique` | The desktop's own text | 1,984,392 |
| `DejaVuSansMono-Bold`, `-Oblique`, `-BoldOblique` | Fixed-width text, and a terminal | 837,504 |
| `NotoSansMath-Regular` | Mathematics: 2,919 letters and signs, and OpenType's `MATH` table | 657,440 |
| `NotoSansCJK-Regular` | Chinese, Japanese, and Korean | 6,736,200 |
| `NotoColorEmoji-Regular` | Emoji in color, as outlines (`COLR` version 1 and `CPAL`), so that they are sharp at each size | 4,991,984 |

## Where the files come from

`scripts/fonts.py make` fetches the releases of the projects themselves, at a fixed version and with a fixed SHA-256,
and writes the fifteen files again. Fourteen are members of a release as they are. `scripts/fonts.py check` compares
the files with `fonts/SHA256SUMS`. All are TrueType outlines (`glyf`), which is what `libfont` and `libshape` read.

## The cut of the Chinese, Japanese, and Korean letters

The release has more than 65,000 glyphs in nine weights: 36 MB in one file. Most are letters that few texts have.
`scripts/fonts.py` makes a font of 6.7 MB from it, at the regular weight, with

- the letters of JIS X 0208 for Japanese,
- those of GB 2312 for simplified Chinese,
- the first level of Big5 for traditional Chinese, and
- those of KS X 1001 and all 11,172 syllables of Hangul for Korean.

A letter that several of these languages share has its Japanese form, and by the feature `locl` the form of simplified
Chinese in a text that says so. The forms of Taiwan and Korea would take 1.5 MB more and are not there, nor is a bold
weight: a program makes it from the outlines.

Every machine has every font, so there is no second set that a person must know of. The fifteen files go to a machine
once, with the first sync after this, and in no later one. They take 18 MB of its disk.

## What a program does with them

- The settings name one file for fixed-width text and one for the interface (`/etc/fonts.conf`, Font Picker). The bold
  and italic files of a family are beside it: `X-Bold.ttf`, `X-Italic.ttf` or `X-Oblique.ttf`, and `X-BoldItalic.ttf`
  or `X-BoldOblique.ttf` for `X.ttf` or `X-Regular.ttf`. A family without them is slanted for italics.
- A letter that the chosen font lacks comes from one that has it. The terminal looks in DejaVu Sans Mono, Noto Sans
  Mono, DejaVu Sans, Noto Sans Math, and Noto Sans CJK, in this order (`userspace/programs/src/bterm/faces.rs`). It
  draws such a letter on the baseline of its line, and a wide one across its two cells.
