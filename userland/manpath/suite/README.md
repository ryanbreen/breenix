# manpath cases

The daily options are `-C -m`. Full coverage adds `-c -g -d -q --help --usage --version`
and the long names. See [manpath(1)](https://manpages.debian.org/trixie/man-db/manpath.1.en.html) and
[manpath(5)](https://manpages.debian.org/trixie/man-db/manpath.5.en.html).

The reference is man-db 2.13.1's manpath. Without MANPATH its answer depends on the
image's configuration and directories, so every case sets MANPATH, and the host tests
cover the rest.

A configuration line that begins with a keyword and more letters, such as
`MANPATH_MAPX`, is an error, where the reference reads it as the keyword. `-d` shows
the configuration in fewer lines. No case records either.

The host tests (`cargo test -p manpath`) cover the hierarchies that PATH and the
configuration give, `-g`, an empty element of MANPATH, SYSTEM, and the help and
version output, which bcapture does not record.
