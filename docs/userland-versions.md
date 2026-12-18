# Userland command versions

Each command in `userland/` has its own version. `COMMAND --version` prints the
version in that command's `Cargo.toml`. The version goes up only when the
command changes, so it tells you whether a box runs the bytes you expect.

## Raise the versions

`scripts/bump-versions.py [BASE] [TARGET]` compares two commits. `BASE` is the
commit that a box last installed, and `TARGET` is `HEAD` by default. It raises
the patch version by one for each command with a changed file in one of these:

- its own package, including its tests and suite
- a package it is built from, at any depth, for any target
- a file that `EMBEDDED` in the tool lists for either of those, such as the two
  `setfont` fonts inside `btest`

Development dependencies do not count, because they are not in the program.
`bu` counts as a command. The other `bu-*` crates and libbreenix keep their
versions.

A changed row in `[workspace.dependencies]` of `userland/Cargo.toml` counts as a
change to each package that inherits it. Other changes to that file, such as a
build profile, belong to no package, so they do not raise a version.

```sh
scripts/bump-versions.py 114a7447
git add -u userland
git add userland/VERSIONS-BASE
git commit -m "Raise the versions of changed userland commands"
```

Run it just before an install, as one commit. Lanes that work side by side then
leave the version lines alone.

The output has one tab-separated row per command: the package, the old version,
the new version, and the changed paths. The tool also updates
`userland/Cargo.lock` offline and writes `userland/VERSIONS-BASE`. It does not
commit.

The tool never uses the network. It stops before it edits anything if a partial
clone lacks a file it must read, or if rustup lacks the pinned toolchain.

## Repeat runs

`userland/VERSIONS-BASE` holds the two commits of the last run:

```text
base <commit the comparison started from>
target <commit the versions now cover>
```

The next run starts at `target`. These runs leave the versions as they are:

- the same `BASE` and `TARGET` again
- a run after the commit that raised the versions, with no other change
- a run for a second box whose last install is older than `target`, with no
  other change

Only a command version that went up by one patch counts as an earlier run's
edit. Any other version change, such as a new version for a `bu-*` crate, is a
change to that package.

Omit `BASE` after the first run. If you give a `BASE` that is newer than
`target`, the tool uses it and prints a note, because the commands that changed
between the two keep their versions.

## Versions in code and in suites

`CARGO_PKG_VERSION` names the crate that is being compiled. A command passes its
own to any shared code that prints it:

```rust
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> std::process::ExitCode {
    cksum::run_with_args("b2sum", env!("CARGO_PKG_VERSION"), argv)
}
```

A suite golden writes `{version:NAME}` where the command prints its version.
The runners replace it with the version in `userland/NAME/Cargo.toml`.
