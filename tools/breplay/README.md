# Replay a userland suite on a host

`breplay [--package NAME] BINARY SUITE NEW_WORK_ROOT [ALIAS ...]` runs the cases in
`SUITE/manifest.json` as the invoking account. Use an unprivileged account
except for chroot on Linux and FreeBSD as described below. It requires
a trusted, prebuilt command for the host and a trusted suite. It does no
installation or guest setup. On macOS, the guard checks the suite program's
Cargo tree and refuses a dependency on libbreenix. It compares the staged
bytes with the current Cargo artifact before creating aliases or launching
cases. Keep the checkout and Python 3 available. Use the original debug or
release path so the guard can select the matching profile and target.
On macOS, Linux, and FreeBSD the runner builds from Breenix Wonderland's
packages alone; the case runner it shares with btest is
`userland/crates/bu-harness`. Only edges gated to Breenix targets reach a
Breenix package. `tests/userland_workspace_test.py` checks the package
graph and the files that the runner's own sources include.

For a multi-call link, pass `--package bu` to verify the Cargo artifact
behind the link. Keep the suite manifest unchanged. Its program selects
the helpers, shell access, and host variants. The runner hard-links the
verified executable under the required helper names in its private PATH.
For example, after building the release binary and checking its native
dependency tree, run

```sh
userland/target/release/bu --install ./links
nice -n 15 tools/breplay/target/release/breplay --package bu ./links/find userland/find/suite ./find-work
```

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
working directory and HOME. TMPDIR points there too, except in the `env`
suite, which inspects the captured environment, and tar's `volume` case,
which records the default temporary directory in a PAX header.
Manifest values override defaults.
The runner removes scratch after comparison and removes the root on return.
It refuses an existing root, including a symlink.

For suites that launch external `echo`, build the userland `echo` beside the
command with the same target and profile. For example, build `-p find -p echo`
and pass the path to `find` as usual. The runner copies the sibling executable
into the private PATH and applies the same native safety checks to both files.
It also stages `echo` for `xargs`, whose default command is implicit. An alias
cannot replace the helper. The other sibling binaries use the same staging
and verification steps. Build the helpers alongside the command as needed.

| Suites | Additional sibling binaries |
|---|---|
| env | nice and nohup for SIGPIPE inheritance |
| nice, setsid | true, false, or tty as named in the arguments |
| timeout, taskset, flock, xargs | true or false as named in the arguments, and echo and sleep for flock's `wait` |
| time | true, false, or sleep as named in the arguments |
| chroot | id or touch as named in the arguments |
| stdbuf | printenv |
| man | head |
| ed | cat for shell |
| sed | stat for mode and permissions |
| tar | cat for command, child-ignore, and child-reset, ln for check-link, and gzip for filter |
| vi, ex | tr |
| psh | cat, env, and kill |
| watch | touch, cat |
| kill, renice | cat |
| split | cat for the two filters that invoke it |
| zcmp, zdiff | cmp or diff, respectively |
| zgrep, zegrep, zfgrep | grep |
| zless | less and gzip |
| zstdless | less and zstd |
| zmore | more or grep, as selected by PAGER |

The split filters and the zless and zstdless preprocessors use the shell. The which suite
looks up executable metadata without launching the named programs. It
uses the command's default search path unless the fixture supplies PATH.

On Linux and macOS, process selectors use btest's two named workers.
Each has a private executable, an acknowledgement pipe, and an exit pipe.
The host supplies its own account and root ancestor for guest-specific
fields. Commands that can change a worker require a reviewed argument
sequence. On Linux, commands that inspect protected proc records inherit
the same Landlock domain as their workers from a dedicated case thread.

The `kill` and `renice` fixtures substitute the PID of a sandboxed `cat` reading from
a private pipe. After the command exits, the runner requires the specified
signal or a live child that exits successfully on EOF. On macOS and FreeBSD the nested
`flock` command uses the staged binary in place of `/proc/self/exe`.

Cases that launch a shell can read `/bin/sh`. For commands that search PATH
for `sh`, a private link points there. Shell access alone does not grant the
recorder's PTY permissions. On Linux, job-control scripts re-execute a copy
of breplay on the private executable volume. After fork, `df` can read
its own mount table, and the descriptor cases of `ls` can list their own
`/proc/self/fd`. The `find` case `proc-status` and tar's `x-unsupported`
can list directories under `/proc`. Only the latter can read `/proc/version`.
The `lscpu` suite can read `/proc/cpuinfo`, because lscpu reads the system
before it checks its columns, as the reference does. The suites declare these cases unsupported on macOS and FreeBSD, which have
no `/proc` here.

Linux grants read and execute access to the staged helper for those cases.
The `id`, `groups`, `whoami`, and `logname` suites can read the pinned image's
`/etc/passwd` and `/etc/group`. The rules grant neither directory access nor
write access.

On Linux the suites of the commands that report on processes and the
system (ps, top, pgrep, pkill, pidwait, killall, pidof, pstree, pmap, pwdx,
fuser, skill, snice, free, uptime, vmstat, w, slabtop, iostat, pidstat, mpstat,
sadc, sa1, and ss)
can read
`/proc`, as well as `/etc/passwd` and `/etc/group`. They cannot write
them. Other suites get only the narrower grants above. In the pinned
container, the PID namespace limits the process table to the replay's
own processes.
The detached `logname` case needs no guest account. For `renice`, the runner
reads the inherited priority and translates the zero-based captures to the
private child PID and host priority range. At nice 15, `change` requests
absolute priority 19, and `relative` adds 2 to reach 17. The `group` case
names group 0, which setpriority(2) reads as the caller's own group. Its
`user` case names user 0, the caller's own account, and so also changes the
account's other processes in the same PID namespace. On Linux it runs only
when the runner is process 1 of a container. On FreeBSD it runs only when
ps(1) lists no process of the account except the runner and its ancestors.
It stays unsupported on macOS and on a shared account. The old priority in
its output is the account's lowest nice value, from getpriority(2).

The `script` suite sets `SHELL=/bin/sh` for cases that record a command.
Those cases need a second PTY inside the supervisor's sandbox. Linux uses
the pinned container's private devpts mount. The macOS profile permits
the PTY allocator and the slaves that the sandboxed process allocated. It
refuses other terminals, so suites can run in parallel. Run only trusted
suites.

A `mesg` case changes the mode of its own terminal. The macOS profile permits
that for the slave opened for the case, by name. It refuses a mode change on
other terminals, including the one that started the runner.

The `resize` suite uses the same `SHELL=/bin/sh` value to select output
syntax. It keeps the ordinary sandbox profile without shell access.

Host replay accepts an optional `SUITE/hosts.tsv`. Each row has three
tab-separated fields. Case IDs refer to the shared manifest except for
the external `switch_root` handoff. That check requires a disposable root.
Its guest declaration records the tracking issue and leaves the manifest
cases and their results unchanged.

| Case ID | Field | Value | Meaning |
|---|---|---|---|
| `list` | `stdout` | `macos` | On macOS, require `SUITE/hosts/macos/list.out` for stdout. |
| `bare` | `stderr` | `macos` | On macOS, require `SUITE/hosts/macos/bare.err` for stderr. |
| `parenb` | `stty` | `macos` | Require the native PTY record, stderr, and exit status under `SUITE/hosts/macos/golden/`. |
| `restore` | `macos-stty-save` | saved modes | Replace the final colon-separated hex operand with the macOS save word. |
| `bytes` | `create` | `2` | The command must create the filename at zero-based manifest argv index 2. |
| `encoded-name` | `create` | `tree` | The input supplies the single output name listed in the manifest tree. |
| `full-extract` | `create` | `tree-bytes` | Probe the single non-UTF-8 output name among several tree entries. |
| `relative` | `nice` | `inherited` | Add the inherited niceness to the zero-baseline capture and apply the host ceiling. |
| `effective` | `account` | `inherited` | Replace the guest account in the capture with what the host's `id -un` (`whoami`) or `id -Gn` (`groups`) prints. |
| `version` | `run` | `unprivileged` | Run this case of a `BTEST_ROOT` suite as the invoking account. It ends before any privileged call. |
| `invalid` | `run` | `inherited-name` | The same, for a case whose `BTEST_HOST_INITIAL` names the guest. The host keeps its own name in place of that one. |
| `addresses` | `query` | `inherited` | For `hostname`, require what the host's own tools print instead of the guest golden. |
| `set` | `unsupported` | `privileged` | The case needs root on macOS, Linux, and FreeBSD. |
| `x-refused` | `macos-unsupported` | `host lacks the facility` | Only macOS lacks it. `linux-unsupported` and `freebsd-unsupported` work the same way. |
| `handoff` | `guest-unsupported` | `guest lacks the facility (#4290)` | The guest cannot isolate the root for the `switch_root` handoff. |
| `native` | `refused-name` | `macos` | The file system on macOS refuses a name this case needs. |

An unsupported case takes one of the five reasons listed below. The test
`core_suites_declare_their_reasons` fails when a core case cannot run on
the host under test and its suite gives no reason. Outside the core, the
runner still infers a reason from the fixture. A `refused-name` row
does not skip the case: the runner tries the name each time and runs the
case if the file system accepts it. A refusal without a row fails.
`run` is for commands that print a version or reject their arguments.
On FreeBSD, chroot(2) reports a missing directory before it checks for
root, so chroot's `missing` case runs there. macOS and Linux check first.
It is refused when the manifest expects the case to set the host name.
The runner reads uname(2) before and after each `run` case, and the case
fails if the host name changed. It reads the name and does not set it.

A `query` row compares with hostname(1) on the host, run with the same
arguments. On macOS and FreeBSD `-I` is checked against ifconfig(8), because
hostname(1) lacks it there. On macOS `-f` is checked against dscacheutil(1).
On FreeBSD `-f` and `-d` are checked against getent(1), because hostname(1)
there prints and trims the node name.
Apple's `-f` prints the node name, and Debian's prints the resolver's name.
The macOS profile lets this suite read `/etc/hosts` and reach the system
resolver. On Linux it can read `/etc/hosts`.
getent's `loopback` case reads `/etc/hosts` on both hosts, because
`-s files` looks up the address there. nc's `listen` case may bind and
accept on its loopback port under the macOS profile; the client that drives
it waits for nc's `Listening on` line before it connects.

`{uname:s}` and the fields `n`, `r`, `v`, and `m` in an expected stdout are
filled in from the host's uname(1). btest fills them from uname(2).

The `nice` variant reads the launcher's priority with getpriority(2) before
the command runs. At niceness 15, the captured increments 4, 2, and 10
require 19, 17, and 19 on Linux or 19, 17, and 20 on macOS, each with
a trailing newline. The ceilings come from the hosts' getpriority(2) manuals.

Use `stdout` for host data such as signal lists from `kill -l`, system
information from `uname`, and filesystem types from `stat -f` and `df`.
The OS field accepts `linux`, `macos`, or `freebsd`. The shared goldens
remain required. A stdout declaration keeps stderr, status, and output
trees shared. When the case sets `stdout_prefix_bytes`, the runner reads as
many bytes as the host's file holds, so that file must reach as far into the
output as the shared golden does. A `stderr` row shares everything but stderr. Use it where
Breenix keeps its own words and the hosts follow the reference tool.
For scripted stty cases, use the host name in the `stty` row and the
corresponding `macos-stty-save` or `freebsd-stty-save` field for restore.
See the [macOS](../../userland/stty/suite/hosts/macos/README.md) and
[FreeBSD](../../docs/portable/freebsd-vm.md#core-replay) observations.
The guest runner and capture tool read the original manifest.

Declare `create` only for a required new file in the case directory.
For example, `script` needs the log name after `-O`. After fixture setup,
the runner tries exclusive creation with the original bytes and removes
the probe before launch. Only EILSEQ accounts for an unsupported output
name. Other creation errors and cleanup errors fail the case.

The JSON result gives the program, counts, and per-case IDs, statuses, and
diagnostics. Unsupported details are `privileged`, `keyboard`, `clock`,
`console`, or `host lacks the facility`. An unrepresentable fixture or
output name uses the last reason and counts toward completion without
counting as a pass.

For a core command, `options.by_case` maps case IDs to option names matched
in the manifest's native argv. The `daily` and `full` arrays under `options`
are the distinct names exercised by passing comparisons. The matcher reads each
golden status. It credits status 0 and ordinary exit-one differences or
false results for cmp, diff, diff3, sdiff, test, bracket, and the grep family. It also
credits comm's `strict` and patch's `forward` refusals by case name, 124 and
137 for timeout, which stand for the limit and for KILL, and 8 for watch,
where `-e` stopped it. Other nonzero exits leave the case map empty. The result identifies the
host OS, architecture, and binary form. See the
[release page instructions](../../docs/portable/release-page.md) for storage,
guest conversion, and the limits of the option inventory.

`breplay --option-map SUITE [HOST]` prints just the ID-to-name map without
launching a command. Name a host to credit the cases that its `query` rows
answer. A guest refuses those, so `breenix` or no name leaves them empty.
The guest converter uses this mode with the matching checkout.
The matcher recognizes exact names, grouped short flags, attached values,
and separate required arguments. It stops at `--`. It does not expand long
abbreviations or infer options from input, shell strings, or environment data.

Exit 0 requires a pass or a measured filename refusal. Remaining cases
must pass, encounter a declared filename refusal, or have a host-specific
`host lacks the facility` declaration. Those declarations still count as
unsupported and earn no option coverage. An inferred reason or an
unqualified `unsupported` row cannot complete a suite.
Exit 1 means a failure or another unsupported case, such as a guest
fixture. Exit 2 means a setup error.
Missing goldens, timeouts, and comparison differences fail. The diagnostic
excerpt is limited to 4,096 characters after comparison.

The supervisor uses the suite's case deadlines, a 60-second suite deadline,
a 1 MiB limit per captured stream, and btest's 64 MiB scratch accounting.
Each case starts with default signal actions and an empty signal mask. A
runner launched by nohup or from a background shell ignores HUP, INT, or
QUIT, and the case would otherwise inherit that through exec.
It starts a session per case and cleans up the process group. On macOS,
kill(2) returns EPERM for a group with only exiting members, and for an
emptied group that the kernel has not released (#4054). Cleanup then accepts the
group if sysctl(3) lists no member that can still run. Child limits
cover CPU time, file size, process count, and address space where supported.
The process allowances on the Mac and Linux account for the invoking account's
existing processes. Linux counts them per user ID across the host, including
those in other containers (#4130). The runner finds the count before each case by
looking for the lowest limit that still permits a fork, then lets the case
add 14 processes. If no limit permits a fork, the account or the container is
full, and the case gets a limit of 14 for the whole account. A burst of other
processes under the same ID during a case can still use up that room. Some Mac
systems reject the address-space limit with EINVAL.

Linux requires Landlock ABI 3 or later. For the musl baseline use the pinned
bcapture Linux image with a non-root UID, read-only inputs, an executable
work tmpfs, no capabilities, and no network.

Two suites need different container options.

- `chroot` needs root for chroot(2). Drop the default capabilities, add back
  SETGID, SETUID, and SYS_CHROOT, and use `--user=0:0`. The runner accepts
  root only with exactly that bounding set, and only for this suite. Its
  privileged cases then run. FreeBSD uses a
  [temporary guest jail](../../docs/portable/freebsd-vm.md#chroot-in-a-temporary-jail)
  and checks `security.jail.jailed` before accepting root. Both hosts
  require the chroot program and binary with `BTEST_ROOT=1` on each case.
  macOS refuses root and reports the privileged cases as unsupported.
- `hostname` needs a name that resolves and an address to list. Give the
  container `--hostname=node.example.test` and a private network made with
  `docker network create --internal --ipv6 NAME`.

The Linux PTY driver is shared
with btest and bcapture. On macOS the runner uses sandbox-exec and compiles
a small native adapter for POSIX limits and terminal attributes. It translates
measured terminal state into btest's record format. The host restrictions
guard against accidental out-of-tree file access in these tests. Use a
separate isolation boundary for untrusted code.

For stopped jobs on macOS and FreeBSD, a session leader hands the PTY
to a new foreground group. It reports waitpid(2) stops and exits over
a private socket. Playback records the stopped settings before sending
SIGCONT to the group and checks the final settings against the same capture.
On both hosts, a child stopped with SIGSTOP reported a stop with waitpid
option 2 (WUNTRACED) and exited normally after SIGCONT.

Run the dedicated integration probe with
`nice -n 15 cargo test -j 8 --locked --manifest-path tools/breplay/Cargo.toml --test replay -- --test-threads 8`.
