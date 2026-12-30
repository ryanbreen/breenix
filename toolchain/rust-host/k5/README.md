# K5 Rust compiler twins

E25 plan §5.1 and ruling 111 use one bootstrap from the hosted Rust pin in
`rust-fork.toml`. The compiler hosts are `aarch64-apple-darwin` and
`x86_64-breenix-hosted`. The target sysroot serves `x86_64-breenix`, the
soft-float tools target, and `x86_64-breenix-hosted`, the hard-float target
for the compiler and the later unwind case.

Use the K4 LLVM builds from the fork's LLVM gitlink and the X2/KD linker and
Cargo patch configuration. Set the bootstrap host and target lists as above,
point `build.build-dir` into the K5 cache, and set `build.jobs = 4` and
`rust.omit-git-hash = false`. The fork's library workspace uses Breenix's
`libs/libc` adjacent to the fork checkout. Keep Cargo offline with the retained
build dependencies.

For the KD linker, set `BREENIX_X2_RUNTIME` to the directory containing
`dynamic-libs/` and `cxx-pic/`. Set `BREENIX_X2_LLD` to the pinned
toolchain's `bin/gcc-ld/ld.lld` so the wrapper can find its companion LLVM
tools in `bin/`. The first attempt reached the driver link with an incorrect
runtime path. The successful invocation reused that attempt's compiled
objects. Both exit receipts and log digests are in `x86_64.json`.

From the pinned fork, run the following command through a tracked build
process with the K5 budget. Here `cache` is the run directory under
`~/Library/Caches/breenix-e25/k5`.

```sh
export CARGO_BUILD_JOBS=4 CARGO_NET_OFFLINE=true
git status --porcelain --ignore-submodules=none -- compiler src/llvm-project > "$cache/o5-before"
python3 x.py build --stage 1 compiler/rustc library/std \
    --config "$cache/bootstrap.toml" --verbose
```

Keep the output in `bootstrap.log` and the runner's timing and exit receipt in
`bootstrap.json`. Run `scripts/rust-host/rustc_port.py --fork <fork> --cache
<cache>` from Breenix to capture the post-build O5 status, stage the target
rlibs from the Mac compiler's stage-1 sysroot and write the build and corpus
records. `x86_64.json` lists the staged paths and their SHA-256 digests.

For the x86-64 host ELF check, set `BREENIX_KD_REPRODUCIBLE=1` and point
`BREENIX_KD_BUILD_DIR` at a fresh directory before running
`userspace/programs/build.sh --arch x86_64 --kd-libc`. This build puts the
KD libc and its local dependencies in one private Cargo workspace and
remaps their compiler working directories. The Python staging command
can build this reference and checks its digest against `hosted_link`.

The test `RustcPort.test_twin_rlibs_match_twin_compiler` asks the Mac twin to
decode the metadata of each staged rlib. Rust's metadata banner includes the
compiler release and abbreviated Git hash. The test ties that banner to the
full hash from `rustc -vV` and verifies the same release, hash and date in the
driver referenced by the x86-64 hosted ELF. The guest identity case will
compare the hosted compiler's live `-vV`. For the negative control, set
`BREENIX_K5_SYSROOT` to a sysroot populated by the pinned nightly. The metadata
dump reports the compiler version mismatch.

`corpus/expect.json` records the Mac twin's four `-vV` identity lines, the
expected hosted target name, the SHA-256 of `hello.o` for the tools target,
and the compiler's primary type-error location. Invoke the compiler from the
corpus directory with relative input names, `--edition=2021 --emit=obj
-Dwarnings`, the selected target and the staged sysroot. Add `--crate-type=lib`
for `hello.rs` and `--error-format=json` for `type-error.rs`. Compile
`uses-std.rs` as a binary crate to check that its target std resolves.

The bootstrap logs include the retained dependency warnings, unused macros in
the pinned compiler builtins, and std dropping its dylib crate type for the
soft-float target. The corpus compiles with `-Dwarnings`.

## AArch64 bootstrap and X2

Use a private checkout at the same hosted pin. The hosts are
`aarch64-apple-darwin` and `aarch64-breenix-hosted`. The targets are
`aarch64-breenix` and `aarch64-breenix-hosted`. Keep the bootstrap
configuration, Cargo patch copies, build directory and receipts under
`~/Library/Caches/breenix-e25/ak5`. Check that `compiler/` and
`src/llvm-project` are clean before and after the invocation above.

Select the Mac-native LLVM from the pinned gitlink and the K4 AArch64
archives through their respective `llvm-config` executables. If the K4 cache
retains only the archives, regenerate the K4 build graph's header outputs
under `include/llvm`, including `CodeGen/GenVT.inc`. Point the AArch64
`llvm-config` include flags at the regenerated headers. For the
driver, build separate PIC archives with K3's CMake configuration and
`CMAKE_POSITION_INDEPENDENT_CODE=ON`. Copy the approved Breenix locale
header into the generated libc++ includes before building those archives.
Apply the existing Breenix dependency patches through a build-local Cargo
config and lockfile, as in the x86-64 route. Build an ARM hosted sysroot with
the pinned stage-0 Cargo and `-Zbuild-std=std,panic_unwind`. Add its rlib
directory to the hosted compiler build's Rust flags with `-Lall=`, and set
`X2_SYSROOT_DEPS` to that directory for the getrandom provider. Scope
`-Crelocation-model=pic` to Cargo builds for `aarch64-breenix-hosted` so the
bootstrap can link the driver as a shared object. The target JSON's only
dynamic-linking addition is `dynamic-linking` (ruling 153).
For C++ compiler probes that link an executable, select the pinned ELF
LLD with the ordinary ARM `libc.a` and `userspace/programs/linker.ld`.

Configure the hosted linker as `scripts/rust-host/kd_link.py`, with
`BREENIX_X2_ARCH=aarch64` and `BREENIX_KD_BUILD_DIR` naming u3's
`libc.so`, CRT and DSO handle. The ARM `--kd-libc` build retains u3's
archive target settings and links the shared object with LLD. Point
`BREENIX_X2_BUNWIND` to a PIC `libbunwind.a` built for the hosted ARM target.
The fallback linker for intermediate shared objects includes u3's shared
libc and the PIC bunwind archive with its panic handler localized by
`kd_link.prepare_bunwind`. Use `BREENIX_X2_RUNTIME`
for the K3 archive directory in the layout described above and
`BREENIX_X2_STAGE` for the X2 link maps.

[`x2-aarch64.json`](../x2-aarch64.json) records the twin sysroot and ELF
digests, runtime imports and PT_LOAD frame count.

The ARM64 launcher stages the compiler, KD runtime and suite fixtures from
these records. ARM64 still needs guest acceptance for the dynamic and rustc
suites, followed by K6 (Rust linking), K7 (Cargo) and A5 (self-hosting).

## Rebuild a historical hosted link set

`scripts/rust-host/rebuild_hosted_rustc.py` builds K5 or X2 in a fresh `--out`
directory. Use a private checkout of the hosted Rust pin with its submodules,
the pinned stage-0 tools and a private offline Cargo cache. The fork's libc
bindings must be at `../libs/libc` relative to the fork. When the private
checkout is inside a Cargo workspace, add an empty `[workspace]` table to its
`src/bootstrap/Cargo.toml` so bootstrap Cargo resolves its own lockfile.

| Input or setting | Evidence |
| --- | --- |
| Build stage, Mac and hosted target sections, native LLVM, cross compiler, GNU ar and local Cargo config | [X2 bootstrap configuration, line 25](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L25). The archived `e25-ak7-u4` x86 `bootstrap.toml` lines 27–45 select the native and cross LLVM configurations, GNU ar, the hosted linker and the ordinary fallback. |
| Cross `llvm-config` include paths, library directory and empty system-library list | Archived `e25-ak7-u4` x86 `llvm-config` lines 9–25. The archived `e25-k4-x2` `llvm-config` lines 9–25 delegate component queries to a native executable built against the cross component graph. Use the generated cross LLVM headers as well as the patched LLVM source headers, and resolve reported LLVM archives in the cross build. |
| Offline hosted seed rlibs, Bunwind as the native unwind provider and the ELF `--eh-frame-hdr` link | [X2 seed environment, lines 26–36](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L26-L36), [x86-64 K6 link, lines 905–941](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/k6/x86_64.json#L905-L941), [ARM64 K6 link, lines 961–997](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/k6/aarch64.json#L961-L997). The K6 lines record the later twin links. Build the stage-0 seed with the K5 `-Zbuild-std=std,panic_unwind` recipe. |
| Hosted Cargo patches, custom getrandom provider, build-local lockfile | [X2 R105 config and wrapper, lines 479–503](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L479-L503), [X2 R108 build receipt, lines 2481–2514](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L2481-L2514), [ARM64 patch and lockfile receipts, lines 181–188](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2-aarch64.json#L181-L188). |
| PIC C++ runtime with the Breenix locale header and x86-64 BLAKE3 assembly archive | [X2 R105 archive preparation, lines 540–545](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L540-L545), [PIC CMake configuration and build, lines 570–628](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L570-L628). |
| Driver DSO handle, shared `libc.so`, localized Bunwind, launcher CRT and interpreter | [Archived KD link recipe at `ff862c29a452`](https://github.com/ryanbreen/breenix/blob/ff862c29a452/scripts/rust-host/kd_link.py), [X2 KD link environment, lines 2257–2262](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L2257-L2262). |
| SysV hashes for X2 and x86-64 K5. x86-64 X2 retains both RUNPATH operands, and x86-64 K5's launcher uses `$ORIGIN/../lib`. | [X2 driver RUNPATH, line 1689](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L1689), [X2 launcher RUNPATH, line 1745](https://github.com/ryanbreen/breenix/blob/5f6d4d5a1766/toolchain/rust-host/x2.json#L1745), [K5 launcher link receipt](https://github.com/ryanbreen/breenix/commit/b9bd5e312e46), [later GNU hash link change](https://github.com/ryanbreen/breenix/commit/037304a83730). The archived K5 `bootstrap-retry.log` lines 5022 and 5025 record the Cargo driver and launcher commands. |

Build the PIC runtime first. Pass its `build/` directory as `--cxx-build`.

```sh
python3 scripts/rust-host/cxx_runtime.py "$arch" --pic \
    --scratch "$runtime" --record "$runtime.json"
```

For x86-64, build the PIC Bunwind archive with the pinned nightly. Remap its
Rust standard library sources when building the core object that the driver
links from this archive.

```sh
rust_src="$(rustup run nightly-2025-06-24 rustc --print sysroot)/lib/rustlib/src/rust"
CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s\037%s\037%s' \
    -Crelocation-model=pic -Dwarnings "--remap-path-prefix=$PWD=/breenix" \
    "--remap-path-prefix=$rust_src=/breenix-stage0")" \
rustup run nightly-2025-06-24 cargo build --locked --offline --release \
    --lib -Z build-std=core --manifest-path libs/bunwind/Cargo.toml \
    --target "$PWD/x86_64-breenix-hosted.json" --target-dir "$unwind" -j 8
```

Run the hosted link twice with the same pinned inputs at separate source,
Cargo home and output paths. Use `$fork/.breenix-hosted-inputs` for the Cargo
patches so Cargo hashes their workspace-relative paths. The ARM64 K5 build
links these patches into the standard library's nested workspace for its
hosted and Mac libc bindings. Pass the seed's `release/deps` directory as
`--seed-std`, the KD directory with `libc.so`, `breenix-crt.o` and
`hosted_dso_handle.o` as `--kd`, and the PIC unwind static library as `--bunwind`.

```sh
python3 scripts/rust-host/rebuild_hosted_rustc.py "$link_set" "$arch" \
    --out "$build" --fork "$fork" --stage0 "$stage0" --cargo-home "$cargo_home" \
    --cargo-inputs "$fork/.breenix-hosted-inputs" --native-llvm-config "$native_config" \
    --hosted-llvm "$cross_llvm" --llvm-source "$llvm_source" --llvm-bin "$llvm_bin" \
    --cxx-build "$runtime/build" --seed-std "$seed_std" --kd "$kd" --bunwind "$bunwind" --jobs 8
```

For ARM64 K5, use the [stage-2 profile recipe](../../../docs/plans/toolchain-pgo-20261207.md#build-recipe-and-time).

With `--tools`, the same build makes rustdoc, clippy, and rustfmt, and applies
`patches/rustdoc-host-target.patch` and the `stacker` patch, which the recorded
link sets are from before. The [toolchain's stager](../../../scripts/devbox/README.md#build-the-developer-tools)
takes that build.

For ARM64, pass `--mode instrumented --profile <raw-directory>` for the instrumented
build, then `--mode pgo --profile <merged-profile>` for each profile-use
build. The [host acceptance record](aarch64-rebuild.json) specifies the Rust
profile in `hosted_release.profile_sha256` and the profile used to build the
LLVM archives passed as `--hosted-llvm` in `hosted_release.llvm_profile_sha256`.
The recipe takes the Mac standard library's libc bindings from the registry
archive verified against the Rust lockfile, as the release recipe specifies
for `BREENIX_RELEASE_NATIVE_LIBC`.
The [profile runtime overlay](patches/compiler-rt-breenix-profile.patch)
selects compiler-rt's ELF section boundaries and its optional binary ID
fallback for Breenix. The generic runtime in the pinned LLVM tree fails to compile
at `InstrProfilingPlatformOther.c:108` and `:110` because its bitmap
boundary identifiers are undeclared.
The recipe remaps the Rust checkout, Cargo home, patch sources, stage-0 Rust
sources and Breenix sources for the hosted crates and native proc macros.
It saves both link maps and
the launcher, driver and libc under `stage/`. The maps use fixed names for the
private build, LLVM, C++ runtime and seed directories and rustc's temporary
subdirectory. For a build against the committed acceptance receipts, add
`--publish` to the compiler rebuild command. It verifies the five staged
files against both recorded builds and copies a matching set to
`~/Library/Caches/breenix-e25/host-checks`. A build with a different SHA-256
stays in its scratch directory with `digests.json` for diagnosis.

| Set | Cache directory | Host staging override | Receipt |
| --- | --- | --- | --- |
| x86-64 K5 | `k5-x86_64` | `BREENIX_K5_HOSTED_X86_64` | [x86_64-rebuild.json](x86_64-rebuild.json) |
| ARM64 K5 | `k5-aarch64` | `BREENIX_K5_HOSTED_AARCH64` | [aarch64-rebuild.json](aarch64-rebuild.json) |
| x86-64 X2 | `x2-x86_64` | `BREENIX_X2_STAGE` | [x2-x86_64-rebuild.json](../x2-x86_64-rebuild.json) |
| ARM64 X2 | `x2-aarch64` | `BREENIX_X2_AARCH64_STAGE` | [x2-aarch64-rebuild.json](../x2-aarch64-rebuild.json) |

K5 host checks read the rebuilt launchers, drivers, link maps and shared libc
from these directories. Image staging uses the historical K5 and K7 records.
Keep the historical ELF archives in their original locations.

### Preserve compiler build inputs

Keep a file copy of each recorded training profile and captured seed archive
at `$HOME/.local/share/breenix/pinned-inputs/<sha256>`. The nightly backup
covers this directory. `stage-python-tests` looks up each copy by its recorded
SHA-256, verifies its contents, and stages it with its original archive name
or its profile name in `target/host-checks/toolchain-port/pinned-build-inputs`.
The port input host test checks the backup copies against the same receipts.

For a re-link from retained inputs, use `k5-x86_64/seed` for both x86-64
sets or `x2-aarch64/seed` for both ARM64 sets under that staging directory
for `--seed-std`. ARM64 K5 uses
`k5-aarch64/rust.profdata` for the Rust profile and `k5-aarch64/llvm.profdata`
for the LLVM profile. Keep the same seed bytes for both builds in a pair.

The acceptance receipts record the seed capture commands and their source
identities. Run the commands from the repository root with absolute input and
output paths. The ARM64 K5 profile capture uses the instrumented guest and
merge command documented below.

```sh
seed_command() {
    python3 -c 'import json, sys; print(json.load(sys.stdin)["seed_capture"]["command"])' < "$1"
}
bash -euc "$(seed_command toolchain/rust-host/k5/x86_64-rebuild.json)" -- "$seed_output"
bash -euc "$(seed_command toolchain/rust-host/x2-aarch64-rebuild.json)" -- \
    "$seed" "$fork" "$stage0" "$cargo_home"
```

### DEV-372 host link inputs

For x86-64 K5, use the E6 hosted sysroot archives and the reproduced KD libc
in `x86_64-rebuild.json`. The receipt records the DEV-376 seed replacement and
both build digests. It also names the seven compiler archives missing from the
historical K5 relink and records the 14-snapshot search result.

For ARM64 X2, use the recorded X2 shared libc, the current ARM64 hosted target
and an offline stage-0 standard library seed. The historical launcher imports
`std::rt::lang_start_internal` with a symbol hash that the surviving seed lacks.
The original seed is missing, and [the E6 transition](https://github.com/ryanbreen/breenix/commit/4b73c68c06a9)
changed the hosted target's alignment feature and applied the standard library overlay.

The ARM64 seed command takes a fresh output directory, the private hosted Rust
checkout at the recorded commit, the pinned stage-0 sysroot and the offline
Cargo home used by the compiler rebuild. It builds the private
`x2-hosted-sysroot` package against the checkout's `library/` with its original
sources. The x86-64 command resolves both E6 snapshots with the recorded overlay.

Use the resulting `aarch64-breenix-hosted/release/deps` for `--seed-std`
and build the PIC Bunwind archive as above with the ARM64 hosted target.

### Capture the ARM64 K5 training profile

Build the instrumented stage-2 compiler against the instrumented LLVM
archives. Use the [ARM64 rig inputs](../../../userspace/commands/bbench/RIG.md#inputs)
to build and boot a training guest. Copy the compiler to `$HOME/rust-pgo/bin`
and its driver and pinned shared libc to `$HOME/rust-pgo/lib`. Verify the
copied bytes against the instrumented build. Extract `libs/breenish-js`,
`libs/libimg-encode`, `libs/libimg` and `libs/libpixcheck` from the training
revision in `aarch64-rebuild.json` under `$HOME/rust-pgo/src`, keeping their paths.

Run this script in the guest with a fresh Cargo home and profile directory.

```sh
set -eu
work="$HOME/rust-pgo"
fixture=/usr/libexec/breenix/rustc
mkdir "$work/cargo" "$work/profiles"
export LLVM_PROFILE_FILE="$work/profiles/%p.profraw"
export RUSTC="$work/bin/rustc" RUST_TARGET_PATH="$fixture/targets"
export CARGO_HOME="$work/cargo" CARGO_TERM_COLOR=never
export CARGO_ENCODED_RUSTFLAGS="$(printf '%s\037%s\037%s\037%s\037%s\037%s\037%s' \
    "--sysroot=$fixture/sysroot" "-Clinker=$fixture/bin/bld" \
    "-Clink-arg=-T$fixture/lib/linker.ld" "-Lnative=$fixture/lib" \
    -Clink-arg=--allow-multiple-definition -Cdefault-linker-libraries=no -Dwarnings)"
"$RUSTC" -vV
set -- "$work/profiles/"*.profraw
test -s "$1"
for crate in breenish-js libimg-encode; do
    set -- build -j 4 --offline --frozen --manifest-path "$work/src/libs/$crate/Cargo.toml" \
        --target "$fixture/targets/aarch64-breenix.json"
    "$fixture/bin/cargo" "$@"
    "$fixture/bin/cargo" "$@" --release
done
```

Copy the `.profraw` files back to a fresh host directory `$raw` and set
`$output` to the merged profile's destination. With LLVM 20's tools on `PATH`,
merge the profiles and check for executed functions in both LLVM and
`rustc_interface`.

```sh
llvm-profdata merge --num-threads=8 -o "$output" "$raw"/*.profraw
llvm-profdata show --all-functions --counts --covered "$output"
```

Pass the full merged profile to both Rust and LLVM in each clean build. The
selectors share its SHA-256 and use the same file copy in the backup store.
The `profile_capture` receipt records the guest inputs, the training workload
and the prior profile pins.
