# swapoff cases

The daily options are `-a -v -L -U`. Full coverage adds `-h -V`. See
[swapoff(8)](https://man7.org/linux/man-pages/man8/swapoff.8.html).

The reference is util-linux 2.41.5's swapoff in the pinned Debian image. No
case turns swap off: the container lacks CAP_SYS_ADMIN, and the cases of `-a`
and of tags run with a fixture (`BTEST_ACCOUNTS`) whose `/proc/swaps` is empty
and whose `/etc/fstab` has no swap entry. `user` runs as an ordinary user
inside the root suite and records the refusal.

Host replay runs as an ordinary account: the two usage errors run there
(`hosts.tsv`), and the others need root.

The host tests (`cargo test -p swapoff`) cover the rest with the system call
replaced: `-a` over areas in use and over fstab, a tag found in the header of
an area in use, the statuses for no memory, for other errors, and for a partial
failure, a kernel without swap support, and the help and version output.

`-a` differs in two ways:

- It reports each area that the kernel would not stop, and it counts a failure
  of an fstab entry unless the area was not in use or does not exist. The
  reference says nothing about these.
- It stops each area by the exact name in `/proc/swaps`. The reference drops
  one ` (deleted)` from the end, which the kernel adds for a file whose name is
  gone, but which can also be part of a file's own name.
