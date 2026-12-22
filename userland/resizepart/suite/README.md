The reference is util-linux-extra 2.41.5's resizepart in the pinned Debian
image. The container has no block device, so the cases cover the operands,
their parsing, and what the reference prints when the disk is an image
file or a directory: it cannot read the partition's start. That lookup
comes before LENGTH is parsed, so `bad-length` records the start failure;
the refusal of a bad LENGTH, which only a disk reaches, is a host test.
Reading the
disk's own table, where the start comes from, is covered by bu-part's host
tests (`cargo test -p bu-part`), and the start and length the request
carries by resizepart's own (`cargo test -p resizepart`).
Breenix serves BLKPG on a whole disk to root and refuses a change that
moves the start (need K42).
