# coresched cases

The daily options are `-s -d -t -v`. Full coverage adds `-h -V`. See
[coresched(1)](https://man7.org/linux/man-pages/man1/coresched.1.html).

The reference is util-linux 2.41.5's coresched in the pinned Debian image,
whose kernel has no core scheduling, as Breenix has none. `get`, `get-named`,
`new-task`, `new-command`, `copy-tasks`, and `copy-command` record what each
function says there: it asks the kernel for its own cookie first, so the task
named does not matter. A Linux host may have core scheduling, so those six are
declared unsupported on Linux. The rest record the refused arguments, which
coresched checks before it asks.

What the functions do on a kernel with core scheduling was observed by running
the reference on one, in a virtual machine, and Wonderland's coresched gave the
same results there. The host tests (`cargo test -p coresched`) hold them over a
stand-in kernel, with the help and version output, which bcapture does not
record.
