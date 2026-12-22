The reference is util-linux 2.41.5's fstrim in the pinned Debian image.
The capture container's tmpfs refuses FITRIM, so the single-directory cases
record that refusal, the dry run, and the option errors. `-a` and `-A`
read the host's own mount table and fstab, which differ from host to host,
so no case runs them. The `listed-*` cases exercise the same selection
with `-I` and fixture tables: a missing table, an empty one, a device that
is not mounted, and a memory filesystem. Host tests cover the table parser,
`-t`, and the rules that pass entries over (`cargo test -p fstrim`). They
also cover where this command departs from the reference: `-I` and `-A`
trim an entry only when its device is the one mounted at its target (the
reference trims whatever is mounted there, so a stale line names the
wrong disk), a source name counts only on the mountinfo row with the open
directory's device number (so a disk mounted over the target after the
tables were read is not trimmed), and only `-A` adds the root filesystem
from the kernel command line. The test of a stale line bites where a mount table lists
the mounts (Linux); macOS reports one device number for its APFS
volumes, so there no mount point but the read-only root is found.

`listed-empty` and `listed-missing-empty` are manual: the reference exits
255 there, which bcapture reads as a failure of the container. Breenix
serves FITRIM to root and answers EOPNOTSUPP until a filesystem trims
(need K38).
