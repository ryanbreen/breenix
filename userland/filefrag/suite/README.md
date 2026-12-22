The reference is e2fsprogs 1.47.2's filefrag in the pinned Debian image.
The capture container's tmpfs serves neither FIEMAP nor, without root,
FIBMAP, so the captured cases record those refusals, the exit status of
the first failing file, and the option errors. The extent table, the
counts, and the flag names are covered by host tests of the formatter
(`cargo test -p filefrag`), with rows the reference printed for files on
ext4 and btrfs images during observation. The request numbers the ext4
status cache (`-E`, `-P`) uses were observed with strace there.

`xattr` records that `-x` reports FIEMAP's refusal rather than falling
back to FIBMAP, which maps only data. A block size over 1G, no file, and
an unknown option print this command's own usage line, which bcapture
refuses to record, so host tests check them instead. macOS and FreeBSD
have neither request, so the cases that reach them are declared
unsupported there. Breenix maps BreenFS files with FIEMAP and FIBMAP
(need K36); it takes only the sync flag, so `-x` lands as the kernel
answers.
