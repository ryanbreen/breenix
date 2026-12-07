# Hosted ARM64 toolchain optimization

DEV-299(4) calls for two hosted toolchains at matched release settings. The
[T-C measurement](measure-tc-20261206.md) found that the hosted compiler used
1.233–1.339× the distributed nightly's user CPU on Linux, while running the
same compiler on Breenix used 0.977–0.984× its Linux user CPU. The release
control moved five wall-time rows down. PGO moved all seven down. Neither
candidate moved a row up, so the ARM64 staging pins select PGO.

## Build settings

[`scripts/rust-fork.sh`](../../scripts/rust-fork.sh) verifies the library and
hosted source pins. The hosted compiler uses the [K5 bootstrap](../../toolchain/rust-host/k5/README.md)
and the [K4 LLVM cross build](../../toolchain/rust-host/k4/README.md). LLVM is
linked into `librustc_driver`, which the hosted `rustc` launcher loads through
the Breenix dynamic linker.

| Setting | Control and PGO | Source |
| --- | --- | --- |
| Rust revision | `a763a7dd70cc6bc97736aca5eabaf867b36477bf` | [Hosted fork pin](../../rust-fork.toml) |
| LLVM revision | `ed6566573eb21b00a3f87815e14ff766fd56ef42` (20.1.7) | [K5 ARM64 record](../../toolchain/rust-host/k5/aarch64.json) |
| Rust codegen units | `rust.codegen-units = 1`, `rust.codegen-units-std = 1` | [ARM64 distribution configuration change](https://github.com/rust-lang/rust/pull/133807), [pinned bootstrap reference](https://github.com/rust-lang/rust/blob/706f244db/bootstrap.example.toml) |
| Rust optimization | `rust.optimize = 3`, `rust.debug-assertions = false` | [Pinned bootstrap reference](https://github.com/rust-lang/rust/blob/706f244db/bootstrap.example.toml), [ARM64 distribution configuration change](https://github.com/rust-lang/rust/pull/133807) |
| Rust LTO | `rust.lto = "thin"` | [ARM64 distribution configuration change](https://github.com/rust-lang/rust/pull/133807) |
| LLVM optimization | CMake `Release`, `-O3 -DNDEBUG` | [Pinned bootstrap reference](https://github.com/rust-lang/rust/blob/706f244db/bootstrap.example.toml), [K4 ARM64 configuration](../../toolchain/rust-host/k4/aarch64.json) |
| LLVM LTO | CMake `LLVM_ENABLE_LTO=Thin`, with PIC retained | [Rust distribution tracking issue](https://github.com/rust-lang/rust/issues/103595), [pinned bootstrap reference](https://github.com/rust-lang/rust/blob/706f244db/bootstrap.example.toml) |
| Allocator | The ARM64 distribution enables jemalloc. Both Breenix builds use the Breenix system allocator. | [ARM64 distribution configuration change](https://github.com/rust-lang/rust/pull/133807), [Rust compiler build guide](https://rustc-dev-guide.rust-lang.org/building/optimized-build.html#memory-allocator) |

The allocator is a deviation from exact distribution parity because the
documented jemalloc configuration covers Linux and macOS and the Breenix
hosted bootstrap has no jemalloc port.

Both configurations retain the K4 static archives and K5 driver boundary
so they can use the same K7 Cargo, E6 target sysroot, linker and guest runtime.

The control uses no profile data. The PGO recipe uses Clang's IR
instrumentation for LLVM and the Rust bootstrap's compiler instrumentation
for rustc. After training, `llvm-profdata merge` produces the profile data for
the two profile-use builds. The training guest compiled `breenish-js` and
`libimg-encode` in dev and release mode, including its `libimg` and
`libpixcheck` dependencies. This exercised Rust parsing, type checking,
monomorphization and LLVM optimization with sources outside the seven
measured inputs. The distribution's ARM64 opt-dist change
disables BOLT, and this experiment uses no BOLT. See the
[Rust compiler team's PGO build description](https://blog.rust-lang.org/inside-rust/2020/11/11/exploring-pgo-for-the-rust-compiler/)
and the [Rust PGO reference](https://doc.rust-lang.org/rustc/profile-guided-optimization.html).

The hosted builds use Rust bootstrap stage 2, with the pinned fork's Mac
twin as the bootstrap seed. The hosted standard library carries LLVM
bitcode so the stage-2 driver can use ThinLTO. The LLVM build uses Clang
20.1.8 with the K4 target list and the K3 C++ runtime rebuilt as PIC. The
private C++ archive omits the `charconv` object, which requires another
libc's headers and has no entries in the pinned K5 driver link map.
Artifact validation rejects drivers that import any symbol from that
object. A small ARM64 link probe
combined Rust and Clang IR instrumentation with ThinLTO and produced the
profile sections and runtime initializer. Profile writing is checked in the
guest before training.

Training began at a one-minute load of 7.64 with no backup running. The
profile-writing smoke test recorded one hit on each branch. The four Cargo
builds, profile transfer and merge took 27.23 seconds and produced 48 raw
profiles. The merged file records executed functions from LLVM and
`rustc_interface`. Its SHA-256 is
`165f9b12207b831ee20236c983c609bffbc43dffa5a7cd432a0f496d7e438f0f`.

## Build recipe and time

Use [the release LLVM builder](../../scripts/rust-host/build_release_llvm.py)
with the prepared K4 source directory, K3 Breenix C++ headers, LLVM 20 tools
and ELF LLD. Its `control` mode uses the release flags without a profile.
Use `instrumented --profile <raw-directory>` to add Clang IR instrumentation
and `pgo --profile <merged-profile>` to consume the merged profile. The
stage-2 Rust bootstrap receives `--rust-profile-generate <raw-directory>`
or `--rust-profile-use <merged-profile>` for the corresponding mode.

Keep the K5 bootstrap and linker inputs and set the Rust options in the
table above. Point `build.cargo` at
[the stage-2 Cargo wrapper](../../scripts/rust-host/stage2_cargo.py) and
set `BREENIX_RELEASE_MODE` to the corresponding LLVM mode. Set
`BREENIX_RELEASE_CARGO` and `BREENIX_RELEASE_FORK` to the bootstrap Cargo
and pinned fork paths. Set `BREENIX_RELEASE_CARGO_PATCHES` and
`BREENIX_RELEASE_CARGO_LOCK` to the K5 build-local Cargo config and lockfile.
Use `BREENIX_RELEASE_SEED_STD` when the stage-0 compiler needs the K5 hosted
std seed and `BREENIX_RELEASE_NATIVE_LIBC` when the Mac std build needs its
separate Rust libc bindings. Run `x.py build --stage 2 compiler/rustc` with
the resulting bootstrap config.

The stage-2 driver links an unwind object compiled against its own hosted
sysroot. It resolves strong imports at link time. The staging records pin
the selected ARM64 compiler and driver while keeping the original K7 Cargo
build receipt, Mac twin and E6 target inputs. Point `BREENIX_RUSTC_PORT_BUILDS`
at the K5 cache containing the pinned PGO artifacts and run
`userspace/programs/build.sh --arch aarch64 --rustc` to stage them.

| Toolchain | Elapsed build time |
| --- | ---: |
| Control | 4 h 20 m 03 s |
| PGO, including instrumentation and training | 5 h 31 m 44 s |
| PGO profile-use phase | 1 h 10 m 10 s |

Elapsed times start at the first LLVM build for each configuration and
include build pauses and recovery. The control repair reused the same
Rust ThinLTO objects for the corrected ELF link. The profile-use LLVM build
took 56 m 41 s while Rust built in parallel.

## Proof

Each comparison uses its own detached `origin/main` and candidate rig run.
Each run uses its own Linux guest and three alternating round pairs. Each
pair takes one bcc sample and five samples of each other row. The
[rig](../../userland/bbench/RIG.md#paired-rounds-under-load)
computes the median of the three matched round ratios. The 95% bootstrap
intervals enumerate all 27 resamples with replacement. Touching or overlapping
intervals count as `no change`. Only disjoint intervals establish a direction.
An eligible build must move at least one row down and move none up. If both
qualify, prefer the build that moves more rows down and use build time to
break a tie.

The rig built and stamped the detached baseline at
`471ef2f8209471fc288b3cdac322a8c4b0cc1df9`. To keep that build inside the
clean-room boundary, staging reused the opaque BusyBox executable from a
previous standard image and checked its contents and required applets
before installation.

All four halves ran under one `breenix-bench-sitting` lock. Guest starts
had one-minute loads from 5.35 to 8.47 and no `restic` process. The control
after commit was `fbdd07966ab93def59037a6c8ac917d8ae8d09e9`, and the PGO
after commit was `bb2e2e61b97581b14ed69bbaa218f3908a75c26f`. Each half
recorded its `-linux` and `-breenix` series in Vigil under PR #3605. The run
IDs were `tc-pgo-20261207-control-before`, `tc-pgo-20261207-control-after`,
`tc-pgo-20261207-pgo-before` and `tc-pgo-20261207-pgo-after`.

Each value below is a paired Breenix/Linux wall-time ratio. Lower is faster.

### Control versus main

| Row | Main median [95% interval] | Control median [95% interval] | Result |
| --- | ---: | ---: | --- |
| `compile.bcc` | 1.2741 [1.2610, 1.3184] | 1.1921 [1.1693, 1.2193] | moved down |
| `compile.bld` | 1.2761 [1.2704, 1.3125] | 1.1767 [1.1551, 1.2690] | moved down |
| `compile.bobj` | 1.3433 [1.3165, 1.3824] | 1.1990 [1.1897, 1.2170] | moved down |
| `compile.bmake` | 1.2643 [1.2543, 1.2815] | 1.1486 [1.0748, 1.2008] | moved down |
| `compile.hello-object` | 1.1795 [1.1167, 1.2106] | 1.0784 [1.0210, 1.0955] | moved down |
| `compile.yes-dev-box` | 1.3361 [1.3249, 1.4417] | 1.2097 [1.0885, 1.3257] | no change |
| `process.rustc-first-output` | 1.3476 [1.2859, 1.3867] | 1.2775 [1.1189, 1.3339] | no change |

### PGO versus main

| Row | Main median [95% interval] | PGO median [95% interval] | Result |
| --- | ---: | ---: | --- |
| `compile.bcc` | 1.2952 [1.2718, 1.3055] | 1.0499 [1.0434, 1.0792] | moved down |
| `compile.bld` | 1.2774 [1.2766, 1.2923] | 1.0355 [1.0246, 1.0395] | moved down |
| `compile.bobj` | 1.3612 [1.3209, 1.3887] | 1.0725 [1.0655, 1.0913] | moved down |
| `compile.bmake` | 1.2320 [1.2290, 1.2393] | 0.9932 [0.9919, 1.0122] | moved down |
| `compile.hello-object` | 1.2061 [1.1233, 1.2706] | 1.0124 [1.0034, 1.0538] | moved down |
| `compile.yes-dev-box` | 1.3374 [1.3024, 1.3736] | 1.1345 [1.1163, 1.1430] | moved down |
| `process.rustc-first-output` | 1.4347 [1.4069, 1.4622] | 1.1646 [1.1495, 1.1900] | moved down |
