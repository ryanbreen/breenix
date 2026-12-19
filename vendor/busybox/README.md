# BusyBox built with Breenix libc

BusyBox is a test corpus here, not a part of the system. The libc suite runs its
applets, and the toolchain suite builds it on the box. The shell is psh, and the
commands come from `userland/`; no directory of PATH has a BusyBox name.

BusyBox 1.37.0 is built by `scripts/build-libc-busybox.sh` using `scripts/breenix-cc`
and Breenix's own headers and `libc.a`. `userspace/programs/build.sh` builds it on
both architectures; no prebuilt binary is installed.

The complete upstream source is `busybox-1.37.0.tar.bz2`, from
https://busybox.net/downloads/busybox-1.37.0.tar.bz2, SHA-256
`3311dff32e746499f4df0d5df04d7eb396382d7e108bb9250e7b519b837043a4`.
BusyBox is GPLv2; `LICENSE` and the archive contain its license notices.
`breenix-libc.config` contains the configuration. Small POSIX corrections live
in `patches/`, applied in `patches/series` order after extraction. Upstream code
that warns under this configuration is deleted by a patch as well, and only when
the configuration never runs that code: no applet or feature is enabled to quiet a
warning, and no diagnostic is suppressed or downgraded. `series` gives each patch's
reason on the comment line above it. The source
checksum, configuration, patches, headers and library enter the build digest.

Outputs are `libc-busybox.elf`, `libc-busybox.links`, and per-applet compile/link
results at `target/libc-busybox/<arch>/applets.json`. Configured applets must
compile and link; `required-applets` lists the applets that the suites need.
Missing names fail before image creation.

`scripts/install-libc-busybox.sh` serves both image creation paths. It installs
`busybox` and its applet links, which share one inode, in `/usr/local/libc/bin`.
`scripts/install-layout.sh` then moves that tree to `/usr/libexec/breenix/libc`.
C utilities under `userspace/utilities/*.c` are built by the same
C driver and installed in `/bin`.
