# Hosted ARM64 toolchain optimization

DEV-299(4) calls for two hosted toolchains at matched release settings. The
[T-C measurement](measure-tc-20261206.md) found that the hosted compiler used
1.233–1.339× the distributed nightly's user CPU on Linux, while running the
same compiler on Breenix used 0.977–0.984× its Linux user CPU. This experiment
tests whether release build settings and PGO recover the wall-time gap.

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

### Control versus main

| Row | Main median [95% interval] | Control median [95% interval] | Result |
| --- | ---: | ---: | --- |
| `compile.bcc` | — | — | Pending |
| `compile.bld` | — | — | Pending |
| `compile.bobj` | — | — | Pending |
| `compile.bmake` | — | — | Pending |
| `compile.hello-object` | — | — | Pending |
| `compile.yes-dev-box` | — | — | Pending |
| `process.rustc-first-output` | — | — | Pending |

### PGO versus main

| Row | Main median [95% interval] | PGO median [95% interval] | Result |
| --- | ---: | ---: | --- |
| `compile.bcc` | — | — | Pending |
| `compile.bld` | — | — | Pending |
| `compile.bobj` | — | — | Pending |
| `compile.bmake` | — | — | Pending |
| `compile.hello-object` | — | — | Pending |
| `compile.yes-dev-box` | — | — | Pending |
| `process.rustc-first-output` | — | — | Pending |
