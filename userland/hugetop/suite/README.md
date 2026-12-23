# hugetop cases

The daily options are `-o -n -H -d`. Full coverage adds `-h -V`. See
[hugetop(1)](https://man7.org/linux/man-pages/man1/hugetop.1.html).

The reference is procps-ng 4.0.7's hugetop in the openSUSE image that
`tools/bcapture/hugetop.Dockerfile` builds, since Debian's procps does not ship
it. hugetop reads `/sys` and `/proc` by their absolute paths and takes no root
option, so the display depends on the machine that runs it. The cases here
record the delay checks, which come before either tree is read: a zero,
negative, word, fraction, suffixed, joined, and empty delay, alone and with
the other options. Every case is unprivileged.

The host tests (`cargo test -p hugetop`) cover the display over trees they
build: one node with one pool, the all-node summary added up by page size,
the size format and the line widths, a node directory that lists no
node, the nodes without their pools, the
processes that hold huge pages (as counts and with `-H`), the usage errors,
and the help and version output. The summary and widths were checked against
the reference over sysfs trees bound in its container. Docker refuses a bind
over `/proc`, so the process rows could not be observed from the reference;
their layout follows the reference's column header.
