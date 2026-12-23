# nsenter cases

The daily options are `-t -a -m -u -n -p`. Full coverage adds the rest of
`tools/breplay/options.tsv`'s row. See
[nsenter(1)](https://man7.org/linux/man-pages/man1/nsenter.1.html) and
[setns(2)](https://man7.org/linux/man-pages/man2/setns.2.html).

The reference is util-linux 2.41.5's nsenter in the pinned Debian image. Every case
sets `BTEST_ROOT`, and bcapture gives the container the capabilities that setns(2)
needs (`tools/bcapture/README.md`). The target is process 1 or the caller itself.
`hosts.tsv` lets an ordinary account run the cases that end before a privileged
call, and declares the rest unsupported on hosts.

The host tests (`cargo test -p nsenter`) cover the order in which namespaces are
entered, a user namespace first and last, the parent of a user namespace, a
socket's network, `follow`, `--env`, `--join-cgroup`, `--follow-context`, a kernel
without pidfds, a missing `/proc`, a namespace or an SELinux state that cannot be
looked up, the child of a PID namespace, exit statuses 126 and 127, and each call
that can be refused.

## Exceptions

- `--keep-caps` keeps the capabilities. With the reference they are gone in the
  program.
- `-N` says which step failed: `cannot copy descriptor N of the target` or `cannot
  find the network of descriptor N`.
- A `follow` without a target names the option: `supplied for setuid`.
- Supplementary groups that cannot be cleared are always an error.
