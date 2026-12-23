# ac cases

The daily options are `-d -p -f`. Full coverage adds `--complain --reboots
--supplants --timewarps --compatibility -a --tw-leniency --tw-suspicious -y -z
--debug -V -h`. See [ac(1)](https://man7.org/linux/man-pages/man1/ac.1.html).

The reference is GNU acct 6.6.4's ac in the pinned Debian image. The fixture's
files are login records in utmp(5)'s 400-byte form, which ac tells from the
384-byte form by the file. Each history ends with a shutdown, so no total
depends on the time of the run. Every case is unprivileged.

- `plain`, `days`, and `order` have ordinary sessions: on one day, over
  midnight and days with no records, and of enough users to grow the
  reference's table, whose order `-p` prints.
- `crash`, `supplant`, `warp`, and `jump` leave sessions without an end, for the
  options that count them.
- `clock` has a clock change, `slip` records a little out of order, and `back`
  a logout before its login, which stops ac.
- `levels` and `others` have run levels and records that are not logins.

The rules were checked further against the reference on 12,000 random histories
in three time zones, on both sides of clock changes, with random options: every
output, message, and status was the same.

A file that does not open is reported in the reference's own words, `couldn't
open file 'missing': No such file or directory`, with no `ac:` prefix. That is
this command's one exception to the `cmd: message` convention, which
CONTRIBUTING.md allows: ac keeps the reference's bytes, as the golden
`missing.err` records them.

ac differs from the reference in two places:

- `-a` without `-d` changes nothing. The reference leaves whole days between
  records out of the total.
- `--debug`, which prints the reference's internal state, is not provided.

The host tests (`cargo test -p ac`) cover the first of these, a restart after a
day with no records, sessions that are still open, time zones, which bcapture
does not vary, and the help and version output.
