# xzless cases

The daily form names files. Options go to less, which has a suite of its own.
See [xzless(1)](https://manpages.debian.org/trixie/xz-utils/xzless.1.en.html).

The reference is XZ Utils 5.8.1 in the pinned Debian image. The cases run our
less and xz, and the preprocessor needs `/bin/sh`.

The missing-file report on standard output is less's own. From less 632 on, the
reference adds `--show-preproc-errors`, which our less does not have. xz
reports damaged data itself, so no case holds that extra line. The host test
(`cargo test -p xzless`) records what less is given.
