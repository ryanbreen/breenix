# gettext fixtures

Capture with `bcapture --linux userland/gettext/suite`, with the image ID in
`golden/ORACLE`. The reference is gettext-base 0.23.1-2. The suites of `envsubst`
and `ngettext` use the same package.

Ours reads no message catalogs, so it prints the untranslated text. The
image has no catalog for these messages, so the reference does the same.

Only `help` and `version` are manual.
