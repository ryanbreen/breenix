# Breenix OS

Breenix is a production-quality operating system written in Rust, for ARM64 and x86-64. It follows Linux and
FreeBSD standard practice and puts quality before speed. `AGENTS.md` is a link to this file.

## Hardware and source safety (operator rulings; these override everything below)

- Never attach gdb, a gdbstub or any other debugger to an HVF-accelerated QEMU (the macOS `--gpu-gl` and HVF boots). Removing a breakpoint aborts QEMU in `hvf_arch_update_guest_debug` and leaves a crash dialog on the operator's screen (2026-10-22 and 10-24). Diagnose those boots with serial output, trace counters and proc files.
- The R240 is reached only through beast's boot loop (`metal-run`). Never contact its iDRAC or management controller (no Redfish, no IPMI) and never change its fans. Never write the BCM5720 NIC's APE.
- The R240 is a development machine that stays on and is updated in place (operator, Dec 23 2026; this replaces ruling S27). Update only what changed. Programs: sync them, no reboot. Kernel: `metal-run install-persistent --kernel-only`, which sends the kernel over SSH and reboots. An unmerged branch's kernel may run there for a test. A paired install or network recovery is only for a disk format change, a boot manager change, or a repair.
- One change has the R240 at a time, for minutes. Before its turn, merge current main and build. Bring one kernel and the changed programs from that same commit, run only the cases the change can affect, and hand over. The coordinating session gives out the turns.
- Do not compile or test what a change cannot affect.
- No GPL or other copyleft code from any other project, and nothing from NVIDIA's proprietary driver. Breenix's own license, GPL-2.0-only, does not change this. Permissive sources (nouveau's MIT files, envytools, Mesa) may be cited. Never commit VBIOS contents or other card firmware dumps.
- The C library is clean-room, written from ISO C, POSIX and the Linux man pages. Never port, vendor, or link musl, glibc, newlib, bionic, or any other existing libc, and never read, copy, or adapt another libc's source, including when debugging. Syscall numbers and struct layouts are interface facts and may come from the published ABI headers or kernel documentation; implementations may not. `libs/libbreenix-libc` is the library, and no new work may depend on musl or glibc.
- BusyBox is not part of Breenix (ruling DEV-559): no build, image, test, fixture, or oracle uses it.
- Follow the [clean-room OS research rule](.claude/skills/os-research/SKILL.md), which prohibits reading other OS implementations, copyleft emulator source, or other libc implementations.
- Never change a shared suite, case, runner or threshold to make one backend pass. Fix the defect at its source.
- Stop only a process this run started, by the PID recorded when it started. Never use `pkill`, `killall`, or a kill by process name or pattern.
- This repository is public. Never file or describe the operator's physical hardware (host disks, device names, hardware failures, filesystem-full events, container or VM names, addresses) in issues, pull requests, comments, or committed docs. Describe a gate failure caused by a host condition generically (a host storage fault, host contention).

## Debugging is code-first (absolute, operator 2026-11-05)

"The only time we do boots is when we've specifically instrumented them to answer some ambiguity that comes from the code. But it all starts with reading the code to understand where the root cause could be."

- Debugging any failure starts with reading the code to find where the root cause could be. Use the captures that already exist as evidence: serial, census and memory owners. Compare failing boots with clean ones.
- Reproduce the mechanism deterministically off the hardware where possible: a host test, a model or fixture loop, or a targeted case that forces the ordering. It must fail before the fix and pass after it.
- Boot only to answer a specific ambiguity the code reading left open. Add the instrumentation for that question, and write the prediction down before the boot. Diagnostics stay on in every boot and are written out only on failure; never toggle them per boot.
- Never boot to see if a failure happens again, to collect samples, or to fish. Back-to-back diagnostic boots change timing and create heisenbugs: nine of them failed to reproduce #2740, while one code read found the cause.
- A fix is proven by the code reading and a deterministic test that fails on the old code and passes on the fix, then, only when no host test can show the behavior, one boot of the single suite or case that the change drives. Never run N-in-a-row boot streaks to "prove" a fix (operator, 2026-11-05: "the theater of 10 boots in a row").

## Where things are

```
kernel/            # Core kernel (no_std, no_main), ARM64 and x86-64
libs/              # libbreenix, clean-room C library, and support crates; the graphics/font/GUI ones are links into breengel
breengel           # BreenGL, the drawing library: a link to build/breengel, a checkout that scripts/lanes.py breengel puts at the commit of breengel.toml
userland           # Wonderland's commands: a link into build/wonderland, a checkout that scripts/lanes.py wonderland moves
guskit             # Gus Kit, the drawing app: a link to build/guskit, a checkout that scripts/lanes.py guskit moves
userspace/         # System programs, Breenix's own commands (commands/), and the guest-side suites
sdk/               # Developer SDK builder, compiler wrappers, templates and tests
scripts/           # Build, disk-image, VM, and check scripts; scripts/metal/ is the R240's boot loop
docker/qemu/       # ARM64 QEMU gate scripts and their shell libraries
tools/             # bdev, Run Inspector, host-test crates
tests/             # Host tests, structure suites and fixtures
xtask/, src/       # Build orchestrator, boot-stage catalog, and QEMU launchers
docs/              # Everything below, and each subsystem's design
```

- [docs/lanes.md](docs/lanes.md): the build lanes, which keep warm outputs. Build there.
- [docs/dev-vm.md](docs/dev-vm.md): the ARM64 development VM and `bdev`.
- [docs/metal/README.md](docs/metal/README.md): the R240 and `metal-run`.
- [docs/host-tests.md](docs/host-tests.md): host tests, and the guard to run before one executes on macOS.
- [docs/suites/README.md](docs/suites/README.md): suite manifests and the runner contract.
- [docs/boot-path.md](docs/boot-path.md), [docs/efforts/README.md](docs/efforts/README.md): boot milestones and the effort plan.
- `planning/...` in a comment or document names a file in the maintainers' local planning repository, which is not published.

## Working

- Never push directly to main. Work on a branch and open a pull request. Commits are co-authored by Ryan Breen and Claude Code.
- Every commit message says what a running system needs, in two lines above the attribution lines:
  - `Kernel-sync: no`, or `Kernel-sync: yes, REASON`.
  - `Programs-sync: 3 (cpio, tar, unzip)`, or `Programs-sync: none`, or `Programs-sync: all, REASON`.
- A program needs syncing when its built bytes change, so count each one that links a changed library, not the files edited. Past about ten names, give the count and the library or toolchain that causes it. `all` needs a reason the diff shows.
- Do not guess the count. `cargo tree --manifest-path userland/Cargo.toml --workspace --target all --invert CRATE` lists the commands that can link a changed crate, without a build. `userspace/commands/Cargo.toml` is the other workspace.
- Sync without a dry run. The sync prints what it changes: compare that list with the commit's lines afterwards, and fix forward.
- The pull request description and the merge commit carry the two lines with the totals for the whole pull request. Build, sync, and test only what they say.
- Track work in GitHub Issues (`gh issue list`, `gh issue create`), not in Markdown TODO files.
- Breenix never builds, tests or checks anything in GitHub Actions or any other hosted CI: the repository has no `.github/workflows`, and Actions is turned off for it. Never add a workflow file. Checks run locally, and their results go in the pull request.
- After a kernel change, `scripts/run-structure-tests.sh` runs the structure suites that read the files it touched, and always `public_tree_structure`.
- Kernel code uses the soft-float targets (`aarch64-breenix-kernel.json` and the built-in `x86_64-unknown-none`); programs use `aarch64-breenix.json` and `x86_64-breenix.json`. Panics abort, and the red zone is off.

### Zero warnings

Every build is clean: zero warnings and zero errors. Fix what you see before going on, and fix it honestly:

- An unused variable is either used or removed. A leading `_` does not excuse an incomplete implementation.
- Dead code is either called or deleted. `#[allow(dead_code)]` is only for a public API function that is deliberately available and not yet called.
- Remove an unnecessary `mut`, and an unnecessary `unsafe` block.
- `#[cfg(never)]` is only for code turned off for debugging, and must be in Cargo.toml's check-cfg.

### Testing integrity

Never fake a passing test. Do not add a fallback that accepts weaker evidence, change criteria to match broken behavior, accept "process was created" as proof that it ran correctly, or pass on a marker printed before the test ran. Fix the code; if that is not possible now, disable the test openly and say why. A test that passes without testing what it claims is worse than a failing one.

Host tests validate code and tooling, and guest suites validate kernel execution. Host tests have no ignored cases; architecture-specific ones use cfg scoping. A guest testing boot needs `USERSPACE TEST REPORT DONE` and the stages its milestone names.

## 🚨 PROHIBITED CODE SECTIONS 🚨

The following files carry the tightest constraints in the tree. They are hot paths: what is prohibited in them is *what you put there*, not the act of editing them. Neither tier needs operator approval first (rulings of 2026-08-12, R156, 2026-09-04, and DEV-666, 2026-12-22).

### Tier 1: highest scrutiny (repairs that live here, and features that belong at system call entry)

Edit a Tier-1 file when the defect lives in it. The system call entry files (`kernel/src/syscall/handler.rs`, `kernel/src/syscall/entry.asm`, and the ARM64 `syscall_entry.rs` and `syscall_entry.S`) may also be edited to add a feature that belongs there (ruling DEV-666). The timer files and `syscall/time.rs` take repairs only. Do not contort a change to route around a file, and do not ship a known-live defect because its home is on this list. The conditions are:

1. **The change belongs here.** It repairs this file's own behaviour or, in a system call entry file, adds something that has to run at system call entry. It is not instrumentation, a convenience, or a workaround for a defect that lives elsewhere.
2. **Small.** The smallest change that does the job.
3. **Explained in the PR body.** The PR says which file, why the change belongs there, and what it costs on the path. The PR's one review covers it.
4. **The absolute constraints are unchanged.** In these files, still never: `log::*` / `serial_println!` / any logging macro, any lock (`try_lock()` with a direct-hardware fallback only), any heap allocation, any string formatting, any page-table walk or memory-mapping operation, any I/O. The timing budgets still bind -- interrupt handlers target <1000 cycles, and the syscall entry/exit path stays minimal. A change that adds any of those is refused whatever its justification.
5. **Prove it on the hardware path.** A Tier-1 edit lands with boot evidence, not with a build.

| File | Reason |
|------|--------|
| `kernel/src/syscall/handler.rs` | Syscall hot path - ANY logging breaks timing tests |
| `kernel/src/syscall/time.rs` | clock_gettime precision - called in tight loops |
| `kernel/src/syscall/entry.asm` | Assembly syscall entry - must be minimal |
| `kernel/src/interrupts/timer.rs` | Timer fires every 1ms - <1000 cycles budget |
| `kernel/src/interrupts/timer_entry.asm` | Assembly timer entry - must be minimal |

### Tier 2: high scrutiny

| File | Reason |
|------|--------|
| `kernel/src/interrupts/context_switch.rs` | Context switch path - timing sensitive |
| `kernel/src/interrupts.rs` | Interrupt dispatch - timing sensitive |
| `kernel/src/task/kthread.rs` | kthread_entry runs with interrupts enabled - log deadlocks |
| `kernel/src/task/workqueue.rs` | worker_thread_fn runs with interrupts - log deadlocks |
| `kernel/src/gdt.rs` | GDT/TSS - rarely needs changes |
| `kernel/src/per_cpu.rs` | Per-CPU data - used in hot paths |

An edit to either tier says why the change belongs in that file, adds no logging, leaves no temporary debug code, and lands with boot evidence. In both tiers, look for these red flags: `log::*` macros, `serial_println!`, `format!` or any other string formatting, raw serial port writes (`out dx, al` to 0x3F8), and any other I/O.

## Interrupt and Syscall Development - CRITICAL PATH REQUIREMENTS

The interrupt and syscall paths stay pristine. The timer fires about every millisecond; a handler that takes too long nests interrupts, overflows the stack, or keeps userspace from ever running. Adding 230 lines of page-table diagnostics to `trace_iretq_to_ring3()` once meant that no user instruction executed at all.

**In interrupt handlers (`kernel/src/interrupts/`):**
- NO serial output (`serial_println!`, `log!`, `debug!`)
- NO page table walks or memory mapping operations
- NO locks that might contend (use `try_lock()` with direct hardware fallback)
- NO heap allocations
- NO string formatting
- Target: <1000 cycles total

**In syscall entry/exit (`kernel/src/syscall/entry.asm`, `handler.rs`):**
- NO logging on the hot path
- NO diagnostic tracing by default
- Frame transitions must be minimal

Before approving a change to interrupt or syscall code, check that it has no `serial_println!` or logging macro, no page table operation, no lock without a `try_lock()` fallback, and no heap allocation, and that its timing-critical paths are marked with comments.

If assembly calls a logging function that was removed, provide an empty `#[no_mangle]` stub rather than changing the assembly. See `kernel/src/interrupts/timer.rs`.

### Observe with the tracing framework, never with logs

`log::*` and `serial_println!` take locks. A timer interrupt that arrives while the logger lock is held deadlocks as soon as the handler or the context switch logs, and logging changes the timing it is meant to show. They are forbidden in the paths above, in context-switch code, in `kthread_entry`, in `worker_thread_fn`, and in any code a timer interrupt can interrupt with that lock held.

- `kernel/src/tracing/` is lock-free: `trace_event!(PROVIDER, EVENT, payload)` and `trace_count!(COUNTER)`. Read it in the guest from `/proc/trace/{enable,events,buffer,counters}`.
- Where tracing itself cannot run (its own code, or before it is initialized), `raw_serial_char()` writes one character with no lock, no allocation, and no formatting. Remove it before committing.
- GDB works on a software-emulated (TCG) QEMU only; see [tools/gdb-chat](tools/gdb-chat/).
