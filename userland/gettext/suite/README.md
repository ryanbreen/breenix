# gettext fixtures

Capture with `bcapture --linux userland/gettext/suite`, with the image ID in
`golden/ORACLE`. The reference is gettext-base 0.23.1-2. The suites of `envsubst`
and `ngettext` use the same package.

Only `help` and `version` are manual.

## Catalogs

`fixtures/catalogs.json` is the same file here and in the suite of `ngettext`. The
catalogs were built from its `fr.po` and `pl.po` with the image's `msgfmt`:

| Directory | Options |
| --- | --- |
| `locale` | - |
| `big` | `--endianness=big` |
| `latin` | `--no-convert`, with `fr.po` changed to ISO-8859-1 |
| `cut` | -, and then cut to 36 bytes |

The image has the locale `fr_FR.UTF-8`, because the reference does not translate in
a locale that is not installed. `LANGUAGE` selects the other languages.

The format comes from the GNU gettext manual, "The Format of GNU MO Files". The
manual does not say how unusual input is treated. Those answers were observed by
running the reference on catalogs that a script built byte by byte. The unit
tests in `src` build theirs the same way.

## Where ours differs

- Breenix has no locale files, so a name does not have to be installed to select a
  language. The output is UTF-8. The reference translates only in an installed locale, and converts to its
  character set.
- Catalogs in UTF-8, ASCII, and ISO-8859-1 can be read. The reference converts from
  more character sets. Both skip a catalog in a set that they do not know.
- A division by 0 in Plural-Forms gives the untranslated text. The reference is
  killed by SIGFPE.
- An expression can nest 100 levels. A deeper one is malformed, and selects as
  English does.
- The reference can crash, or print part of a string, if offsets or lengths in the
  catalog are wrong. Ours has no translation then.
- A minor format revision above 1 is read, as the manual says. The reference skips
  it. Strings that depend on the system, from revision 1, are not looked up.
- A catalog of more than 16 MiB is skipped.
