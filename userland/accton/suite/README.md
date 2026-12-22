# accton cases

The daily forms are `on`, `off`, and a file. Full coverage adds `-h -V`.
See [acct(2)](https://man7.org/linux/man-pages/man2/acct.2.html) and
[acct(5)](https://man7.org/linux/man-pages/man5/acct.5.html). Breenix
serves acct(2) and writes version 3 records through K55.

Changing accounting needs privilege, so the suite is privileged: every case
sets `BTEST_ROOT`, and btest runs it as root. bcapture gives the
reference's container the one capability acct(2) needs (SYS_PACCT), and
recorded every case from the reference. `file` turns accounting on, to the
fixture's empty file, and `off`, `upper` (`OFF`), and `double-dash`
(`-- off`) turn it off. `missing` names a file that does not exist and
`directory` names the case directory, and the kernel refuses both, so the
exit status is the error number. The cases run in order, and the two that
can turn accounting on, `on` and `file`, come before `off`, so a run leaves
accounting off.

The container cannot turn accounting on with `on`: its root is read-only
and holds no `/var/log/account/pacct`, so `on` records the refusal for a
missing default file, as Breenix's image, which has no such file either,
gives it. The host tests in `src/tests.rs` cover `on` reaching acct(2) with
the default file, the refusal an unprivileged caller gets after the
announcement (bcapture does not record "Operation not permitted"), and the
usage complaints for a bad option and for no or two operands (bcapture
leaves usage text to be written by hand). The version line is Wonderland's
own.
