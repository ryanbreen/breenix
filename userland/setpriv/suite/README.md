# setpriv cases

The daily options are `--reuid --regid --clear-groups --nnp --bounding-set`. Full
coverage adds the rest of `tools/breplay/options.tsv`'s row. See
[setpriv(1)](https://man7.org/linux/man-pages/man1/setpriv.1.html) and
[capabilities(7)](https://man7.org/linux/man-pages/man7/capabilities.7.html).

The reference is util-linux 2.41.5's setpriv in the pinned Debian image. Every case
sets `BTEST_ROOT`, and bcapture gives the container CAP_SETUID, CAP_SETGID, and
CAP_SETPCAP (`tools/bcapture/README.md`). `hosts.tsv` lets an ordinary account run
the cases that end before a privileged call, and declares the rest unsupported on
hosts.

What `--dump` prints depends on the container, so the host tests (`cargo test -p
setpriv`) hold its text at each level. They also cover the order of the changes, a
kernel that cannot keep capabilities or say which it has, the securebits, the death
signal, the tracer, labels, Landlock rules, filters, the clean environment, exit
statuses 126 and 127, and each call that can be refused.

## Exceptions

- An ID that is out of range is refused. The reference goes on without the change,
  and so runs the program as root.
- A step that fails exits with status 127, as the manual has it.
- `RTMIN+N` counts from the first real-time signal of the C library in use.
- An option that does not exist is reported before the value of an earlier one.
- `--bounding-set=+CAP` for a capability already in the set changes nothing, so it
  needs no privilege.
- An unknown Landlock access is refused, and `all` is known only in lower case.
- A repeated option is named as it is written, such as `--pdeathsig`.
- `--dump` shows `[unknown]` for a value it cannot read, and exits with status 1.
- `--apparmor-profile` is refused.
