# Locales

Each file here is the source of one locale, in the format that POSIX describes (Base
Definitions, chapter 7) and `localedef` reads. We wrote them ourselves. Their values are those
that Debian 13 shows for the locale of the same name, asked with `locale -k`.

- `en_US` is US English. An image has it as `en_US.UTF-8`, and `/etc/default/locale` makes it the
  locale of each session (`docs/users/login.md`).

`scripts/locales.sh` compiles them with Wonderland's `localedef` into the `/usr/lib/locale` of an
image and of `bdev sync-userland`.

A file here has no `LC_CTYPE` and no `LC_COLLATE`. Breenix's commands know the classes of
characters themselves, and take the order of text in each language from
`/usr/share/wonderland/orders`.

The C library does not read these files. It has the values of `en_US.UTF-8` in
`libs/libbreenix-libc/src/locale`, so a change to `en_US` belongs there too.
