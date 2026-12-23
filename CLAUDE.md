# Breenix OS

## Boot path program (read first)

Bring-up work follows `docs/boot-path.md`: one milestone at a time, in boot order, each
gated by a single ARM64 `--features testing` boot that prints the milestone's stages from
`docs/boot-path.json`. For that work the one-boot gate replaces the soak, repeated-boot,
ratchet and evidence-document requirements elsewhere in this file.

## Hardware and source safety (operator rulings; these override everything below)

- Never attach gdb, a gdbstub or any other debugger to an HVF-accelerated QEMU (the macOS `--gpu-gl` and HVF boots). Removing a breakpoint aborts QEMU in `hvf_arch_update_guest_debug` and leaves a crash dialog on the operator's screen (2026-10-22 and 10-24). Diagnose those boots with serial output, trace counters and proc files. The GDB guidance below applies only to TCG QEMU.
- The R240 is reached only through beast's boot loop (`metal-run`). Never contact its iDRAC or management controller (no Redfish, no IPMI) and never change its fans. Never write the BCM5720 NIC's APE.
- The R240 is a development machine that stays on and is updated in place (operator, Dec 23 2026; this replaces ruling S27). Update only what changed. Programs: sync them, no reboot. Kernel: `metal-run install-persistent --kernel-only`, which sends the kernel over SSH and reboots. An unmerged branch's kernel may run there for a test. A paired install or network recovery is only for a disk format change, a boot manager change, or a repair.
- One change has the R240 at a time, for minutes. Before its turn, merge current main and build. Bring one kernel and the changed programs from that same commit, run only the cases the change can affect, and hand over. The coordinating session gives out the turns.
- Do not compile or test what a change cannot affect.
- No GPL or other copyleft code, and nothing from NVIDIA's proprietary driver. Permissive sources (nouveau's MIT files, envytools, Mesa) may be cited. Never commit VBIOS contents or other card firmware dumps.
- The C library is clean-room, written from ISO C, POSIX and the Linux man pages. Never port, vendor or read musl, glibc, newlib or bionic.
- Follow the [clean-room OS research rule](.claude/skills/os-research/SKILL.md), which prohibits reading other OS implementations, copyleft emulator source, or other libc implementations.
- Never change a shared suite, case, runner or threshold to make one backend pass. Fix the defect at its source.


## Debugging is code-first (absolute, operator 2026-11-05)

"The only time we do boots is when we've specifically instrumented them to answer some ambiguity that comes from the code. But it all starts with reading the code to understand where the root cause could be."

- Debugging any failure starts with reading the code to find where the root cause could be. Use the captures that already exist as evidence: serial, census and memory owners. Compare failing boots with clean ones.
- Reproduce the mechanism deterministically off the hardware where possible: a host test, a model or fixture loop, or a targeted case that forces the ordering. It must fail before the fix and pass after it.
- Boot only to answer a specific ambiguity the code reading left open. Add the instrumentation for that question, and write the prediction down before the boot. Diagnostics stay on in every boot and are written out only on failure; never toggle them per boot.
- Never boot to see if a failure happens again, to collect samples, or to fish. Back-to-back diagnostic boots change timing and create heisenbugs: nine of them failed to reproduce #2740, while one code read found the cause.
- A fix is proven by the code reading and a deterministic test that fails on the old code and passes on the fix, then one acceptance boot per affected suite at the final head. Never run N-in-a-row boot streaks to "prove" a fix (operator, 2026-11-05: "the theater of 10 boots in a row").

## Project Overview

Breenix is a production-quality x86_64 operating system kernel written in Rust. This is not a toy or learning project - we follow Linux/FreeBSD standard practices and prioritize quality over speed.

## Project Structure

```
kernel/            # Core kernel (no_std, no_main), ARM64 and x86_64
libs/              # libbreenix, clean-room C library, graphics/font/GUI and support crates
userspace/         # Programs, shell, utilities and the guest-side suites
sdk/               # Developer SDK builder, compiler wrappers, templates and tests
parallels-loader/  # ARM64 UEFI loader for Parallels and VMware
xtask/             # Build/run orchestrator and boot-stage catalog
src/               # Host-side QEMU launcher binaries
scripts/           # Build, disk-image, gate, VM and lint scripts
docker/qemu/       # QEMU gate scripts and their shell libraries
tools/             # Run Inspector, gdb-chat, MCP server, host-test crates, Linux probes
tests/             # Host tests, structural guards and fixtures
vendor/            # Pinned third-party reference material (vendor/kepler)
fonts/             # TrueType fonts installed into guest images
docs/              # boot-path, efforts, suites, gui, sdk, user guide
.agents/skills/    # Agent skills (see .agents/skills/README.md)
```

## Build & Run

As of 2026-10-18 (S23), x86-64 requires evidence from x86-metal using the metal boot loop,
not x86 QEMU. The main-path targets are ARM64 QEMU, Parallels and VMware.
[The execution policy](docs/x86-execution-policy.md) supersedes earlier x86 QEMU
landing and gate requirements. x86 builds and metal builds remain available; only
`BREENIX_ALLOW_X86_QEMU=1` set by the operator enables an exceptional QEMU boot.

### Effort lanes run on ARM64 QEMU

Effort lanes (`<effort id>/<lane>` from `docs/efforts/path.json`) build and race on ARM64 QEMU only; Parallels and VMware are backported in the catch-up once that effort is green on ARM64 QEMU (operator, 2026-10-15). Only regression fixes for finished efforts and the catch-up itself use other targets.

The x86-led efforts (`server`, `users`, `filesystem`, `toolchain`, whose targets list `x86-metal`) invert this: their lanes iterate and prove on the R240 first, then the catch-up brings ARM64 QEMU, Parallels and VMware to the same bar (operator decision D6, 2026-10-20; `docs/metal/server-plan.md`). <!-- claim-lint:ok: docs/metal/server-plan.md records D6 as a normative target policy, not completed boot evidence. -->

<!-- claim-lint:ok: tests/effort_target_guard_test.py exercises the target table and published metal ancestry. -->
`scripts/effort-target-guard.py` applies this restriction on x86, Parallels and VMware to main-path lanes only; metal lanes may use them for landing gates. On `x86-metal`, main-path lane history is refused even with catch-up unless its effort lists `x86-metal`, and every commit outside `origin/main` must be first-parent reachable from a pushed `metal-*` branch (including `metal-stream/definition`) or a pushed lane of such an effort. For main-path lanes on x86, Parallels and VMware, it refuses a commit when any commit in its history that origin/main lacks is also in an effort lane's history, on origin or in a local branch; a `fix/*` or `scratch/*` name exempts nothing, and it refuses when origin cannot be read. `run.sh` (`--x86`, `--btrt --x86`, `--parallels`, `--vmware`, and `--dry-run` to check only) run it before building; `breenix-runs run x86 --dry-run` checks it before printing the plan; every x86-64 QEMU boot runs it again in `qemu_host_lock_acquire` and in `qemu-uefi`. `breenix-runs run x86` retains only historical planning: pass `BREENIX_ALLOW_X86_QEMU=1` with `--dry-run`, and optionally `--catchup` to check catch-up eligibility. It cannot execute x86 QEMU, even with the override. Parallels and VMware record catch-up in `<serial log>.launch.json`. Vigil has no catch-up field.

### Interactive Mode

Use `./run.sh` for interactive development with graphical display:

```bash
./run.sh              # ARM64 with native cocoa display (default)
./run.sh --headless   # ARM64 serial output only
```

**Display:**
- ARM64: Native window (cocoa) - no VNC needed
- x86-64: physical display through the x86-metal boot loop

### Test Scripts

Test scripts are located in `docker/qemu/`:

**x86-64:** Use `scripts/metal/metal-run` for the x86-metal boot loop.
Legacy x86 QEMU scripts are refused by default under S23.

**ARM64:**
- `./docker/qemu/run-aarch64-boot-test-native.sh` - Native ARM64 boot test (needs a kernel built with `--features boot_tests`)
- `./docker/qemu/run-aarch64-boot-test-strict.sh` - Strict ARM64 boot test (needs a kernel built with `--features boot_tests`)
- `./docker/qemu/run-aarch64-prod-profile-boot-test.sh` - Production-profile ARM64 boot test (builds and boots the shipped no-features kernel itself)

**Parallels (ARM64 hardware testing):**
- `./run.sh --parallels` - Build and boot on Parallels Desktop VM (recommended)
- `./scripts/parallels/build-efi.sh --kernel` - Build kernel + EFI image
- `./scripts/parallels/deploy-to-vm.sh --boot` - Deploy image and boot VM

### Parallels VM Workflow (CRITICAL)

When testing on Parallels Desktop, **always ensure the previous VM instance is completely stopped** before deploying and booting a new image. Parallels can get into a stuck "stopping" state that causes the new image to be ignored.

**Correct workflow:**
```bash
# 1. Force-stop any running/stuck VM
prlctl stop breenix-dev --kill 2>/dev/null || true
# If stuck in "stopping" state, restart Parallels service:
#   sudo pkill -9 -f prl_disp_service   (requires terminal with sudo)

# 2. Build fresh kernel (touch forces recompile)
touch kernel/src/drivers/xhci/mod.rs
scripts/parallels/build-efi.sh --kernel

# 3. Deploy (writes new EFI image to HDS, truncates serial log, fresh NVRAM)
# Preferred: use run.sh which properly truncates serial log + deletes NVRAM
# NOTE: run.sh --parallels tails serial indefinitely; run in background or
#       manually start the VM after build-efi.sh
> /tmp/breenix-parallels-serial.log   # Truncate serial log
rm -f ~/Parallels/breenix-dev.pvm/NVRAM.dat  # Fresh UEFI state
scripts/parallels/deploy-to-vm.sh --boot

# 4. Wait for boot (~15s) + heartbeats (~30-40s for 3 heartbeats)
sleep 50

# 5. Read serial log (contains ALL output since truncation)
cat /tmp/breenix-parallels-serial.log
```

**WARNING: Never read `/tmp/breenix-parallels-serial.log` from a previous boot.**
The file persists across reboots unless explicitly truncated. Always truncate it
before starting the VM and wait for a full boot before reading it.

**If the VM gets stuck in "stopping" state:**
The only reliable fix is `sudo pkill -9 -f prl_disp_service` to restart the
Parallels service. This requires a terminal with sudo access (not available from
agent context). Ask the user to run this if the VM is stuck.

### Standard Workflow

```bash
# Build the kernel first (x86-64)
cargo build --release --features testing,external_test_bins --bin qemu-uefi

# Prove x86-64 through the x86-metal boot loop (see docs/metal/README.md)

# Build ARM64 kernel for the native/strict boot-test gates below
# Kernel code must use the soft-float target; userspace keeps aarch64-breenix.json.
# run-aarch64-boot-test-native.sh and -strict.sh pin boot_tests-only markers, so
# build with --features boot_tests for them (omit it only for
# run-aarch64-prod-profile-boot-test.sh, which builds its own no-features kernel).
cargo build --release --features boot_tests --target aarch64-breenix-kernel.json -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64

# Run ARM64 boot test
./docker/qemu/run-aarch64-boot-test-native.sh
```

### Logs

Test output goes to `/tmp/breenix_boot_N/` or `/tmp/breenix_kthread_N/`:
```bash
# View kernel log from test 1
cat /tmp/breenix_boot_1/serial_kernel.txt

# View user output from test 1
cat /tmp/breenix_boot_1/serial_user.txt
```

### GDB Debugging

GDB debugging is fully supported. See the "GDB-Only Kernel Debugging" section below for details.

## Development Workflow

### No builds or tests in GitHub

Breenix never builds, tests or checks anything in GitHub Actions or any other hosted CI: the repository has no
`.github/workflows`, and Actions is turned off for it. Every check (host tests, the suite verdict, the Rust fork
pin's `check-release` and `check-reachable`) runs locally or on beast, and lands with the PR's own evidence.
Never add a workflow file.

### Agent-Based Development (MANDATORY)

**The main conversation is for ORCHESTRATION ONLY.** Never execute tests, run builds, or perform iterative debugging directly in the top-level session. This burns token context and leads to session exhaustion.

**ALWAYS dispatch to agents:**
- Build verification and compilation checks
- GDB debugging sessions (via gdb_chat.py)
- Code exploration and codebase research
- Any task that may require multiple iterations or produce verbose output

**The orchestrator session should only:**
- Plan and decompose work into agent-dispatchable tasks
- Review agent reports and synthesize findings
- Make high-level decisions based on agent results
- Coordinate multiple parallel agent investigations
- Communicate summaries and next steps to the user

**Anti-pattern (NEVER DO THIS):**
```
# DON'T run kernel directly - ALWAYS use GDB
cargo run --release --bin qemu-uefi
cargo run -p xtask -- arm64-boot-stages
# DON'T grep through large outputs in main session
cat target/output.txt | grep ...
```

**Correct pattern:**
```
# DO use GDB for kernel debugging
printf 'break kernel::kernel_main\ncontinue\ninfo registers\nquit\n' | python3 tools/gdb-chat/scripts/gdb_chat.py

# DO dispatch to an agent for GDB sessions
Task(subagent_type="general-purpose", prompt="Use gdb_chat.py to debug the
clock_gettime syscall. Set breakpoint, examine registers, report findings.")
```

When a debugging task requires multiple iterations, dispatch it ONCE to an agent with comprehensive instructions. The agent will iterate internally and return a summary. If more investigation is needed, dispatch another agent - don't bring the iteration into the main session.

### Feature Branches (REQUIRED)
Never push directly to main. Always:
```bash
git checkout main
git pull origin main
git checkout -b feature-name
# ... do work ...
git push -u origin feature-name
gh pr create --title "Brief description" --body "Details"
```

### Code Quality - ZERO TOLERANCE FOR WARNINGS

**Every build must be completely clean.** Zero warnings, zero errors. This is non-negotiable.

When you run any build or test command and observe warnings or errors in the compile stage, you MUST fix them before proceeding. Do not continue with broken builds.

**Honest fixes only.** Do NOT suppress warnings dishonestly:
- `#[allow(dead_code)]` is NOT acceptable for code that should be removed or actually used
- `#[allow(unused_variables)]` is NOT acceptable for variables that indicate incomplete implementation
- Prefixing with `_` is NOT acceptable if the variable was meant to be used
- These annotations hide problems instead of fixing them

**When to use suppression attributes:**
- `#[allow(dead_code)]` ONLY for legitimate public API functions that are intentionally available but not yet called (e.g., `SpinLock::try_lock()` as part of a complete lock API)
- `#[cfg(never)]` for code intentionally disabled for debugging (must be in Cargo.toml check-cfg)
- Never use suppressions to hide incomplete work or actual bugs

**Proper fixes:**
- Unused variable? Either use it (complete the implementation) or remove it entirely
- Dead code? Either call it or delete it
- Unnecessary `mut`? Remove the `mut`
- Unnecessary `unsafe`? Remove the `unsafe` block

**Before every commit, verify:**
```bash
# Build must complete with 0 warnings
cargo build --release --features testing,external_test_bins --bin qemu-uefi 2>&1 | grep -E "^(warning|error)"
# Should produce no output (no warnings/errors)
```

### Testing Integrity - CRITICAL

**NEVER fake a passing test.** If a test fails, it fails. Do not:
- Add fallbacks that accept weaker evidence than the test requires
- Change test criteria to match broken behavior
- Accept "process was created" as proof of "process executed correctly"
- Let CI pass by detecting markers printed before the actual test runs

If a test cannot pass because the underlying code is broken:
1. **Fix the underlying code** - this is the job
2. Or disable the test explicitly with documentation explaining why
3. NEVER make the test pass by weakening its criteria

A test that passes without testing what it claims to test is worse than a failing test - it gives false confidence and hides real bugs.

### Claim Discipline - REQUIRED

A round that touches markdown, Rust, Python, shell, or text-file prose runs
`scripts/claim-lint.py` before requesting review, lints each commit message
before making the commit, and records each invocation and its exit status in
the round's notes:

```
claim-lint: scripts/claim-lint.py                          -> exit 0
claim-lint: scripts/claim-lint.py --files /tmp/pr-body.md   -> exit 0
claim-lint: scripts/claim-lint.py --commit-msg /tmp/msg.txt -> exit 0
```

The review slot checks for those lines the way it checks gate serials. A round
with no claim-lint line is itself a review finding. What the tool reaches and
what it measurably does not: `docs/claim-linting.md`.

### Testing
- Host tests validate code and tooling; guest boot-path gates validate kernel execution.
- Host tests run without ignored cases; architecture-specific tests use cfg scoping.
- Guest testing boots require `USERSPACE TEST REPORT DONE` and the required producer stages.
- UEFI boot coverage runs through the required boot-path gate; the retired BIOS harness is removed.

### Commits
All commits co-authored by Ryan Breen and Claude Code.

## Documentation

### Visual Progress Dashboard
**Public Dashboard**: https://v0-breenix-dashboard.vercel.app/
**v0.dev Chat ID**: `cyf9cfWiKi2` (https://v0.dev/chat/cyf9cfWiKi2)
- Interactive visualization of POSIX compliance progress
- 12 subsystem regions with completion percentages
- Phase timeline showing current position (Phase 9)

**Updating the Dashboard**: Use the `collaboration:ux-research` skill to update the v0.dev dashboard.
When features are completed, invoke the skill to update progress percentages and feature lists.

### Master Roadmap
`planning/PROJECT_ROADMAP.md`, in the local planning repository, tracks:
- Current development status
- Completed phases (✅)
- In progress (🚧)
- Planned work (📋)

Update after each PR merge and when starting new work.

### Structure
- `docs/boot-path.md`, `docs/boot-path.json` - Boot-path milestones and stages
- `docs/efforts/` - The effort path (`path.json`) and each effort's plan
- `docs/suites/` - Suite manifests and the suite runner contract
- `docs/gui/` - Graphics, window manager, UI testing and GUI apps plan
- `docs/sdk/` - Developer SDK documentation
- `planning/` - Historical investigations and campaign records, kept in the maintainers' local planning
  repository and not published; a `planning/...` path in a comment or document names a file there

## Userland Development Stages

The path to full POSIX libc compatibility is broken into 5 stages:

### Stage 1: libbreenix (Rust) - ✅ ~80% Complete
Location: `libs/libbreenix/`

Provides syscall wrappers for Rust programs:
- `process.rs` - exit, fork, exec, getpid, gettid, yield
- `io.rs` - read, write, stdout, stderr
- `time.rs` - clock_gettime (REALTIME, MONOTONIC)
- `memory.rs` - brk, sbrk
- `errno.rs` - POSIX errno definitions
- `syscall.rs` - raw syscall primitives (syscall0-6)

**Usage in test programs:**
```rust
use libbreenix::{io::println, process::exit, time::now_monotonic};

#[no_mangle]
pub extern "C" fn _start() -> ! {
    println("Hello from userspace!");
    let ts = now_monotonic();
    exit(0);
}
```

### Stage 2: Rust Runtime - 📋 Planned
- Panic handler for userspace
- Global allocator (using brk/sbrk)
- `#[no_std]` program template
- Core abstractions (File, Process types)

### Stage 3: Breenix's own C library - 📋 Planned
- C-compatible ABI wrappers
- stdio (printf, scanf, etc.)
- stdlib (malloc, free, etc.)
- string.h, unistd.h functions

**The C library is a clean-room implementation written for Breenix (operator decision, 2026-10-07).**
Breenix will not port, vendor or link musl, glibc, newlib, bionic or any other existing libc.
- Implement from the specifications only: ISO C, POSIX (the Open Group Base Specifications) and the Linux
  man pages for ABI and errno behaviour. Never read, copy or adapt another libc's source, including when
  debugging; the kernel's own syscall ABI and published standards are the references.
- Linux syscall numbers and struct layouts are interface facts and may come from the published ABI headers
  or kernel documentation; implementations may not.
- `libs/libbreenix-libc` is the seed. Rust std on Breenix and the SDK will sit on this library.
- `/bin/sh` and `/bin/ash` are psh, and the commands come from `userland/`. The musl stand-in is retired;
  no new work may take a dependency on musl or glibc.
- BusyBox is not part of Breenix (ruling DEV-559): no build, image, test, fixture, or oracle uses it. The libc
  suite tests the library with C programs of our own written from POSIX (its `posix-sys` category covers
  processes, files, regular expressions, ctype, libgen, and broken-down time), and the toolchain suite's
  on-box milestone builds Breenix's own C workload (`toolchain/corpus/c-workload`).

### Stage 4: Shell - 📋 Planned
Requires: Stage 3, filesystem syscalls, pipe/dup
- Command parsing
- Built-in commands (cd, exit, echo)
- External command execution
- Piping and redirection
- Job control (requires signals)

### Stage 5: Coreutils - 📋 Planned
Requires: Stage 4, full filesystem
- Basic: cat, echo, true, false
- File ops: ls, cp, mv, rm
- Dir ops: mkdir, rmdir
- Text: head, tail, wc

## 🚨 Parallels VM Testing — MANDATORY RESTART PROTOCOL 🚨

When testing on the Parallels VM (`breenix-dev`), you **MUST** follow this exact restart procedure before every new test. Skipping any step may leave a stale VM running, producing misleading serial logs.

### VM Restart Validation (REQUIRED BEFORE EVERY BOOT)

```bash
# Step 1: FORCIBLY stop the VM (kill, not graceful shutdown)
prlctl stop breenix-dev --kill

# Step 2: VALIDATE it is completely offline — poll until confirmed stopped
# Run this in a loop until you see "stopped"
prlctl status breenix-dev
# Expected output: "breenix-dev stopped"
# If not stopped yet, wait 2 seconds and try again. Never skip this check.

# Step 3: TRUNCATE the serial log (it accumulates across boots)
> /tmp/breenix-parallels-serial.log

# Step 4: Start the VM
prlctl start breenix-dev

# Step 5: Wait for boot (at least 30 seconds for USB enumeration to complete)
```

**Why this matters:**
- `prlctl stop` without `--kill` can leave the VM in a stopping state for seconds
- The serial log at `/tmp/breenix-parallels-serial.log` accumulates across boots — reading stale data from a previous boot looks identical to fresh data
- A "restarted" VM that was never stopped still has the old kernel running

**Shell snippet for safe restart:**
```bash
prlctl stop breenix-dev --kill
while ! prlctl status breenix-dev | grep -q stopped; do sleep 1; done
> /tmp/breenix-parallels-serial.log
prlctl start breenix-dev
```

## Build Configuration

- Custom target: `x86_64-breenix.json`
- Nightly Rust with `rust-src` and `llvm-tools-preview`
- Panic strategy: abort
- Red zone: disabled for interrupt safety
- Features: `-mmx,-sse,+soft-float`

## 🚨 PROHIBITED CODE SECTIONS 🚨

The following files carry the tightest constraints in the tree. They are hot paths: what is prohibited in them is *what you put there*, not the act of editing them.

### Tier 1: Highest Scrutiny (repairs that live here, and features that belong at system call entry)

**Standing policy (operator, 2026-09-04 and 2026-12-22).** Edit a Tier-1 file when the defect lives in it. The system call entry files (`kernel/src/syscall/handler.rs`, `kernel/src/syscall/entry.asm`, and the ARM64 `syscall_entry.rs` and `syscall_entry.S`) may also be edited to add a feature that belongs there. The operator, on the hook that runs seccomp filters (ruling DEV-666): "I'm fine with the hook. I trust our kernel enough that touching syscall isn't scary anymore. No blanket ban needed." The timer files and `syscall/time.rs` take repairs only. Do not contort a change to route around a file, and do not ship a known-live defect because its home is on this list. The conditions are:

1. **The change belongs here.** It repairs this file's own behaviour or, in a system call entry file, adds something that has to run at system call entry. It is not instrumentation, a convenience, or a workaround for a defect that lives elsewhere.
2. **Small, and committed alone.** The smallest change that does the job, in its own commit (one commit may hold both architectures' entries), so the diff can be read on its own.
3. **Separately reviewed, and explained in the PR body.** The PR says which file, why the change belongs there, and what it costs on the path. A reviewer signs off on that commit specifically.
<!-- claim-lint:ok: 6 of 6 constraints listed in the next item (logging macros,
     locks, heap allocation, string formatting, page-table/mapping operations,
     I/O) are stated verbatim elsewhere in this same file and predate the
     2026-09-04 ruling: the "Detecting Violations" red-flag list below and the
     "MANDATORY RULES" list in the interrupt/syscall section. The ruling
     relaxed the edit gate and 0 of those 6. #737. -->
4. **The absolute constraints are unchanged.** In these files, still never: `log::*` / `serial_println!` / any logging macro, any lock (`try_lock()` with a direct-hardware fallback only), any heap allocation, any string formatting, any page-table walk or memory-mapping operation, any I/O. The timing budgets still bind -- interrupt handlers target <1000 cycles, and the syscall entry/exit path stays minimal. A change that adds any of those is refused whatever its justification.
<!-- claim-lint:ok: the next item is an instruction to a future author, not a
     measurement of this tree. The worked example it points at is #737's, whose
     reproduction and mutation-tested ratchet are recorded at
     planning/green-program/nic-bus/737-DF-ORACLE-2026-09-04.md sections 3
     and 4. #737. -->
5. **Prove it on the hardware path.** A Tier-1 edit lands with boot evidence, not with a build. Use GDB and the tracing framework to understand a defect; never add a log statement to one of these files to find it.

Worked example: #737's fix is a single `cld` in `kernel/src/interrupts/timer_entry.asm` -- the direction flag is inherited across an interrupt gate, so the defect has no other home. It shipped as one instruction, in one commit, with an oracle boot and a source-level ratchet either side of it.

| File | Reason |
|------|--------|
| `kernel/src/syscall/handler.rs` | Syscall hot path - ANY logging breaks timing tests |
| `kernel/src/syscall/time.rs` | clock_gettime precision - called in tight loops |
| `kernel/src/syscall/entry.asm` | Assembly syscall entry - must be minimal |
| `kernel/src/interrupts/timer.rs` | Timer fires every 1ms - <1000 cycles budget |
| `kernel/src/interrupts/timer_entry.asm` | Assembly timer entry - must be minimal |

### Tier 2: High Scrutiny (explain why GDB is insufficient)
| File | Reason |
|------|--------|
| `kernel/src/interrupts/context_switch.rs` | Context switch path - timing sensitive |
| `kernel/src/interrupts.rs` | Interrupt dispatch - timing sensitive |
| `kernel/src/task/kthread.rs` | kthread_entry runs with interrupts enabled - log deadlocks |
| `kernel/src/task/workqueue.rs` | worker_thread_fn runs with interrupts - log deadlocks |
| `kernel/src/gdt.rs` | GDT/TSS - rarely needs changes |
| `kernel/src/per_cpu.rs` | Per-CPU data - used in hot paths |

### When Modifying These Files

<!-- claim-lint:ok: the approval gate this list used to carry ("Get explicit
     user approval before making any changes") was removed for BOTH tiers on
     2026-09-04. Each removal rests on its own operator ruling, and neither
     ruling is this round's invention:
       * Tier 1 -- R156, operator, 2026-09-04, verbatim "make tier 1 changes if
         necessary". What replaces the gate is the five conditions above.
       * Tier 2 -- operator, 2026-08-12, "Tier-2 files are editable when the
         approach needs it; do not contort to avoid them", recorded in-repo at
         planning/teardown-unification/P3-RERATIFICATION-2026-08-15.md
         lines 82-83, 99 and 180. That ruling predates this file's wording by
         three weeks; this edit is CLAUDE.md catching up to it, and R156 is not
         what authorises it.
     Item 2's narrowing to diagnostic-only additions is likewise a second
     relaxation, disclosed at the item itself rather than folded into the
     first. #737. -->

Before editing a Tier-1 or Tier-2 file:

1. **Say why the change belongs in this file** - fix a defect in the file it lives in
2. **Explain why GDB debugging is insufficient** for this specific problem, if what you are adding is diagnostic rather than a repair. A repair does not owe this explanation; anything you are adding in order to *observe* the path does, and the answer had better not be "logging". (Narrowed 2026-09-04 from an unconditional requirement, which read as if a one-instruction repair had to argue against a debugger first.)
<!-- claim-lint:ok: the next item is unchanged in substance from the list it
     replaces; 1 of 1 edit to it in this round added "and the tracing
     framework" to the remedy half of the sentence. The prohibition itself is
     restated below under "Detecting Violations" and in the interrupt/syscall
     section. #737. -->
3. **Never add logging** - use GDB breakpoints and the tracing framework instead
4. **Remove any temporary debug code** before committing
5. **Test via GDB, and land with boot evidence** - a passing build is not acceptance for a change on these paths

**Neither tier requires operator approval as a precondition any more** (Tier 1: operator rulings R156, 2026-09-04, and DEV-666, 2026-12-22; Tier 2: operator ruling of 2026-08-12). What replaces it is the rest of this section: Tier 1 additionally carries the five numbered conditions above - the change belongs here, small and committed alone, explained in the PR body and separately reviewed, absolute constraints unchanged, and it lands with boot evidence rather than with a build. Tier 2 carries this list. The absolute constraints below bind on both tiers regardless.
<!-- claim-lint:ok: 2 of 2 rulings named here are cited, not asserted: R156 is
     quoted verbatim in planning/green-program/nic-bus/
     737-FIX-2026-09-04.md section 2, and the 2026-08-12 Tier-2 ruling is
     recorded at planning/teardown-unification/
     P3-RERATIFICATION-2026-08-15.md:82. The boot-evidence clause is condition
     5 of the Tier-1 list restated, an instruction to a future author, not a
     measurement. #737. -->

### Detecting Violations

Look for these red flags in these files:
- `log::*` macros
- `serial_println!`
- `format!` or string formatting
- Raw serial port writes (`out dx, al` to 0x3F8)
- Any I/O operations

## Interrupt and Syscall Development - CRITICAL PATH REQUIREMENTS

**The interrupt and syscall paths MUST remain pristine.** This is non-negotiable architectural guidance.

### Why This Matters

Timer interrupts fire every ~1ms (1000 Hz). At 3 GHz, that's only 3 million cycles between interrupts. If the timer handler takes too long:
- Nested interrupts pile up
- Stack overflow occurs
- Userspace never executes (timer fires before IRETQ completes)

Real-world example: Adding 230 lines of page table diagnostics to `trace_iretq_to_ring3()` caused timer interrupts to fire within 100-500 cycles after IRETQ, before userspace could execute a single instruction. Result: 0 syscalls executed, infinite kernel loop.

### MANDATORY RULES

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

**Stub functions for assembly references:**
If assembly code calls logging functions that were removed, provide empty `#[no_mangle]` stubs rather than modifying assembly. See `kernel/src/interrupts/timer.rs` for examples.

### 🚨 MANDATORY: Use the Tracing Framework for Debugging 🚨

**DO NOT add log statements to debug kernel issues.** The tracing framework exists specifically for this purpose and is the ONLY acceptable approach for kernel observability.

**Why logs are FORBIDDEN:**
- `log::*` and `serial_println!` use locks → deadlocks in interrupt/syscall paths
- Logging changes timing behavior → heisenbugs (bugs that disappear when you try to observe them)
- Log output is ephemeral → you lose the data when the system crashes
- Logs pollute the codebase → technical debt accumulates

**What to use instead:**

#### 1. DTrace-Style Tracing Framework (PRIMARY)

The kernel has a lock-free tracing subsystem in `kernel/src/tracing/`:

```rust
// Events are automatically recorded if tracing is enabled
// Built-in providers: SYSCALL_PROVIDER, SCHED_PROVIDER, IRQ_PROVIDER

// To add custom trace points:
use kernel::tracing::{trace_event, trace_count};
trace_event!(MY_PROVIDER, MY_EVENT, payload as u32);
trace_count!(MY_COUNTER);
```

**Inspect via GDB:**
```gdb
# Dump all trace data to serial
call trace_dump()

# Dump last 20 events
call trace_dump_latest(20)

# Dump counters
call trace_dump_counters()

# Direct memory inspection
print TRACE_ENABLED
print SYSCALL_TOTAL.per_cpu[0].value
x/100xg &TRACE_BUFFERS
```

**Inspect via /proc:**
```bash
cat /proc/trace/enable      # Check if tracing is enabled
cat /proc/trace/events      # List available trace points
cat /proc/trace/buffer      # Read trace buffer
cat /proc/trace/counters    # Read counter values
```

**Automated testing:**
```bash
# Dump and validate tracing state via GDB
./scripts/test_tracing_via_gdb.sh

# Parse a memory dump
python3 scripts/trace_memory_dump.py --parse /tmp/trace_buffers.bin --validate
```

#### 2. GDB Breakpoints and Memory Inspection

```bash
./tools/gdb-chat/scripts/gdb_session.sh start
./tools/gdb-chat/scripts/gdb_session.sh cmd "break kernel::syscall::handler::syscall_handler"
./tools/gdb-chat/scripts/gdb_session.sh cmd "continue"
./tools/gdb-chat/scripts/gdb_session.sh cmd "info registers"
```

#### 3. QEMU Interrupt Tracing (for interrupt-level issues)

```bash
BREENIX_QEMU_DEBUG_FLAGS="int,cpu_reset" ./run.sh --headless
```

#### 4. raw_serial_char() (LAST RESORT for truly critical paths)

Only use this when the tracing framework itself cannot be used (e.g., in the tracing code itself). See section below.

### 🔴 LAST RESORT: raw_serial_char() for Truly Critical Paths

**PREFER THE TRACING FRAMEWORK** (`kernel/src/tracing/`) over raw_serial_char(). The tracing framework is lock-free and designed for exactly this purpose.

Only use raw_serial_char() when:
- Debugging the tracing framework itself
- Debugging code that runs before tracing is initialized
- You need single-character breadcrumbs and the tracing framework is insufficient

**The standard logging infrastructure (`log::*`, `serial_println!`) CANNOT be used in:**
- Context switch code (`context_switch.rs`)
- Kernel thread entry (`kthread_entry` in `kthread.rs`)
- Workqueue worker threads (`worker_thread_fn` in `workqueue.rs`)
- Any code that runs with interrupts enabled where timer interrupts could fire

**Why:** The logger uses locks. If a timer interrupt fires while holding the logger lock, and the interrupt handler (or context switch path) tries to log, you get a **deadlock**. This manifests as:
- New kthreads never executing (they hang in kthread_entry trying to log)
- Workqueue workers hanging on their first log statement
- System appearing frozen with only the idle thread running

**The ONLY acceptable debugging output in these paths is `raw_serial_char()`:**

```rust
/// Raw serial debug output - single character, no locks, no allocations.
#[inline(always)]
fn raw_serial_char(c: u8) {
    unsafe {
        use x86_64::instructions::port::Port;
        let mut port: Port<u8> = Port::new(0x3F8); // COM1 data port
        port.write(c);
    }
}

// Usage: Mark execution points with single characters
raw_serial_char(b'A');  // Entered function
raw_serial_char(b'B');  // Passed checkpoint
raw_serial_char(b'X');  // Error path
```

**Rules for raw_serial_char():**
- Single characters only (no strings, no formatting)
- No locks, no allocations, no function calls that might allocate
- Use letters/numbers as breadcrumbs to trace execution flow
- Check output in `target/xtask_user_output.txt` (COM1) not boot_stages (COM2)
- Remove or keep as comments after debugging - they have ~zero overhead

**Real-world example (January 2025):** Adding `log::info!()` to `kthread_entry()` caused all newly-spawned kthreads to deadlock. The workqueue shutdown test hung because the worker thread never started executing. Root cause: timer interrupt fired while kthread_entry held the logger lock, context switch tried to log, deadlock. Fix: remove all log statements, use raw_serial_char() markers instead.

### Code Review Checklist

Before approving changes to interrupt/syscall code:
- [ ] No `serial_println!` or logging macros
- [ ] No page table operations
- [ ] No locks without try_lock fallback
- [ ] No heap allocations
- [ ] Timing-critical paths marked with comments

## GDB-Only Kernel Debugging - MANDATORY

**ALL kernel execution and debugging MUST be done through GDB.** This is non-negotiable.

Running the kernel directly (`cargo run`, `cargo test`, `cargo run -p xtask -- arm64-boot-stages`) without GDB:
- Provides only serial output, which is insufficient for timing-sensitive bugs
- Cannot inspect register state, memory, or call stacks
- Cannot set breakpoints to catch issues before they cascade
- Cannot intercept panics to examine state
- Burns context analyzing log output instead of actual debugging

### Interactive GDB Session (PRIMARY WORKFLOW)

Use `gdb_session.sh` for persistent, interactive debugging sessions:

```bash
# Start a persistent session (keeps QEMU + GDB running)
./tools/gdb-chat/scripts/gdb_session.sh start

# Send commands one at a time, making decisions based on results
./tools/gdb-chat/scripts/gdb_session.sh cmd "break kernel::syscall::time::sys_clock_gettime"
./tools/gdb-chat/scripts/gdb_session.sh cmd "continue"
# Examine what happened, then decide next step...
./tools/gdb-chat/scripts/gdb_session.sh cmd "info registers rax rdi rsi"
./tools/gdb-chat/scripts/gdb_session.sh cmd "print/x \$rdi"
./tools/gdb-chat/scripts/gdb_session.sh cmd "backtrace 10"

# IMPORTANT: Use tracing framework for kernel observability
./tools/gdb-chat/scripts/gdb_session.sh cmd "call trace_dump()"
./tools/gdb-chat/scripts/gdb_session.sh cmd "call trace_dump_latest(20)"
./tools/gdb-chat/scripts/gdb_session.sh cmd "call trace_dump_counters()"

# Get all serial output (kernel print statements)
./tools/gdb-chat/scripts/gdb_session.sh serial

# Stop when done
./tools/gdb-chat/scripts/gdb_session.sh stop
```

This is **conversational debugging** - you send a command, see the result, think about it, and decide what to do next. Just like a human sitting at a GDB terminal.

### Tracing Framework Memory Dump (VALIDATION)

For automated testing and validation, use the tracing memory dump scripts:

```bash
# Run automated GDB test that dumps and validates tracing state
./scripts/test_tracing_via_gdb.sh

# Parse an existing memory dump
python3 scripts/trace_memory_dump.py --parse /tmp/breenix_trace_test/trace_buffers.bin --validate
```

This captures an atomic snapshot of the tracing buffers and validates:
- Event counts and types
- Timestamp monotonicity
- Expected events (TIMER_TICK, CTX_SWITCH, etc.)

### GDB Chat Tool (Underlying Engine)

The session wrapper uses `tools/gdb-chat/scripts/gdb_chat.py`:

```bash
# Can also use directly for scripted debugging
printf 'break kernel::kernel_main\ncontinue\ninfo registers\nquit\n' | python3 tools/gdb-chat/scripts/gdb_chat.py
```

The tool:
1. Starts QEMU with GDB server enabled (`BREENIX_GDB=1`)
2. Starts GDB and connects to QEMU on localhost:1234
3. Loads kernel symbols at a *guessed* x86_64 PIE base (the real per-boot base
   isn't known yet at connect time -- run `resync-symbols` after boot output
   appears; see "Symbol Loading" below)
4. Accepts commands via stdin, returns JSON responses with serial output included
5. **No automatic interrupt** - you control the timeout per command

### Essential GDB Commands

**Setting breakpoints:**
```
break kernel::kernel_main              # Break at function
break kernel::syscall::time::sys_clock_gettime
break *0x10000047b60                   # Break at address
info breakpoints                       # List all breakpoints
delete 1                               # Delete breakpoint #1
```

**Execution control:**
```
continue                               # Run until breakpoint or interrupt
stepi                                  # Step one instruction
stepi 20                               # Step 20 instructions
next                                   # Step over function calls
finish                                 # Run until current function returns
```

**Inspecting state:**
```
info registers                         # All registers
info registers rip rsp rax rdi rsi     # Specific registers
backtrace 10                           # Call stack (10 frames)
x/10i $rip                             # Disassemble 10 instructions at RIP
x/5xg $rsp                             # Examine 5 quad-words at RSP
x/2xg 0x7fffff032f98                   # Examine memory at address
print/x $rax                           # Print register in hex
```

**Kernel-specific patterns:**
```
# Check if syscall returned correctly (RAX = 0 for success)
info registers rax

# Examine userspace timespec after clock_gettime
x/2xg $rsi                             # tv_sec, tv_nsec

# Check stack frame integrity
x/10xg $rsp

# Verify we're in userspace (CS RPL = 3)
print $cs & 3
```

### Debugging Workflow

1. **Set breakpoints BEFORE continuing:**
   ```
   break kernel::syscall::time::sys_clock_gettime
   continue
   ```

2. **Examine state at breakpoint:**
   ```
   info registers rip rdi rsi          # RIP, syscall args
   backtrace 5                          # Where did we come from?
   ```

3. **Step through problematic code:**
   ```
   stepi 10                             # Step through instructions
   info registers rax                   # Check return value
   ```

4. **Inspect memory if needed:**
   ```
   x/2xg 0x7fffff032f98                 # Examine user buffer
   ```

### Symbol Loading

**The x86_64 kernel's runtime load base is NOT a fixed constant.** The bootloader
crate loads the kernel PIE at a runtime-chosen free virtual address slot and
prints it once as `virtual_address_offset: 0x...` on serial early in boot.
This has been observed to differ boot-to-boot on the exact same binary (e.g.
`0x8000000000` vs `0x10000000000`) -- it depends on the UEFI memory map the
bootloader is handed, not on anything in the kernel binary itself.

Because QEMU is halted at reset (`-s -S`) when `gdb_chat.py` connects, this
offset is not yet knowable at connect time, so `add-symbol-file` is issued
against a best-effort guess (`KERNEL_BASE_X86`) and the `start()` response
marks `"symbols_verified": false` with an `UNVERIFIED guessed base` message.
**Do not trust `info symbol`/`backtrace` against that guess.** After
continuing past the point where the bootloader has printed its
`virtual_address_offset:` line (e.g. via a breakpoint, or an interrupt once
serial shows kernel output), run:
```
resync-symbols
```
This re-anchors the symbol table to the real per-boot offset parsed from
serial and reports whether the guess was correct or had to be corrected. Only
after this should `info symbol $pc` / `backtrace` be trusted. (ARM64 does not
need this -- its ELF VMAs are already correct at load time.)

If symbols still don't resolve after `resync-symbols`, verify with:
```
info address kernel::kernel_main
```

### When to Use GDB vs Boot Stages

**Use boot stages** (`cargo run -p xtask -- arm64-boot-stages`) for:
- Verifying a fix works
- Checking that all subsystems initialize
- CI/continuous testing
- Quick sanity checks

**Use GDB** for:
- Understanding why a specific failure occurs
- Examining register/memory state at a crash
- Stepping through complex code paths
- Debugging timing-sensitive issues where adding logs would change behavior

### Anti-Patterns

```bash
# DON'T add logging to hot paths (syscalls, interrupts) to debug issues
log::debug!("clock_gettime called");  # This changes timing!

# DON'T loop on adding debug prints - use GDB breakpoints instead
# If you're on your 3rd round of "add log, rebuild, run", switch to GDB
```

### GDB Debugging Example

```bash
# Start interactive GDB session
./tools/gdb-chat/scripts/gdb_session.sh start
./tools/gdb-chat/scripts/gdb_session.sh cmd "break kernel::syscall::time::sys_clock_gettime"
./tools/gdb-chat/scripts/gdb_session.sh cmd "continue"

# Examine state at breakpoint
./tools/gdb-chat/scripts/gdb_session.sh cmd "info registers rdi rsi"
./tools/gdb-chat/scripts/gdb_session.sh cmd "backtrace 10"

# Stop when done
./tools/gdb-chat/scripts/gdb_session.sh stop
```

## QEMU Process Cleanup

Stop only a process this run started, by the PID recorded when it started.
Do not use `pkill`, `killall`, or kill by process name or pattern.

## Work Tracking

<!-- claim-lint:ok: CLAUDE.md Work Tracking policy is a normative instruction, not a measured claim. -->
This repository is public. Never file or describe the operator's physical hardware (host disks, device names, hardware failures, filesystem-full events, container or VM names, addresses) in issues, pull requests, comments, or committed docs. A gate red caused by a host condition is described generically (a host storage fault, host contention) and the specifics stay off GitHub.

We use GitHub Issues (not Beads/bd, and not Markdown TODO files) for issue tracking. Run `gh issue list` to see open work and `gh issue create` to file new issues in this repo.
