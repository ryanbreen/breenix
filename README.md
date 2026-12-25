# Breenix

Breenix is a POSIX-oriented operating system with a kernel written in Rust. It
runs on ARM64 in QEMU, and on x86-64 on bare metal. It has a clean-room C library, a port of the Rust standard
library, the Breenish shell (`bsh`), POSIX utilities, users and permissions,
an SSH server, and a native C toolchain.
[Shell guide](docs/user-guide/bsh-shell-guide.md) · [Users design](docs/users/design.md) ·
[x86 execution policy](docs/x86-execution-policy.md)

![The Breenix desktop with Terminal, Bounce, and Preferences open](docs/images/desktop/desktop.png)

The desktop on ARM64 QEMU: Terminal running `bsh` with colored `ls` output, the
Bounce demo, and Preferences showing its Users pane.

BreenFS is Breenix's copy-on-write B-tree filesystem. It supports atomic commits,
data and metadata checksums with scrub, snapshots, and writable clones. QEMU
boots can use it as the root filesystem, and on the x86-64 server `/` and
`/home` are BreenFS. Power-cut tests cut a writer mid-commit, check the stopped
disk against the records the writer acknowledged, and boot recovery on the same disk.
[BreenFS design](docs/fs/breenfs-design.md) · [BreenFS format](docs/fs/breenfs-format.md) ·
[Power-cut writer](docs/suites/README.md#filesystem-power-cut-writer)

The desktop uses BreenGL for 2D graphics and `bwm` to compose windows and route
input. Apps include the `bterm` terminal, the `blauncher` app launcher,
Preferences (`bprefs`), and the Gus Kit drawing app.
[BreenGL](docs/gui/breengel.md) · [Window manager](docs/gui/bwm.md)

![The blauncher app launcher open over the desktop](docs/images/desktop/launcher.png)

The `blauncher` launcher, with its search field and list of apps.

![The Preferences Add User sheet](docs/images/desktop/preferences-add-user.png)

Preferences' Users pane with its Add User sheet, which asks for a full name, an
account name, a password, and whether the account is an administrator.

## Progress

The effort path defines 25 efforts, each with an outcome and milestones. A
milestone has one measure: boot-path stages (13 milestones), suite categories
that must pass (188), or POSIX system interfaces that must each be backed by a
dispatched syscall (10, one per POSIX-area effort from Files & I/O through
Networking). Kernel bring-up's seventh milestone is a retained x86 hardware
profile, outside main-path scoring. The plan lists ARM64 QEMU as a target for 25 of 25
efforts. The window
manager, UI test framework, and GUI applications are also measured on x86-64
bare metal. For the unattended server, users and permissions, copy-on-write
filesystem, and building on the box, x86-64 bare metal leads and ARM64
QEMU follows. Milestone state is scored from boot evidence by tooling
outside this repository, so this table lists milestones, not completion.
[Effort definitions and measurement](docs/efforts/README.md) ·
[Main effort plan](docs/efforts/path.json)

| Effort | Milestones | Also on x86-64 bare metal |
| --- | ---: | --- |
| Kernel bring-up | 7 | |
| Files & I/O | 11 | |
| Directories & links | 10 | |
| Processes | 9 | |
| Signals | 10 | |
| Time & timers | 5 | |
| Memory | 6 | |
| Threads | 8 | |
| IPC | 6 | |
| Terminals & job control | 6 | |
| Networking & sockets | 8 | |
| C library | 8 | |
| Rust std | 6 | |
| Shell & POSIX utilities | 5 | |
| Developer SDK | 5 | |
| GPU rendering | 9 | |
| Screen console & virtual terminals | 6 | |
| BreenGL graphics library | 14 | |
| Window manager | 13 | Yes |
| UI test framework | 9 | Yes |
| GUI applications | 11 | Yes |
| Unattended server | 9 | Yes, leads |
| Users and permissions | 6 | Yes, leads |
| Copy-on-write filesystem | 13 | Yes, leads |
| Building on the box | 12 | Yes, leads |

The separate x86-64 bare-metal path has six efforts: bring-up (4 milestones),
userspace (5), networking (9), storage (3), local console (4), and GT 710
graphics bring-up (28).
[Bare-metal plan](docs/efforts/metal.json)

The latest full-suite runs recorded in the repository are from December 10,
2026. On ARM64 QEMU, the first run at `d977ae6ba` passed 3,033 of 3,035 cases.
After fixes to two cases, re-runs of the two affected suites brought the result
to 19 of 19 suites and 3,035 of 3,035 cases. On the R240, the run at
`bcd1b57d9` passed 2,860 of 2,865 cases in 18 suites. Later boots passed each
of the five failed cases, and the breengel suite's memory reading was still
over its allowance.
[ARM64 run](docs/plans/arm64-regression-20261210.md) ·
[R240 run](docs/plans/r240-regression-20261210.md)

The building-on-the-box effort is a C toolchain written in Rust that is built
for and runs on Breenix. `bcc` is a C compiler with x86-64 and AArch64 code
generation. `bas` assembles x86-64 and AArch64 ELF64 objects, `bld` links
static and relocatable ELF64 files, `bar` writes deterministic archives, `bnm`
lists symbols, `bmake` is a POSIX make, and `brt` is the compiler runtime
(atomic libcalls and binary128 arithmetic). Breenix also runs hosted builds of
`rustc`, Cargo, and LLVM, which rebuild these tools on the box. The C11 cases
passed on both architectures on November 23, 2026.
[Toolchain workspace](toolchain/Cargo.toml) · [Toolchain suite](docs/suites/toolchain.json) ·
[Self-host suite](docs/suites/self-host.json) · [C11 coverage](toolchain/docs/c11-coverage.md)

### Performance against Linux

The ARM64 QEMU rig runs the same benchmarks on Breenix and on a stock Linux in
the same VM shape, with BreenFS on Breenix and ext4 on Linux. Its headline is
the geometric mean of per-row Breenix-to-Linux ratios over the OS table's
process, memory, disk, and network rows, oriented so that above 1, Breenix is
slower. Headline j, on main
`027197b56` on December 10, 2026, was 0.898 with a 95% bootstrap interval of
[0.830, 0.924] over 13 rows.
[Rig method](userspace/commands/bbench/RIG.md) · [Headline j](docs/plans/headline-j-20261210.md) ·
[Geomean script](userspace/commands/bbench/geomean.py)

## Build and boot ARM64

Run the commands below from the repository root. Use rustup with the pinned
`nightly-2025-06-24` toolchain and its components, Python 3.11 or newer,
clang/LLVM, and e2fsprogs. Start Docker Desktop for disk image creation on
macOS. On Linux, export `BREENIX_REPRODUCIBLE_EXT2=1` to build the disk image
without root privileges. For QEMU boots, install `qemu-system-aarch64`.
[Rust toolchain pin](rust-toolchain.toml) · [Disk image script](scripts/create_ext2_disk.sh)

The guest standard library is built from a separate Rust fork pinned in
`rust-fork.toml`. From a fresh checkout, clone the fork and let the sync
script prepare the pinned library in this tree. If you already have a clone,
point `BREENIX_RUST_FORK_SOURCE` to it.
[Rust fork pin](rust-fork.toml) · [Sync script](scripts/rust-fork.sh)

```sh
git clone --no-checkout "$(awk -F '"' '/^repo = / {print $2}' rust-fork.toml)" ../breenix-rust
BREENIX_RUST_FORK_SOURCE=../breenix-rust scripts/rust-fork.sh sync
```

Userspace and SDK builds use `rust-fork/library` by default. Set
`BREENIX_RUST_FORK_LIBRARY` to the `library` directory of a prepared fork to
override that path. The fork's Cargo patch for the Rust `libc` bindings must
resolve to this checkout's `libs/libc`.

### QEMU

Build the production kernel and userspace image without starting a VM, then
boot those artifacts to the serial shell. Add `--root-fs breenfs` to boot with
a BreenFS root instead of ext2.

```sh
scripts/boot-interactive.sh --mode shell --build-only
scripts/boot-interactive.sh --mode shell --no-build --no-display
```

On macOS, the desktop needs the GL-enabled QEMU build. Building it requires
access to the pinned QEMU fork. Quit the serial shell boot before starting
the desktop. [GL QEMU setup](docs/gui/qemu-gl.md)

```sh
scripts/build-qemu-gl.sh
scripts/boot-interactive.sh --mode desktop --gpu-gl
```

## x86-64 bare metal

The x86-64 target is a Dell PowerEdge R240 with a GeForce GT 710 GPU. The
`metal-run` boot loop stages the kernel and boot image for UEFI HTTP boot,
captures serial output, and powers the machine off when a test boot ends. A test
boot rewrites only the disk's test root partition.
[Bare-metal boot loop](docs/metal/README.md)

The disk also holds a persistent install. A Breenix boot manager on the EFI
system partition asks the boot host whether a test boot is pending, then either
starts the test path or boots the current or previous kernel slot. A kernel-only
flash replaces the kernel slot and keeps the system root. A paired upgrade
deploys a kernel slot together with a writable BreenFS clone of the running
system, commits or rolls back the two together, and keeps `/home` and shared
state such as `/etc` and `/root` outside the generation. The install moved
from ext2 to BreenFS through a migration that compares manifests of both copies
before cutover. The R240 is a development machine that stays on and is updated in place,
one change at a time.
[Boot manager and persistent install](docs/metal/README.md#boot-manager-and-persistent-install) ·
[Paired generations](docs/metal/paired-generations.md)

The unattended server suite runs from the boot host against a persistent
session: SSH by keys only, supervised services and logs, time
synchronization, clean reboot, watchdog recovery, the resting state that a
queued test boot preempts, and remote upgrades with rollback. The kernel's
own GT 710 driver covers display modes, command channels, copy-engine
transfers, and graphics contexts. The shared GPU suite runs on the R240 when
selected by name (`--suite gpu`), but the native backend is not yet admitted
for it, so an aggregate suite run leaves it out until the backend's milestone 8.7.
[Server categories](docs/suites/README.md#server-host-driven-persistent-categories) ·
[GT 710](docs/metal/gt710.md)

## Tests

Host checks cover Rust, Python, Swift, and kernel build profiles, including
image tooling, suite manifests, and verdict processing. `scripts/host-checks.py`
lists and runs them by group. The host test guide lists prerequisites and the
inputs to stage before a full run.
[Host tests](docs/host-tests.md) · [Host check runner](scripts/host-checks.py)

```sh
python3 scripts/host-checks.py groups
python3 scripts/host-checks.py run --group python-scripts
```

Guest boot gates check initialization stages. Most effort suites run in the
guest as PID 1 and report individual case results over serial, with a scored
panel on screen. The GUI apps suite runs as a child of init, which stays
PID 1. The server and GT 710 suites, and some filesystem and users
categories, run from the boot host instead. To watch one case on ARM64 QEMU, use the suite launcher.
Each ARM64 sweep also includes one strict boot of a kernel built with
`--features boot_tests`.
[Boot path](docs/boot-path.md) · [Suite contract](docs/suites/README.md) ·
[ARM64 sweep checks](docs/suites/README.md#required-arm64-sweep-checks)

```sh
scripts/boot-interactive.sh --mode suite --suite smoke --case process/getpid
# The suite launcher builds the normal kernel; the strict gate needs boot_tests.
cargo build --release --features boot_tests --target aarch64-breenix-kernel.json \
    -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64
docker/qemu/run-aarch64-boot-test-strict.sh 1
```

## Developer SDK

The host SDK cross-builds C, Rust std, and Rust no_std applications for
ARM64 and x86-64. It includes Breenix C headers and libraries, the prebuilt
Rust standard library, project templates, and tools to install programs into
an ext2 image. An application can build outside the Breenix source tree.
[SDK quick start](docs/sdk/quick-start.md) · [SDK reference](docs/sdk/reference.md)

## Repository layout

| Path | Contents |
| --- | --- |
| `kernel/` | ARM64 and x86-64 kernel, drivers, and filesystem code |
| `libs/` | Syscall wrappers, C library, graphics, and UI libraries |
| `userspace/` | System programs, desktop apps, the `bbench` benchmarks, and guest suites |
| `userland` | Commands, including the shell and the SSH server: a link to a Wonderland checkout |
| `toolchain/` | Native C toolchain and its test corpus |
| `sdk/` | SDK builder, drivers, templates, and tests |
| `parallels-loader/` | ARM64 UEFI loader |
| `scripts/`, `xtask/`, `docker/` | Build, image, boot, and test tooling |
| `tests/`, `tools/` | Host tests, run inspector, and other development tools |
| `docs/` | Boot contracts, effort plans, suite manifests, and subsystem guides |

## Where it came from

I began Breenix in November 2015. I wrote the older versions by hand, following
Philipp Oppermann's tutorials, [Writing an OS in Rust](https://os.phil-opp.com), and
toyed with taking them further, into network drivers, for example. When I brought
Breenix back in May 2025, it started from the same tutorials. Every line since then
has come from AI agents. Thank you, Philipp.

## Contributing

Use GitHub Issues for bug reports and work tracking. Open pull requests from
a topic branch and include the checks relevant to your change. See the project
instructions for target rules, debugging, and test evidence.
[Repository instructions](AGENTS.md) · [Development workflow](CLAUDE.md)

Most commands, and the terminal emulator library libvt, are in
[Wonderland](https://github.com/ryanbreen/wonderland). Clone it beside this
repository, or set `WONDERLAND` to its path. A build makes a worktree of its
main branch in `build/wonderland`, where `userland` and `libs/libvt` lead.
`scripts/lanes.py wonderland REF` moves that worktree to another commit or to a
checkout's. Wonderland's `libs/libbreenix/Cargo.toml` names the oldest Breenix
commit its commands need, so when work changes both, land Breenix's part first.

## License

Copyright (C) 2015-2026 Ryan Breen. Breenix is licensed under the GNU General Public
License, version 2 only ([LICENSE](LICENSE)). Third-party parts keep their own terms,
which [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES) lists.

A program for Breenix may have any license. [EXCEPTIONS.md](EXCEPTIONS.md) says that
system calls do not make a program a derived work, permits linking with the libraries
that programs use, and leaves the SDK's templates free of terms.

Wonderland and libvt have their own license, MIT OR Apache-2.0, and their notices list
the third-party data in them: [Wonderland's](https://github.com/ryanbreen/wonderland/blob/main/NOTICE),
[its commands'](https://github.com/ryanbreen/wonderland/blob/main/userland/NOTICE), and
[libvt's](https://github.com/ryanbreen/wonderland/blob/main/libs/libvt/NOTICE).

### Linux source

Linux source was read and followed for parts of the kernel. The record shows this at least
for deferred work (January 2026), USB (February and March 2026), and interrupts,
scheduling, wait queues, and disk, network, sound, and graphics drivers (April and May
2026). It also names Linux routines for some changes to processes, System V IPC, and TCP
(October 2026). An older version of Breenix ported Linux's e1000 network driver in 2020.

This repository also held Linux's code itself:

- A C port of Linux's USB driver, 1,689 lines long and off by default, was added to the
  kernel on February 27, 2026, and removed on October 18.
- Copies of 35 Linux source files were added on May 19 and 20, 2026, for reference. 29 were
  removed on August 4, and the last 6 on November 27.

All of it is still in the public history, under Linux's license and its authors' copyright.

From November 25, 2025, the instructions here for AI tools said to look at how Linux does
things, and named its source as a resource. The rule against reading Linux source came on
November 27, 2026. Between October and December 2026, many of these parts were removed or
written again. The record does not show that all of them were. The kernel's earlier history
may be used under GPL-2.0-only too.

Breenix was offered under MIT OR Apache-2.0 from December 25, 2026, until this license
replaced it. That offer could not cover what was derived from Linux. For the rest, copies
taken in that time keep those terms.
