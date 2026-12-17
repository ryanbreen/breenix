# Sparse tar captures

`ORACLE` records the pinned image and GNU tar package for the four
`bcapture --linux` outputs. Each `.in` is the unmodified stdout of its
creation case. The format markers come from the GNU tar manual's
“Storing Sparse Files” section.

The regular file `zeros` has mode 0644 and mtime 946684810. It contains
five identical 256 KiB chunks. Each starts with 0x78 followed by 262143 NUL bytes.
This forces a GNU extension block and leaves a trailing hole. For this
capture only, the fixture copy in a temporary build of bcapture used
`cp -a --sparse=always --reflink=never` to make holes in the container.
With this copy, 4 of 4 captures had sparse maps. The ordinary dense copy
produced regular headers even with raw detection.

The arguments were `-cSf - --numeric-owner --owner=0 --group=0 --hole-detection=raw`
followed by `zeros`. For the three pax cases insert `--format=pax`,
`--sparse-version=V`, and `--pax-option=delete=atime,delete=ctime` before
the file name, with V set to 0.0, 0.1, or 1.0.
