# Breenix

Breenix is the operating system I've been fooling around with for a decade. The
kernel is written in Rust, it aims for POSIX, and it boots two ways: on ARM64 in
QEMU, and on [a real x86-64 server](docs/x86-execution-policy.md).

It has a lot more than a kernel now. There's a desktop, a filesystem, a C
library, [users and permissions](docs/users/design.md), a shell called
[`bsh`](https://github.com/ryanbreen/wonderland/blob/main/docs/commands/bsh.md), and a C compiler that runs on
Breenix itself. And I've created a completely new, Rust-only, zero-dependency
userland for it, [Wonderland](https://github.com/ryanbreen/wonderland), which is
where the commands and the SSH server come from.

These days we build it ourselves, from public documentation. But given how
extensively Breenix borrowed from and leaned on Linux along the way, it makes
sense for it to be under the GPL. [Why the GPL](#why-the-gpl) has that story.

![The Breenix desktop with Terminal, Bounce, and Preferences open](docs/images/desktop/desktop.png)

The desktop on ARM64 QEMU: Terminal running `bsh` with colored `ls`, `tree`, and
`grep` output, the Bounce demo, and Preferences showing its Users pane.

BreenFS is our own copy-on-write filesystem. It has snapshots, writable clones,
and checksums on everything, and my server runs on it. A filesystem is only as
good as what it does when the power goes out, so the tests stop a write halfway
through, then check that everything BreenFS said was saved is still there.
[BreenFS design](docs/fs/breenfs-design.md) · [BreenFS format](docs/fs/breenfs-format.md) ·
[Power-cut writer](docs/suites/README.md#filesystem-power-cut-writer)

The desktop is ours too. [BreenGL](docs/gui/breengel.md) draws it, and
[`bwm`](docs/gui/bwm.md) manages the windows. There's a terminal, an app
launcher, and Preferences.

Two projects began in this repository, and now have their own:
[Wonderland](https://github.com/ryanbreen/wonderland), the commands, and
[Gus Kit](https://github.com/ryanbreen/guskit), a drawing app. Both target Breenix,
and its images hold them.

![The blauncher app launcher open over the desktop](docs/images/desktop/launcher.png)

The `blauncher` launcher, with its search field and list of apps.

![The Preferences Add User sheet](docs/images/desktop/preferences-add-user.png)

Preferences' Users pane with its Add User sheet, which asks for a full name, an
account name, a password, your own password, and whether the account is an
administrator.

## Progress

Everything here is from about the last year and a half, since I relaunched
Breenix in earnest in May 2025. The decade before that was mostly me fooling
around.

I split the work into 25 efforts, from getting the kernel to boot all the way to
Breenix building its own C tools. Each has milestones, and a milestone counts
only when something measurable passes. The table shows how many milestones each
effort has, not how many are done.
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

The server has its own list of six: bring-up (4 milestones), userspace (5),
networking (9), storage (3), local console (4), and graphics on its GT 710 (28).
[Bare-metal plan](docs/efforts/metal.json)

The last full runs we recorded are from December 10, 2026. ARM64 finished at
3,035 of 3,035 cases, after we fixed two that failed the first time through. The
server passed 2,860 of 2,865, in the 18 suites that run together there. The
other five passed on later boots, but one graphics suite was still using more
memory than we allow it.
[ARM64 run](docs/plans/arm64-regression-20261210.md) ·
[R240 run](docs/plans/r240-regression-20261210.md)

Breenix also has its own C toolchain, written in Rust: a compiler (`bcc`), an
assembler, a linker, `make`, and the small tools around them. It runs hosted
builds of `rustc`, Cargo, and LLVM too, and can use them to rebuild that
toolchain on the box.
[Toolchain workspace](toolchain/Cargo.toml) · [Toolchain suite](docs/suites/toolchain.json) ·
[Self-host suite](docs/suites/self-host.json) · [C11 coverage](toolchain/docs/c11-coverage.md)

### Performance against Linux

I didn't want a toy that boots and then crawls, so we run the same benchmarks on
Breenix and on stock Linux, in the same size of virtual machine. On December 10,
2026, Breenix came out about 10% ahead across 13 process, memory, disk, and
network tests. The exact figure is 0.898, where 1 is a tie and lower is better
for Breenix, with a 95% interval of 0.830 to 0.924. That's ARM64 in QEMU, with
BreenFS on our side and ext4 on theirs.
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

Most commands, and the terminal emulator library libvt, are in
[Wonderland](https://github.com/ryanbreen/wonderland). Clone it beside this
repository, or set `WONDERLAND` to its path. A build makes a worktree of its
main branch in `build/wonderland`, where `userland` and `libs/libvt` lead.
`scripts/lanes.py wonderland REF` moves that worktree to another commit or to a
checkout's. Wonderland's `libs/libbreenix/Cargo.toml` names the oldest Breenix
commit its commands need, so when work changes both, land Breenix's part first.

[Gus Kit](https://github.com/ryanbreen/guskit) works the same way: clone it beside this
repository, or set `GUSKIT` to its path. Its worktree is `build/guskit`, where `guskit`
leads, `scripts/lanes.py guskit REF` moves it, and its `app/Cargo.toml` names the oldest
Breenix commit it needs.

The libraries that draw are [BreenGL](https://github.com/ryanbreen/breengel)'s, which the
kernel needs as well. Clone it beside this repository, or set `BREENGEL` to its path, and run
this once before the first build:

```sh
scripts/lanes.py breengel
```

It makes a worktree in `build/breengel`, where `breengel` leads, and through it a link in
`libs/` for each library. `breengel.toml` names the commit, so each Breenix has the BreenGL that
it was tried with, and a newer BreenGL comes with a change of that line.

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

The real machine is a Dell PowerEdge R240 with a GeForce GT 710 in it. It stays
on, and we update it in place, one change at a time.
[Bare-metal boot loop](docs/metal/README.md)

Its disk holds an installed Breenix and a separate partition for test boots. Our
boot manager checks whether a test is waiting. If not, it starts the installed
system, with the previous kernel kept as a spare. A bigger upgrade clones the
running system, changes the clone, and switches over, so we can go back.
`/home`, `/etc`, and `/root` stay out of it.
[Boot manager and persistent install](docs/metal/README.md#boot-manager-and-persistent-install) ·
[Paired generations](docs/metal/paired-generations.md)

The server tests cover what you'd want from a box nobody is sitting at: SSH with
keys only, services that restart, clean reboots, a watchdog, and upgrades that
roll back.

The GT 710 driver sets display modes and draws the graphics on the server's
screen. It's where we leaned hardest on other people's work: parts of it come
from the MIT-licensed nouveau, envytools, and Mesa projects, and
[the notices](THIRD_PARTY_NOTICES) credit them.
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
| `libs/` | Syscall wrappers, the C library, and links to the graphics and UI libraries |
| `userspace/` | System programs, desktop apps, the `bbench` benchmarks, and guest suites |
| `userland` | Commands, including the shell and the SSH server: a link to a Wonderland checkout |
| `guskit` | Gus Kit, the drawing app: a link to its checkout |
| `breengel` | BreenGL, the graphics and UI libraries: a link to its checkout |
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
has come from AI agents. My part has been
[the decisions](https://github.com/ryanbreen/wonderland/blob/main/DECISIONS.md),
including some that I got wrong. Thank you, Philipp, for starting so many of us out
on this really cool journey of discovery.

## Contributing

I think there's almost no world in which anyone else even grabs this and tries
to boot it. But if you do, what the hell, give me a shout:
[open an issue](https://github.com/ryanbreen/breenix/issues/new) and tell me how
it went, in whatever form you like. Nothing feeds those to the agents
automatically.

Otherwise it's the same deal as
[Wonderland](https://github.com/ryanbreen/wonderland#contributing): fork away,
and do what you like with it, within the GPL. It's hard to imagine a world in
which I'd accept code contributions, because it's easier to write the code than
to find a stopping point to review and merge it.
[Repository instructions](AGENTS.md) · [Development workflow](CLAUDE.md)

## License

Breenix is under version 2 of the GPL, and only version 2 ([LICENSE](LICENSE)).
Copyright (C) 2015-2026 Ryan Breen. The parts that came from other people keep their own
terms, listed in [THIRD_PARTY_NOTICES](THIRD_PARTY_NOTICES).

Programs you write for Breenix are yours, under any license you like.
[EXCEPTIONS.md](EXCEPTIONS.md) says so properly.

Wonderland and its terminal library, libvt, are MIT OR Apache-2.0, with notices of their
own, and so is Gus Kit. So is BreenGL, which lists the licenses of its fonts and its test data.
[Wonderland's](https://github.com/ryanbreen/wonderland/blob/main/NOTICE) ·
[its commands'](https://github.com/ryanbreen/wonderland/blob/main/userland/NOTICE) ·
[libvt's](https://github.com/ryanbreen/wonderland/blob/main/libs/libvt/NOTICE) ·
[Gus Kit's](https://github.com/ryanbreen/guskit/blob/main/NOTICE) ·
[BreenGL's](https://github.com/ryanbreen/breengel/blob/main/docs/origin.md)

### Why the GPL

I've taken a lot of different approaches in this repository, from its early days as a
learning kernel through the fall of 2026. Plenty along the way was inspired by Linux,
and some of it rose to the level of ports, usually unsuccessful ones, of this or that
component. That fall I switched to "we do our own thing" mode: we build everything
ourselves, with only public documentation as a reference. The exception is the
graphics driver, which builds on MIT-licensed work. Given that heritage, it makes
sense to stick with version 2 of the GPL here.

[Wonderland](https://github.com/ryanbreen/wonderland) is different. It is an explicit
attempt to create a new userspace under MIT OR Apache-2.0, and its [clean room
rules](https://github.com/ryanbreen/wonderland/blob/main/CLEAN-ROOM.md) document how
we keep that discipline.
