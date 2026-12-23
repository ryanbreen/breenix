# newuidmap cases

newuidmap has no options but `--help` and `--version`, which Wonderland adds.
See [newuidmap(1)](https://man7.org/linux/man-pages/man1/newuidmap.1.html) and
[subuid(5)](https://man7.org/linux/man-pages/man5/subuid.5.html).

The reference is shadow 4.17.5's newuidmap (Debian's uidmap) in the pinned
image. The cases record the refusal of ranges that the caller does not own,
with the numbers in decimal, octal, and hexadecimal. The target is process 1,
which belongs to root as the caller does, and a refused request leaves it as it
was. The suite is all root. A host replays none of it, because an ordinary
account does not own process 1 (`hosts.tsv`).

The cases need an `/etc/subuid` that gives root nothing. `BTEST_ACCOUNTS`
cannot supply one, because its root has no `/proc`.

The reference prints its usage after every other refusal, and bcapture does
not record usage text. The host tests (`cargo test -p bu-subid`) cover those,
for newgidmap too: a process that is another user's or is gone, a process ID
that is a path, the map that is written, ranges that meet, a caller that no
account names, files that cannot be read, a map that the kernel refuses,
`--help`, and `--version`.

These answers are Wonderland's own:

- A process ID with no ranges after it is a usage error.
- An `/etc/subuid` that cannot be read is named. The reference says only that
  the range is not allowed.
- A login name made up of digits alone matches no line, because the line could
  mean another user's ID. Such an account is matched by its ID.
- `Could not open proc directory` carries the `newuidmap:` prefix.
