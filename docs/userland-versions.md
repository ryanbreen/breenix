# Userland command versions

Each command in `userland/` has its own version. `COMMAND --version` prints the
version in that command's `Cargo.toml`, with this first line:

```text
NAME (Breenix Wonderland) VERSION
```

NAME is the name the command was run as, such as `egrep`, `mkfs.ext2`, or `[`.
The line comes from `bu_diag::version_line`. A command whose reference prints
more lines, such as a license or a feature list, prints them after this one.
`bzip2`, `bunzip2`, `bzcat`, `debugfs`, and `dumpe2fs` write it to standard error.
The others write it to standard output.

Where a command's manual gives `-V` the same meaning, `-V` prints the same line:
for example `ip`, `netstat`, `route`, `ss`, `setfont`, `ps`, `chsh`, `chfn`,
`fatlabel`, and `dumpe2fs`.
`clear -V`, `reset -V`, and `resize -v` are their references' version options;
`--version` works for them as well. The version goes up only when the command
changes, so it tells you whether a box runs the bytes you expect.

## The command that does not print a version

`test` returns 0 without output for `--version`. The word is an operand, and a
lone nonempty string is true. `[ --version` prints the version of `bracket`,
which is its own package. To find the version of an installed `test`, read the
commit that the box's userland is at, and then the manifest at that commit:

```sh
bdev --host arm64-dev sync-userland --status
git show COMMIT:userland/test/Cargo.toml
```

The commit covers the whole userland. After `sync-userland --only NAME`, the
named command can come from another commit, older or newer. The box's
`/var/lib/btest/userland-sync.json` lists that sync with the commit it installed
from and the file's SHA-256. On another host, the release page's artifact list
has the SHA-256 of `bu` and of each core command.
