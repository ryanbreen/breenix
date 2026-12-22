The reference is util-linux 2.41.5's blkdiscard in the pinned Debian image.
The container has no block device it may write, so the cases cover what
happens before the first request: the device operand, the exclusive open,
the refusal of a file that is not a block device (with and without `-f`),
and the option errors. The range planning (alignment, the clamp at the
device's end, the step) and the messages are covered by host tests
(`cargo test -p blkdiscard`). Breenix serves BLKDISCARD with the device
open for writing and a sector-aligned range (need K38); `-s` and `-z` land
as the kernel answers.
