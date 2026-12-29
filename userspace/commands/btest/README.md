# btest

`btest run --changed - --json` reads one repository-relative path per line
from stdin. Replace `-` with a file name to read a list from disk.
`btest select --changed -` prints the selection without building. For offline
selection, append `--metadata FILE` with Cargo format 1 metadata from the
same mirror (manifest paths may also be relative to the repository root).
`btest run` queries bcargo directly.

The runner follows the resolved path dependencies from each suite to its
inputs. A shared crate can also have its own suite. Changes to the workspace
manifest, lockfile or bu-sys select the full suite set. The selection and
paths without a matching suite appear on stderr before the build and in the summary as
`selection` and `unknown`. Paths need not still exist.

After a complete pass, `/var/lib/btest/passed/<package>.json` stores the
input digest and binary SHA-256. The input SHA-256 covers the toolchain ID,
workspace manifest and lockfile, the bootstrap launcher and workspace script, plus sorted paths and bytes under the
package and its transitive dependencies, including suite data. Matching
inputs yield `already-passed` and omit that package from the build.

`btest run yes` builds the named package with the CURRENT toolchain and runs
its suite. Pass several package names to build them in one offline, frozen
release build. The source workspace is `$HOME/src/breenix/userland` by default,
with `.btest-tree.json` next to it. Set `BTEST_WORKSPACE` to use another synced
workspace, such as `$HOME/src/breenix/userspace/commands` for Breenix's own commands. The build cache is `$HOME/.cache/btest/target`.

For release builds, `bcargo` runs `workspace.sh` beside it from the
synced workspace. The temporary manifest gives Cargo relative paths for
both the userland packages and their sibling libraries. Without this step
Cargo includes the checkout location in dependency symbol names even with
rustc path remapping. After an interruption, the next build skips occupied
workspace directories under `$HOME/.cache/btest/tmp` and removes only its own.
Refresh both `bcargo` and `btest` together when
upgrading a provisioned box, then run the package suite before installing.

The runner writes one JSON line to stdout and saves those same bytes in
`/var/lib/btest/runs/<UTC epoch seconds>-<nanoseconds>-<pid>.json`. Exit 0
means suite success, 1 means a build or suite failed, and 2 means startup
or report publication failed. Goldens are compared in stdout, stderr, status
order. The result includes the first differing stream as a unified diff for
text, or an offset and hex bytes for binary data. The advisory run lock lives
under `/var/lib/btest` so the initial provision also covers subsequent boots.
After each case, btest ends the processes that the case left, such as a server with a session
of its own, whether the case passed, failed, or ran out of time, and so once more at the end
of the run. They are those whose `HOME` is the case's own folder, as btest sets it, with what they
have started. Nothing else makes a process the case's, neither its working folder nor its session,
and each ends by itself. So btest does not find one that has another `HOME` and has lost its
parent, nor one that a case with accounts of its own (`BTEST_ACCOUNTS`) leaves, because `HOME` is
`/` there. A line on stderr names any that does not end.
Pass `--json` after the package names to stream a JSON line for each completed
case before the summary. Case lines carry `kind: "case"` and the package
name. The report file contains the summary with its full case results.

## Run suites on the installed programs

`btest run --installed head cat` runs each suite on the program that the image has,
at its place in the layout, instead of building the package. Suite data still comes
from the synced workspace. Commands that a case starts itself come from `PATH`,
which stays `/usr/bin:/bin`. For flock the staged command comes first, because its
cases start a second flock. A program with a set-user-ID or set-group-ID bit, such as
su or chfn, runs as a copy without the bit. Its cases were recorded from such a copy of
Debian's program, and the installed one refuses the runner or has rights of its own. The
copy is a new file that has its final mode from the start, in a folder that only the runner
can enter until all is staged. A case with `BTEST_INSTALLED` runs the installed program itself.

Before a suite runs, btest looks at the installed program: its owner is root, its group and
its mode are those of the layout, and each account can start it. The suite fails otherwise.
Before the suite of losetup, root has the installed losetup find a free loop device, because the
kernel makes the first one only then, and its cases find one as an ordinary user.
The cases of strace trace `calls`, an example of
Wonderland's `bu-sys` that is on no image, so btest builds that one program and stages it.

Such a run checks an installed file rather than the synced sources, so it
neither reads nor writes the pass records that `btest install` trusts. In the
summary, `installed` is true, and each suite has a `binary` with the
`path` and `sha256` of the file that ran in place of a build digest.

## Install and rollback

Run `btest install yes --dry-run` to check a clean main or ancestor stamp
and the current package digest. Once those match, both dry-run and install run
the same frozen offline release build as the suite and verify the resulting
binary against its passing SHA-256.
Omit `--dry-run` to publish. Run these commands as the developer who synced
and tested the tree. The stamp and pass files are trusted developer inputs.
Only the publisher runs through `sudo -n`. Provision the matching root-owned
`/usr/bin/btest` first. Its compiled layout determines paths and permissions.

`sudo -n cat /var/lib/btest/installed.json` shows each package's installs,
most recent last. `btest rollback yes` checks the live hash and restores the
previous bytes from `/var/lib/btest/prev`, or removes a first install when
the name was absent. The publisher stages in the destination directory
because the state directory can be on a different mount. If interrupted
between record preparation and publication, compare the live hash with
`installed.next` and `installed.json` under the deployment lock. Promote
the candidate if the binary rename committed, otherwise discard it.
Remove any abandoned `.<name>.btest-new`, `prev/<name>-<sha8>.new` and
`installed.tmp` staging files only after confirming the publisher stopped.
Each install adds a history entry, even when the bytes are identical.
Rollback undoes one entry at a time. It checks the SHA-256 at the last
entry's recorded path. If the file is missing or differs, rollback leaves
the files and history unchanged.

[`bdev sync-userland`](../../../tools/bdev/README.md#update-a-running-boxs-userland) installs
a whole commit's userland and keeps its own record, `/var/lib/btest/userland-sync.json`.
It does not change `installed.json`, so `btest rollback` refuses a package it has replaced.

If a package moved from `/usr/bin` to `/bin`, rollback restores or removes
the copy in `/usr/bin` and leaves the image copy in `/bin` alone. The recorded
path must still name that package in a binary directory in the compiled
layout. For a move, rollback appends the entry to `.retired` as a one-entry
`history` with the install's own `commit`. Earlier entries stay active.

When a paired image replaces a package with different bytes, the trial
readback leaves shared history untouched. After the host commits the pair,
it repeats the readback to move the install history out of the active package
list in `installed.json`. Each note in the reserved `.retired` array has
the form `{"commit":"<image commit>","history":[...original installs...]}`.
The last install names the package and its previous commit. Identical bytes
and packages outside the image keep their active histories. For rollback,
look for files set aside by the publisher under
`/.breenix-carried/<previous generation>/` at their original relative paths.

## Provision the box once

For an existing v1 setup, create and chown just the `passed` directory
using the mode and owner below, then refresh both bootstrap executables.

Run these commands as the developer account in a shell. For SSH without a
shell, upload them as a script and invoke it with `/bin/sh`. The developer's
home must already deny traversal to other accounts, as verified below.

```sh
sudo -n /usr/sbin/useradd -d /var/lib/btest btest
sudo -n /bin/mkdir -p -m 0755 /var/lib/btest /var/lib/btest/stage
sudo -n /bin/mkdir -m 0700 /var/lib/btest/runs /var/lib/btest/work /var/lib/btest/passed
sudo -n /bin/chown "$(id -u):$(id -g)" /var/lib/btest/passed
sudo -n /bin/touch /var/lib/btest/run.lock
sudo -n /bin/chmod 0600 /var/lib/btest/run.lock
sudo -n /bin/chown "$(id -u):$(id -g)" /var/lib/btest/runs /var/lib/btest/stage /var/lib/btest/run.lock
sudo -n /bin/chown btest:btest /var/lib/btest/work
sudo -n /usr/bin/sudo -n -u btest /bin/id
sudo -n /usr/bin/sudo -n -u btest /bin/test ! -x "$HOME"
ls -ld /var/lib/btest /var/lib/btest/runs /var/lib/btest/stage /var/lib/btest/work /var/lib/btest/run.lock
```

Breenix `useradd` makes a private group and locks the account password. Its
home is root-owned. The stock wheel rule authorizes the outer sudo. The
inner sudo drops credentials to `btest` before executing the supervisor.
The supervisor checks its real and effective UIDs against that account and
runs each case in its own directory under `/var/lib/btest/work`. The
developer account stages read-only copies of the just-built binaries and
suite inputs so `btest` needs no access to the developer's home. Each case
starts in a separate process group with a cleared environment and
`PATH=/usr/bin:/bin` (after the staging directory for flock), `HOME` set to
the case directory, `TZ=UTC` and `LC_ALL=C.UTF-8`. Manifest environment
entries override the defaults.

Before exec the supervisor caps each child's soft and hard limits at 2 CPU
seconds, 16 MiB per file, 16 processes for the case account, and 64 MiB of
virtual address space per process. The child retains any stricter inherited
limit and carries the caps to its descendants. If setup fails, the case
fails to spawn. The case wall-clock timeout still applies to the process
group. The build, fixture setup and report writer run outside the case caps.

## Bootstrap on the box

Sync the source roots and tree stamp using the Mac driver documented in
[tools/bdev](../../../tools/bdev/README.md). Then run the following on the box.
The runner uses the synced launcher for metadata, builds and installs.
It selects Cargo, rustc, bld and the target from `/opt/breenix/rust/CURRENT`.
Only the privileged publication step uses the installed runner.

```sh
cd "$HOME/src/breenix/userspace/commands"
mkdir -p "$HOME/bin"
/bin/nice -n 15 /bin/sh btest/bootstrap/bcargo build --release --offline --frozen -p btest \
    --target-dir "$HOME/.cache/btest/target"
toolchain=$(cat /opt/breenix/rust/CURRENT)
cp "$HOME/.cache/btest/target/${toolchain%%-*}-breenix/release/btest" "$HOME/bin/.btest-new"
mv "$HOME/bin/.btest-new" "$HOME/bin/btest"
"$HOME/bin/btest" run yes
```

## Suite format

A suite lives at `<prog>/suite/manifest.json` in its workspace. Supply `program`,
`binary`, `format: 1` and a nonempty `cases` array. Both names match the
Cargo package. Each case supplies a
unique kebab-case `id`, `argv`, and `source` (`manual` or `gnu`).
For an argument, environment value, fixture path or symlink target, use
a JSON string or an object such as `{"hex":"61ff62e9"}` for literal bytes.
NUL is invalid in these fields. The fixture path checks apply after decoding.
Optional fields are `fixture` (a name under `fixtures/`), `env` (native values),
and `timeout_ms` (default 5,000). The supervisor uses a 60-second case
execution budget per suite, and adds the longest `timeout_ms` that is itself over 30 seconds
(first-look waits for cron). It kills the case process group on timeout.

Fixture JSON has an `entries` array. Each entry supplies a relative `path`
and `kind` (`directory`, `file`, or `symlink`). List each parent directory
explicitly. Files can supply UTF-8 `text` or `hex` bytes and a `repeat` count
for deterministic data. Directories and files accept an octal string
`mode` and integer `mtime` in UTC epoch seconds. Links supply `target`,
including dangling targets. The materializer creates links without
following them and applies directory modes and mtimes after their children.

Use `inputs/<id>.in` for optional stdin and
`golden/<id>.{out,err,status}` for the expected result. In the `out` and
`err` files, `{version:NAME}` stands for the version in `userland/NAME/Cargo.toml`.
Use it wherever a command prints its version, so a version bump changes no golden.
In an `out` file, `{uname:X}` stands for the field that `uname -X` selects, where X is
`s`, `n`, `r`, `v`, or `m`. `{random:6}` accepts six letters or digits that the command
chose, and `{random}` in the case's `tree` file then names the same file. `{hex:8}` accepts eight
lowercase hexadecimal digits, so uuidgen's random and time-based UUIDs are five `{hex:N}` fields
between literal hyphens and the fixed version digit. An `out` file may hold several such fields.
Each matches the bytes at its own place, and `{random}` names the first `{random:N}`. Stdout and stderr are bytes, with a leading
program name before `:` normalized to `{prog}` in stderr. Status is an exit
code or `signal:N`, followed by a newline. `stdout_prefix_bytes` closes the
read end of the capture pipe after that many bytes, for producers such as
`yes`. `stdout_closed` gives fd 1 the read end of a pipe so writes get
`EBADF` even on runtimes that reopen missing standard descriptors.
Each capture is limited to 1 MiB. The [yes invocation] and [common options]
manual sections define the interface for the hand-written `yes` goldens.

Where an answer depends on the architecture, the suite's `hosts.tsv` has a row of
three fields with a tab between them. On an x86_64 box, `ID golden x86_64` takes
the case's files from `hosts/x86_64/golden/ID.{out,err,status,tree}`, and
`ID stdout x86_64` takes only its output, from `hosts/x86_64/ID.out`.
`ID golden breenix` takes the files from `hosts/breenix/golden` on every box; the first row
that fits the box counts. A golden without a tree leaves the shared one, and `ID.x86_64.tree` is for
that architecture alone. The other rows are for Wonderland's tests on other systems.

`ID breenix-unsupported WORD` says that a case is not for Breenix, and why. The case does not
run, its status is `unsupported` with the word as its `reason`, and the counts have it apart
from the cases that passed and failed. A suite is whole when each case passed or is of this
kind. btest knows these words, each for something that
[Breenix does not have](../../../docs/abi/kernel-user-abi.md#what-breenix-does-not-have), and
refuses a suite with any other. A fault never gets a word.

| Word | What Breenix does not have |
|---|---|
| `deadline-scheduling` | the policy SCHED_DEADLINE |
| `ip-tunnels` | IP tunnels, and so the device tunl0 |
| `noatime-attribute` | the file attribute A |
| `sysctl-keys` | keys of /proc/sys such as `kernel.core_modes` and `net.ipv4.neigh.*` |

The runner's suite includes `fixtures/wrong-usage-help.out`. Substitute it
for `golden/usage-help.out` in a disposable suite copy to exercise the
failing diff. The regular golden matches the runner's usage message.

[yes invocation]: https://www.gnu.org/software/coreutils/manual/html_node/yes-invocation.html
[common options]: https://www.gnu.org/software/coreutils/manual/html_node/Common-options.html

## Outputs and decoder cases

Use `"tree":["input","input.gz",{"path":"out","mtime":true}]` to compare
`golden/<id>.tree` after stdout, stderr, and status. This example checks
whether the input survived, records the compressed file, and walks the
output directory with fixed modification times. Capture with
`bcapture --linux` (`build/wonderland/tools/bcapture/README.md`). A case with both
`steps` and a `tree` is `manual`, because bcapture records only one of them. Use relative paths
with no empty, dot, or parent components. A path can use the same hex
object as an argument. A symlink is a leaf, including a dangling link.

Each line contains the hex path and either `missing` or the type, octal mode,
UID:GID, byte size, hex link target, optional mtime in epoch seconds, and
SHA-256 of regular file data. A dash marks an omitted field. IDs matching
the scratch owner's IDs are written as `self`. Directory sizes are recorded
as 0 because their storage format varies. Later hard links name the first
path for the same device and inode. Traversal sorts siblings by native bytes.
The stream has the same 1 MiB limit as stdout.

The supervisor budgets 64 MiB of regular file data per suite. It sums the
largest observed allocation per case at setup, during ordinary child polls,
and before cleanup. Hard links count once per case. Sparse holes are free.
This is a sampled budget. A file created and deleted between polls can
escape observation. The independent file size and address space limits
still apply.

For example, a malformed input test can start with this manifest row.

```json
{"id":"short","argv":["-dc"],"source":"gnu",
 "fuzz":{"seed":17,"count":8,"mutation":"truncate","status":1,
         "steps":100000,"memory":33554432}}
```

Put the original bytes in `inputs/short.in` (1 byte to 1 MiB). Capture
and replay independently generate `short-0` through `short-7`, each with its
own goldens. The seed is an unsigned 64-bit integer. Use 1 to 4096 cases.
`truncate` drops a nonempty suffix, `flip` toggles one bit, and `length`
changes a four-byte field at the optional byte `offset` (default 0).
Pick seeds whose mutations make the reference exit with the declared
nonzero status (1 through 123). Capture refuses unexpected successes.

On replay, `memory` bounds the child's address space in bytes, up to
64 MiB. The decoder must charge work in its loop, stop at
`BTEST_STEP_LIMIT`, and append a separate final line `BTEST_STEPS=N` to
stderr. Report the attempted count if the budget runs out. The supervisor
rejects missing, nonpositive, or excessive counts, removes this line,
and compares the diagnostic. The wall-clock timeout covers a stalled
decoder. The reference sees ordinary stdin without the meter.

## Process and terminal cases

These reserved case `env` keys configure the supervisor. It removes them
before exec. Use `"source":"manual"` for dynamic fixture expectations.

* `"BTEST_PROCESS":"alive"` starts two uniquely named children of the
  supervisor. Each acknowledges readiness through a pipe. The supervisor
  checks the name, PID, and parent before launching the program.
  Use `{pid}`, `{name}`, `{peer_pid}`, `{peer}`, `{parent}`, `{uid}`, and
  `{fixture_exe}` in argv, stdout, or stderr. For example, `["-s","{name}"]` expects `{pid}` and
  a newline. Select only these children for signals or priority changes.
  Set the value to a terminating signal number such as `"9"` to require
  that signal as the first child's exit cause. The peer must exit normally.
  The supervisor reaps a signalled worker while capturing the command.
  Use `"exit"` for the first worker or `"exit-peer"` for the second.
  Set `BTEST_EXIT_ON` to the complete first stdout line, including its
  newline. For example, pidwait's count of one releases the selected
  worker while the other stays alive. A missing cue fails the case.
* `BTEST_STDOUT_LINES` compares the first specified number of complete
  lines after placeholder expansion. Capture still drains stdout and
  checks the output limit, stderr, and exit status.
* `"BTEST_IPC":"segment"` creates a private 12 KiB shared memory segment with
  mode 0640 for the case, and removes it afterwards. `queue` creates a message
  queue, and `semaphores` a set of five. The runner compares the heading and the
  object's own row, with one space between fields. It replaces the identifier,
  the owner, the creation time, and the creator's PID with `{id}`, `{owner}`,
  `{time}`, and `{pid}` when they match the object.
* `"BTEST_TERMINAL":"1"` connects stdin and stdout to a raw 80-column,
  24-row PTY with TERM=xterm. Supply a short key sequence in the case input.
  Match the terminal bytes including escapes. Stderr remains separate.
* `"BTEST_TIME":"1"` enables `{time}` in expected stdout and stderr.
  It consumes unsigned decimal digits with an optional fractional part.
  For a clock use `{time}:{time}:{time}`. Other bytes compare literally.
* For a dedicated privileged suite set `"BTEST_ROOT":"1"` in each case,
  review its program and fixtures, then run
  `BTEST_ALLOW_ROOT=PACKAGE btest run PACKAGE` on the box. This runs
  the staged supervisor and program as root with a fresh private directory
  under the btest state directory. Mixed-privilege manifests are rejected.
  Use the ordinary account for other suites. Clock cases must save and
  restore the original time even on failure.
* In a privileged suite, `"BTEST_UNPRIVILEGED":"1"` runs one case's command
  as the btest account, with no supplementary groups, in a case directory
  that account owns with all that is in it. It can enter the directory only once it has all
  of it. Use it for the refusal a privileged command gives
  other callers. Declare it `run unprivileged` in the suite's `hosts.tsv`;
  bcapture runs the reference as user and group 65534.
* `"BTEST_INSTALLED":"1"` has the btest account start the installed program itself, so that
  its set-user-ID or set-group-ID bit counts. Such a case shows that the program has its
  rights: without them it gives another answer. A privileged suite needs
  `BTEST_UNPRIVILEGED` with it. Without `--installed` the case does not run, and its status
  is `unsupported` with the reason `installed-only`. bcapture starts the reference with
  the bit in force too, as user and group 65534.
* In a privileged suite, `"BTEST_ACCOUNTS":"1"` runs one case's command as
  root with its case directory as the root directory (chroot(2)), so the
  command reads the fixture's `etc/passwd`, `etc/group`, and `etc/shadow`
  and not the box's. The case needs a fixture with those three files. The
  supervisor copies the program and the box's `/bin/sh` once for the suite,
  and links them into the directory, at the program's own path and `bin/sh`.
  They do not count against the suite's scratch budget. The directory has no `/dev`, so a fixture supplies any
  file the command writes there, such as a regular `dev/kmsg`, and the
  command reaches its terminal only through descriptors it already holds.
  bcapture mounts the same three files over the reference image's.
  For a remote run, set `BTEST_ALLOW_ROOT=PACKAGE` on the local
  `bdev test PACKAGE` invocation. Each approved package must be named
  explicitly. For several privileged suites, list their exact names
  separated by commas in BTEST_ALLOW_ROOT. There is no wildcard.
* Use a current supervisor for the privileged `hostname` suite. It saves
  the node name, applies `BTEST_HOST_INITIAL` when specified, checks uname
  against `BTEST_HOST_EXPECT` (defaulting to the initial name), and restores
  and verifies the saved bytes after each child, including on timeout.
* The four console command suites use `BTEST_CONSOLE` under `BTEST_ROOT`.
  Run on a resting text console with getty on tty1 through tty6 and
  tty7 and tty8 reserved for the fixture. The supervisor compares
  /dev/vcsN and console requests against docs/console/contract.md.
  The openvt probe injects A and Enter through /dev/uinput only after
  checking the session, stdin, stdout, and stderr. The supervisor
  restores foreground and log routing outside the case process group.
  The font is fixed at boot. The fixture protects the keyboard mode
  and the two key positions it exercises.
* Run the privileged `adjtimex` suite on a Breenix machine that nothing
  is timing, with the current btest. The supervisor snapshots the clock, supplies
  distinct `{frequency}`, `{tick}` and `{offset}` arguments, checks the
  kernel settings and shared clock page, then restores the original rate,
  elapsed wall time, and error bounds before the final readback.

### Text console

Run `BTEST_ALLOW_ROOT=chvt bdev test chvt` and
`BTEST_ALLOW_ROOT=fgconsole bdev test fgconsole` separately on a text
console. The supervisor saves the foreground VT for each `BTEST_VT` case
and verifies restoration after the child exits or times out. The `switch`
case passes a different VT as `{other}`. The `active` case selects it
before the query. The `next` case expects the kernel's free VT number or
the no-free-terminal error. The `unchanged` cases check for side effects.

The `console` cases run the console suite's chvt checks against the staged
binary. The non-root check acquires tty7 without taking it from another
session, checks the marker in `/dev/vcs7` and the displayed pixels, then
restores the foreground and releases the spare. The helper uses btest's
monotonic deadline to reap the detached probe. The supervisor gives the
final foreground switch a separate five seconds to complete. The bad-number case
expects tty7 and tty8 to be unallocated. Before an image update, build the
temporary btest with `BTEST_SUITE_CONSOLE` set to the absolute path of
the matching staged `chvt-console_test`. Installed builds use
`/usr/libexec/breenix/chvt-console_test`.

## Scripted terminals

A case with `steps` runs in a new session with a controlling PTY.
Use this instead of BTEST_TERMINAL. Set TERM in the case environment.
The initial window is 24 rows by 80 columns with the same cooked settings
on both systems. The slave supplies standard input and output. An
`inputs/<id>.in` file supplies a separate stdin pipe, even when empty.
Standard error still has its own golden. For example, a case can use

```json
{
  "id": "prompt",
  "source": "gnu",
  "argv": [],
  "env": {"TERM": "xterm"},
  "steps": [
    {"wait": "Ready", "row": 1, "col": 1},
    {"screen": true, "colors": true},
    {"send": {"hex": "1b5b42"}},
    {"resize": true, "rows": 30, "cols": 100},
    {"wait": "Next", "row": 2, "col": 1},
    {"send": "q"},
    {"exit": true}
  ]
}
```

Coordinates start at one. Wait for stable text before sending input.
For a prompt with a variable prefix use `"any_col":true` instead of
`col` to require the text on a particular row. When results can appear
before a query is complete, add `"prompt":{"row":6,"text":"/bir","cursor_col":5}`
to the result wait. The wait checks the requested text on the result row
and the prompt from column one on the prompt row, with only spaces after
it and the cursor at the specified column on that row. It ignores other rows.
This records one set of terminal settings. An immediately following
screen step captures the same display before the next PTY read.

For a write error with PTY input, use only `{"exit":true,"stdout_closed":true}`
and no input file. The child has the slave on stdin, a read-only pipe on
stdout, and no controlling terminal. The runner still records settings
before launch and after exit.

A leading resize sets
the launch geometry before exec. A leading signal waits for the first
byte of PTY output, including after initial resizes. A silent child
times out. Use a text wait when the program prints before it is ready.
Use `{"signal":15}` or `{"signal":1}` for termination or hangup.
Finish with exit. A missed wait reports the current display. The case
deadline covers the entire script. libvt answers terminal queries on the
master and processes output, including alternate-screen changes.

The output golden records window size, flags, line discipline and control bytes before
launch, at each matched wait, and after exit. Screen steps record text,
cursor position and visibility, with optional color and attribute runs.
An undecodable byte has a separate hex record at its cell. Exit also
records the final screen. Capture an alternate screen before quitting.
For changing process data, `{"exit":true,"terminal_only":true}` compares
the exit status, stderr and terminal records without the final display.
For a sequence that leaves no mark on the screen, `{"exit":true,"output":true}`
records the PTY's output bytes as hex in place of that display.

The signal numbers follow signal(7) and the key bytes follow termios(3).
After sending Ctrl-Z use `{"stopped":true}` to require a waitpid(2) stop
and record the job's settings, then `{"signal":18}` to continue the group.
For a key that terminates by signal, require its number with
`{"exit":true,"expect_signal":3}` (SIGQUIT). Both forms run the program
as a foreground job with a parent in its session. As in an interactive
shell the parent reclaims the terminal on signal death and restores its
settings. The stop and normal-exit records measure the program's own
cleanup, including the SIGTERM cases in watch and top.
See tools/bcapture for generating these records with the Linux driver.
