# swapon cases

The daily options are `-a -s -v -p -d -e -L -U --show`. Full coverage adds
`-f -o -T --noheadings --raw --bytes --output-all -h -V`. See
[swapon(8)](https://man7.org/linux/man-pages/man8/swapon.8.html).

The reference is util-linux 2.41.5's swapon in the pinned Debian image. No
case turns swap on: the container lacks CAP_SYS_ADMIN, and each area that a
case names is absent. The cases that list areas, and those of `-a`, run with
the fixture's `/proc/swaps` and `/etc/fstab` (`BTEST_ACCOUNTS`), so they never
see the host's. The suite is all root.

Host replay runs as an ordinary account: the cases that need no fixture and
no tag run there (`hosts.tsv`), and the others need root.

The host tests (`cargo test -p swapon`) cover what needs privilege or a real
area, with the system call replaced: the flags for a priority and a discard
policy, the checks of an area's mode, size, and holes, the page size and `-f`,
`-a` with areas in use, a call that fails, and the help and version output.

These answers are Wonderland's own:

- A missing file for `-T` is named in the message.
- A missing `/proc/swaps` is an error with status 255. The reference prints an
  empty list.
- `-e` with an operand, and `-o nofail`, skip an area that does not exist, as
  the manual says. The reference reports it.
- A FIFO is refused at once. The reference waits for a writer.
- A name in `/proc/swaps` is shown whole. The reference drops one ` (deleted)`
  from its end, which can be part of the file's own name.
