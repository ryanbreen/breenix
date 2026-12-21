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
<!-- wonderland: cut -->
<!-- Breenix keeps a copy of this file without the lines that end in this mark. --> <!-- wonderland: cut -->
<!-- wonderland: cut -->
## The version table <!-- wonderland: cut -->
<!-- wonderland: cut -->
`crates/bu-versions` runs `NAME --version` for the installed Wonderland names <!-- wonderland: cut -->
in its table and compares the first line with the name's manifest. Breenix's own <!-- wonderland: cut -->
programs (the members of `userland/Cargo.breenix.toml`) are left out of its table <!-- wonderland: cut -->
and its dependencies, so Wonderland's workspace resolves without them. Run <!-- wonderland: cut -->
`python3 crates/bu-versions/generate.py` in `userland/` after adding, removing, or <!-- wonderland: cut -->
renaming a command. <!-- wonderland: cut -->
<!-- wonderland: cut -->
## Raise the versions <!-- wonderland: cut -->
<!-- wonderland: cut -->
`scripts/bump-versions.py [BASE] [TARGET]` compares two commits. `BASE` is the <!-- wonderland: cut -->
commit that a box last installed, and `TARGET` is `HEAD` by default. It raises <!-- wonderland: cut -->
the patch version by one for each command with a changed file in one of these: <!-- wonderland: cut -->
<!-- wonderland: cut -->
- its own package, including its tests and suite <!-- wonderland: cut -->
- a package it is built from, at any depth, for any target <!-- wonderland: cut -->
- a file that `EMBEDDED` in the tool lists for either of those, such as the two <!-- wonderland: cut -->
  `setfont` fonts inside `btest` <!-- wonderland: cut -->
<!-- wonderland: cut -->
Development dependencies do not count, because they are not in the program. <!-- wonderland: cut -->
`bu` counts as a command. The other `bu-*` crates and libbreenix keep their <!-- wonderland: cut -->
versions. <!-- wonderland: cut -->
<!-- wonderland: cut -->
A changed row in `[workspace.dependencies]` of `userland/Cargo.toml` counts as a <!-- wonderland: cut -->
change to each package that inherits it. Other changes to that file, such as a <!-- wonderland: cut -->
build profile, belong to no package, so they do not raise a version. <!-- wonderland: cut -->
<!-- wonderland: cut -->
For a box that last installed `114a7447`, run `scripts/bump-versions.py 114a7447`, <!-- wonderland: cut -->
then `git add -u userland` and `git add userland/VERSIONS-BASE`, and commit with a <!-- wonderland: cut -->
message such as `Raise the versions of changed userland commands`. <!-- wonderland: cut -->
<!-- wonderland: cut -->
Run it just before an install, as one commit. Lanes that work side by side then <!-- wonderland: cut -->
leave the version lines alone. <!-- wonderland: cut -->
<!-- wonderland: cut -->
The output has one tab-separated row per command: the package, the old version, <!-- wonderland: cut -->
the new version, and the changed paths. The tool also updates <!-- wonderland: cut -->
`userland/Cargo.lock` offline and writes `userland/VERSIONS-BASE`. It does not <!-- wonderland: cut -->
commit. <!-- wonderland: cut -->
<!-- wonderland: cut -->
The tool works offline. It stops before it edits a file if a partial clone lacks <!-- wonderland: cut -->
a blob it must read, or if rustup lacks the pinned toolchain. <!-- wonderland: cut -->
<!-- wonderland: cut -->
## Repeat runs <!-- wonderland: cut -->
<!-- wonderland: cut -->
`userland/VERSIONS-BASE` holds the two commits of the last run, one per line: <!-- wonderland: cut -->
<!-- wonderland: cut -->
- `base COMMIT`, the commit the comparison started from <!-- wonderland: cut -->
- `target COMMIT`, the commit the versions now cover <!-- wonderland: cut -->
<!-- wonderland: cut -->
The next run starts at `target`. These runs leave the versions as they are: <!-- wonderland: cut -->
<!-- wonderland: cut -->
- the same `BASE` and `TARGET` again <!-- wonderland: cut -->
- a run after the commit that raised the versions, with no other change <!-- wonderland: cut -->
- a run for a second box whose last install is older than `target`, with no <!-- wonderland: cut -->
  other change <!-- wonderland: cut -->
<!-- wonderland: cut -->
Only a command version that went up by one patch counts as an earlier run's <!-- wonderland: cut -->
edit. Any other version change, such as a new version for a `bu-*` crate, is a <!-- wonderland: cut -->
change to that package. <!-- wonderland: cut -->
<!-- wonderland: cut -->
Omit `BASE` after the first run. If you give a `BASE` that is newer than <!-- wonderland: cut -->
`target`, the tool uses it and prints a note, because the commands that changed <!-- wonderland: cut -->
between the two keep their versions. <!-- wonderland: cut -->
<!-- wonderland: cut -->
## Versions in code and in suites <!-- wonderland: cut -->
<!-- wonderland: cut -->
`CARGO_PKG_VERSION` names the crate that is being compiled. A command passes its <!-- wonderland: cut -->
own to any shared code that prints it. `b2sum`'s `main`, for example, calls <!-- wonderland: cut -->
`cksum::run_with_args("b2sum", env!("CARGO_PKG_VERSION"), argv)`. <!-- wonderland: cut -->
<!-- wonderland: cut -->
A suite golden writes `{version:NAME}` where the command prints its version. <!-- wonderland: cut -->
The runners replace it with the version in `userland/NAME/Cargo.toml`. <!-- wonderland: cut -->
