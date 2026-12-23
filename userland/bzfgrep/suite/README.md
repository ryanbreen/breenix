# bzfgrep cases

The daily options are `-i -n -c -l -v -q`. See
[bzfgrep(1)](https://manpages.debian.org/trixie/bzip2/bzfgrep.1.en.html).

The reference is bzip2 1.0.8 in the pinned Debian image. The cases run our
grep. bzgrep's suite covers the shared code, and these cases cover the matcher
that `bzfgrep` selects.

Diagnostics about an input keep the reference's bytes, which begin with
`bzip2:` because bzip2 writes them there.
