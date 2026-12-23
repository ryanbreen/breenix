# bzgrep cases

The daily options are `-i -n -c -l -v -q`. See
[bzgrep(1)](https://manpages.debian.org/trixie/bzip2/bzgrep.1.en.html).

The reference is bzip2 1.0.8 in the pinned Debian image. The cases run our
grep.

Diagnostics about an input keep the reference's bytes, which begin with
`bzip2:` because bzip2 writes them there. The answer to a missing pattern goes
to standard output with status 2. bcapture leaves usage text to host tests.

The reference has no form that a golden could hold for some inputs, and here
the command departs from it. The reference loses the second of two `-e`
patterns, a value attached to `-e` or `--regexp=`, an empty pattern, and
options after a file. It marks context lines with a colon, and its label for a
binary file is `(standard input)`. It says nothing about damaged data and
returns 1, where this command reports the data and returns 2. It searches every
file of a directory with `-R`, which this command refuses as it does `-r`.

The host tests (`cargo test -p bzgrep`) cover those patterns and damaged data,
with file names that hold newlines, quotes, and shell commands.
