# unshare cases

The daily options are `-m -u -n -p -f -r --mount-proc`. Full coverage adds the rest
of `tools/breplay/options.tsv`'s row. See
[unshare(1)](https://man7.org/linux/man-pages/man1/unshare.1.html) and
[namespaces(7)](https://man7.org/linux/man-pages/man7/namespaces.7.html).

The reference is util-linux 2.41.5's unshare in the pinned Debian image. Every case
sets `BTEST_ROOT`, and bcapture gives the container the capabilities that the
namespaces need (`tools/bcapture/README.md`). `hosts.tsv` lets an ordinary account
run the cases that end before a privileged call, and declares the rest unsupported
on hosts.

The host tests (`cargo test -p unshare`) cover the order of the calls, the maps and
the helpers newuidmap and newgidmap, `auto`, `subids`, and `all`, the files that keep
a namespace, the clocks, binfmt_misc, `--kill-child`, the signals that end a child,
exit statuses 126 and 127, and each call that can be refused.

## Exceptions

- An ID, a count, or a mapping out of range is refused.
- `--setgroups=deny` also works with `-r` and `--map-groups`.
- `--user=FILE` works for root.
- With `--kill-child`, SIGTERM is not held back, so ending unshare ends the child, as
  the manual's example has it.
