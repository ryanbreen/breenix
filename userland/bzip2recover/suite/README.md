# bzip2recover cases

The command takes file names and no daily option. See
[bzip2recover(1)](https://manpages.debian.org/trixie/bzip2/bzip2recover.1.en.html).

The reference is bzip2 1.0.8 in the pinned Debian image.

The command has no options in the reference, which takes `--help` for a file
name. Its messages keep the reference's bytes. The first line, which names
release 1.0.8, the progress lines, and the block list carry no command name.

The tree goldens hold each recovered file's bytes and mode 0600, for a whole
file, a damaged one, and one cut short, and show that an existing file is kept.
The host tests (`cargo test -p bzip2recover`) expand every recovered block,
check the shortest run that counts as a block, and need no reference. bcapture
leaves the usage text for a wrong number of operands to a host test.

The reference refuses names of about 2,000 bytes or more. This command has no
such limit.
