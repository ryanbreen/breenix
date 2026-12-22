Debian 13's util-linux packages leave out addpart, so every case is manual:
util-linux 2.41.6's addpart in the pinned Fedora 43 image, run under
bcapture's container flags. The container has no block device, so the
cases cover the operands, their parsing, and the refusal of an image file
and a directory. Breenix serves BLKPG on a whole disk to root (need K42).
