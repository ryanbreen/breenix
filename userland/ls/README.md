# Listing symbolic links

`ls` reports readlink failures in **scan order**, before it sorts entries for
stdout. An unreadable link still appears in the listing without an arrow.
Plain `-l` reads the link text. Coloring or marking the target can also
require its type.

With `LS_COLORS=ln=target`, a short color listing uses the target type while
the directory is open. In `/proc/self/fd` the directory descriptor disappears
when the scan ends. Its name takes the directory color, keeps the symlink
indicator under `-F`, and does not become a directory to visit under `-R`.
The `fd-*` suite cases use `-I[012]` to isolate this descriptor.

The `proc-self-fd` long listing records Breenix modes and sizes pending
#3904 item 1. Re-capture it with `bcapture --linux` after the procfs change.

## Host checks

On ARM64 Linux with strace, run `python3 tests/link_scan.py PATH_TO_BUILT_LS`.
The two cases use the same arguments as the `bcapture --linux` reference
with strace installed as a binary package. One injects readlink failures
under `/proc/self/.`. The other counts stat-family calls by entry path for
1,000 files, 1,000 links to those files and one directory link (#3904).
