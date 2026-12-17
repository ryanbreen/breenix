# Replay a userland suite on a host

`breplay BINARY SUITE NEW_WORK_ROOT [ALIAS ...]` runs the cases in
`SUITE/manifest.json` as the invoking, unprivileged account. It requires
a trusted, prebuilt command for the host and a trusted suite. It does no
installation or guest setup. On macOS, the guard checks the suite program's
Cargo tree and refuses a dependency on libbreenix. It compares the staged
bytes with the current Cargo artifact before creating aliases or launching
cases. Keep the checkout and Python 3 available. Use the original debug or
release path so the guard can select the matching profile and target.
The Linux-only dependencies of this runner use the Linux syscall ABI.

From the repository root, with a compatible build of clear:

```sh
nice -n 15 cargo build -j 8 --locked --release --manifest-path tools/breplay/Cargo.toml
nice -n 15 cargo build -j 8 --locked --release --manifest-path userland/Cargo.toml -p clear
nice -n 15 tools/breplay/target/release/breplay userland/target/release/clear userland/clear/suite ./clear-work
```

Choose a fresh leaf in a trusted directory on an executable filesystem.
The runner creates it with mode 0700, stages a read-only copy under the
manifest's binary name, and hard-links optional aliases in the same private
bin directory. This directory is the default PATH. Each case has its own
working directory, HOME, and TMPDIR. Manifest environment values override defaults.
The runner removes scratch after comparison and removes the root on return.
It refuses an existing root, including a symlink.

The `script` suite sets `SHELL=/bin/sh` for cases that record a command.
Those cases need a second PTY inside the supervisor's sandbox. Linux uses
the pinned container's private devpts mount. The macOS profile permits
the PTY allocator and numbered slaves, excluding terminals present when
the profile was built. Run only trusted suites. A terminal allocated by
another process after that snapshot can also match the profile.

The JSON result gives the program, counts, and per-case IDs, statuses, and
diagnostics. If the filesystem refuses a fixture name during creation, each
case using that fixture is `unsupported` with detail `host lacks the facility`.
These cases count toward completion and stay out of the pass count. Where
the name works, the runner uses its original bytes and compares as usual.

Exit 0 requires a nonempty suite accounted for by passes and refused fixture
names. Exit 1 means a failure or another unsupported case, such as a guest
fixture or a macOS foreground job script. Exit 2 means a setup error.
Missing goldens, timeouts, and comparison differences fail. The diagnostic
excerpt is limited to 4,096 characters after comparison.

The supervisor uses the suite's case deadlines, a 60-second suite deadline,
a 1 MiB limit per captured stream, and btest's 64 MiB scratch accounting.
It starts a session per case and cleans up the process group. Child limits
cover CPU time, file size, process count, and address space where supported.
The Mac process allowance accounts for the invoking account's existing
processes. Some Mac systems reject the address-space limit with EINVAL.

Linux requires Landlock ABI 3 or later. For the musl baseline use the pinned
bcapture Linux image with a non-root UID, read-only inputs, an executable
work tmpfs, no capabilities, and no network. The Linux PTY driver is shared
with btest and bcapture. On macOS the runner uses sandbox-exec and compiles
a small native adapter for POSIX limits and terminal attributes. It translates
measured terminal state into btest's record format. The host restrictions
guard against accidental out-of-tree file access in these tests. Use a
separate isolation boundary for untrusted code.

Run the dedicated integration probe with
`nice -n 15 cargo test -j 8 --locked --manifest-path tools/breplay/Cargo.toml --test replay -- --test-threads 8`.
