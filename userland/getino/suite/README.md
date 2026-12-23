# getino cases

The daily option is `--userns`. Full coverage adds the other namespaces,
`--pidfs`, and `-p`. See [getino(1)](https://man7.org/linux/man-pages/man1/getino.1.html),
[pidfd_open(2)](https://man7.org/linux/man-pages/man2/pidfd_open.2.html), and
[ioctl_nsfs(2)](https://man7.org/linux/man-pages/man2/ioctl_nsfs.2.html).

The reference is util-linux 2.42.4's getino, which the Debian release of
`tools/bcapture/linux.Dockerfile` does not have yet. It runs in Debian forky,
from `tools/bcapture/getino.Dockerfile`.

Almost every inode number differs from run to run. The first user namespace has
the fixed number 4026531837 on Linux, so the cases that print one ask for the user
namespace of a worker that never left it. macOS and FreeBSD have no pidfds and no
namespaces, so `hosts.tsv` declares the cases that reach the kernel unsupported
there.

The host tests (`cargo test -p getino`) cover each namespace, `-p`, `PID:INODE`
with the right and the wrong inode number, a process that ends meanwhile, a kernel
without pidfs, and a kernel that refuses.

## Exceptions

- A namespace that the caller may not read is an error that names the namespace and
  the reason.
- On a kernel without pidfs, the inode number of a pidfd is an error that says so,
  since it would not name one process.
