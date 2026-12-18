# FreeBSD replay guest

Use the unprivileged account on the private Incus guest for trusted suites.
The VM is the isolation boundary. The runner starts a new session, caps CPU
time, file size, process count, and address space, and gives each case private
scratch space. It does not confine filesystem access to that directory.

## Access and provisioning

Run these from the checkout. Each operation holds the deployment lock.
The SSH command preserves binary stdin and stdout for transfers.

```sh
scripts/freebsd-vm.sh start
scripts/freebsd-vm.sh ssh uname -mrs
scripts/freebsd-vm.sh ssh
scripts/freebsd-vm.sh stop
```

The private shell assignments in `~/.config/breenix/freebsd-vm` (mode 0600)
supply `jump`, `guest`, `identity`, `instance`, `lock`, `gate`, `gate_pins`,
and `pins`. Use the reviewed expanded CPU lists verbatim. The helper checks
both before starting. Compare physical socket and core IDs, including sibling
threads, before choosing a new assignment. The four vCPUs are on a separate
socket from the gate's dedicated cores. The guest has 8 GiB RAM, a 40 GiB UFS
disk, a private bridge, no published ports, and autostart disabled.

The distribution's release archive supplied
`releases/VM-IMAGES/15.2-RELEASE/amd64/Latest/FreeBSD-15.2-RELEASE-amd64-BASIC-CLOUDINIT-ufs.qcow2.xz`.
On 2026-12-17 the compressed file passed `sha256sum -c` against the entry
in the adjacent `CHECKSUM.SHA256` before decompression and import.

```text
e07479cac65f61f44623b3251aeae53223887e0fc2347d84ed190f01e9d1425b
```

For a replacement, verify the release file first. Import the qcow2 disk
with Incus image metadata for x86_64, create a VM with secure boot disabled,
and attach a `cidata` ISO with instance metadata and a first-boot script
for nuageinit(7). Put only the public key on the seed. Create a dedicated
account without administrative privileges, install its authorized key, and
require public-key authentication. Disable password, keyboard-interactive,
and privileged SSH logins. Verify effective settings with `sshd -T` and
pin the guest key from the console in `~/.config/breenix/freebsd-known-hosts`.
The client connects through the jump host with strict key checking.

## Cross-build

On the Mac use the checkout's rustup toolchain with the
`x86_64-unknown-freebsd` standard library, LLVM Clang, and LLD. The cache is
`~/Library/Caches/breenix-freebsd/15.2`. It contains only startup objects
and libraries from this guest's base system. No headers or guest Rust
installation are needed. To populate an empty cache, run the following
from the repository root. Use the local paths to Clang and LLD.

```sh
export target=x86_64-unknown-freebsd
export RAYON_NUM_THREADS=8 CARGO_BUILD_JOBS=8 RUST_TEST_THREADS=8
root="$HOME/Library/Caches/breenix-freebsd/15.2"
mkdir -p "$root"
scripts/freebsd-vm.sh ssh tar -chf - -C / usr/lib/Scrt1.o usr/lib/crt1.o \
  usr/lib/crti.o usr/lib/crtn.o usr/lib/crtbegin.o usr/lib/crtend.o \
  usr/lib/crtbeginS.o usr/lib/crtendS.o usr/lib/crtbeginT.o \
  usr/lib/libgcc.a usr/lib/libcompiler_rt.a usr/lib/libssp_nonshared.a \
  usr/lib/libc_nonshared.a usr/lib/libc.so usr/lib/libm.so usr/lib/libpthread.so \
  usr/lib/libutil.so usr/lib/libgcc_s.so usr/lib/libexecinfo.so usr/lib/librt.so \
  usr/lib/libthr.so usr/lib/libkvm.so usr/lib/libmemstat.so usr/lib/libprocstat.so \
  usr/lib/libdevstat.so lib/libc.so.7 lib/libthr.so.3 lib/libgcc_s.so.1 |
  tar -xf - -C "$root"
export CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_LINKER="$(brew --prefix llvm)/bin/clang"
export CARGO_TARGET_X86_64_UNKNOWN_FREEBSD_RUSTFLAGS="-C link-arg=--target=x86_64-unknown-freebsd15.2 -C link-arg=--sysroot=$root -C link-arg=-fuse-ld=$(brew --prefix lld@22)/bin/ld.lld"
set --
while read -r package; do
    set -- "$@" -p "$package"
done < docs/portable/freebsd-15.2/core.txt
nice -n 15 cargo build --manifest-path userland/Cargo.toml --target "$target" \
  -j 8 --release --locked --offline --bins "$@"
```

The [core build record](freebsd-15.2/core.txt) lists the 161 executables
linked for this release. Only run artifacts that passed the dependency
and identity checks. Name the commands and required siblings. The build
uses the host safety guard's target dependency check for the runner and
commands, refuses libbreenix, and binds the staged names and SHA-256 digests
to the runner. Use the binaries in that build's output directory. An
independent workspace build can produce different bytes.

```sh
export BREPLAY_PACKAGES="cat cp sort script"
mkdir -p target
nice -n 15 cargo build --manifest-path tools/breplay/Cargo.toml --target "$target" \
  -j 8 --release --locked --offline --message-format=json-render-diagnostics >target/replay.jsonl
out=$(jq -r 'select(.reason=="build-script-executed" and (.package_id|contains("breplay")))|.out_dir' target/replay.jsonl)
COPYFILE_DISABLE=1 tar -cf - userland/cat/suite \
  -C "$PWD/tools/breplay/target/$target/release" breplay \
  -C "$out/artifacts/$target/release" cat |
  scripts/freebsd-vm.sh ssh tar -xf -
scripts/freebsd-vm.sh ssh nice -n 15 ./breplay ./cat userland/cat/suite work-cat
```

## Probe record

### Core replay

The [command table](freebsd-15.2/runtime.tsv) records the latest observation
for each case on FreeBSD 15.2 amd64. The first pass used the guarded build
from 4a40f9417bac and native stdout declarations for getconf, groups, id,
kill, and uname. Across 161 suites, 2,293 cases passed, 174 failed, and 28
were unsupported. Focused checks of changed paths replaced only the matching
case IDs. The resulting 2,495 cases include 2,447 passes, 18 failures
(#4049), and 30 unsupported cases. Of the 161 suites, 143 passed in full,
11 had unsupported cases without failures, and 7 had failures.

The unsupported cases split between privileged (15) and host lacks the
facility (15). The latter include the stopped foreground job in watch and
the absent procfs version file in tar. The table counts neither as a pass.
In subsequent runs, breplay reports watch `key-suspend` as a runner
failure (#4053). The historical count above predates that correction.

The guest's getconf PATH_MAX query returned 1024. The primary group of
account zero was wheel and its group list also included operator. The
signal list from kill(1) used IO for 23. The release fields came from
uname(1). For foreground_restore, sigfillset(3) included signal 32
(SIGTHR in signal(3)). Of the signals from 1 through 64 tested with
sigaction(2), excluding KILL and STOP, only 32 returned EINVAL.

The stty records use the [mode probes](freebsd-15.2/stty.tsv) and the
runner's initial PTY settings. The saved word contains the two decimal
rates in hexadecimal and the native control slots. FreeBSD accepted
cs5, cs6, cs7, and parity changes. Clearing CREAD left it set, so the
no-read case requires the incomplete-operation diagnostic and unchanged
state. The delay operands cr2, cr3, and nl1 have no native flags. Those
cases require the invalid-argument diagnostic and unchanged state.

### ABI probes

The guest reported FreeBSD 15.2-RELEASE amd64. The [test record](freebsd-15.2/probes.tsv)
counts distinct top-level probes across the initial run and targeted checks
after changes. `fixed` marks a failing observation corrected and checked
again. The [replay record](freebsd-15.2/replay.tsv) gives the result by case.

* The `table!` entries in `userland/crates/bu-sys/src/os/freebsd.rs` name
  their manual sections and behavioral tests. `cited_rows_have_probes` checked
  the citations and test names. The device and layout checks live beside
  the scalar probes. Run host tests unprivileged with at most eight threads.
  For cross-built tests, check normal and development dependencies for the
  target, build with `cargo test --no-run`, and preserve the relative paths
  of the test executables in `deps` and the adjacent parent directory's
  `bu-sys` helper. Run the library tests in a directory containing its
  Cargo manifest.
* [Configuration observations](freebsd-15.2/getconf.tsv) cover 110 system,
  23 path, and 33 string queries. Compare `getconf -a` and `getconf -a .`
  with `system_names`, `path_names`, and `string_names`. To distinguish
  equal values, a headerless fixture returned the numeric argument of
  sysconf(3) or pathconf(2) to the guest's getconf for a separate run.
  Selector 1 for confstr(3) returned the observed PATH. A dash means no
  selector observed. Selectors 92 and 116 are known to getconf but explicit
  calls for the two absent names returned EINVAL, so they are unavailable.
  MAX_CANON, MAX_INPUT, and VDISABLE were undefined for the directory.
* The uname(3) field starts were 0, 32, 64, 96, and 128 bytes.
  `names::system_names` compared the five byte strings with uname(1).
  sysctl(3) supplies the full node name or version when the exported
  function fills a field. Consecutive statfs(2) records were 2344 bytes
  apart. `mounted_volumes` and `volume_fields` checked the decoded data.
* [Terminal observations](freebsd-15.2/stty.tsv) show the flag prefix of
  `stty -g` on a private PTY after each operand and its negation, restoring
  the initial state when the negation was unavailable. The receiver stayed
  enabled after `-cread` and tcsetattr(3) both tried to clear it. Tab modes
  1 and 2 were rejected. The signal probes compared names with `kill -l`,
  delivered signals to children, and checked mask and action round trips.
* `device_numbers` compared `stat -f '%Hr %Lr'` with the decoded device
  and checked re-encoding against the original. All 4 of 4 pairs matched.
  The null, zero, controlling terminal, and random devices yielded (0, 20),
  (0, 21), (0, 35), and (0, 4). To exercise high bits without privileged
  device creation, a headerless lstat fixture supplied character-device
  records to stat(1) with an unsigned decimal operand as the raw device
  number. `high_device_numbers` records the inputs and outputs. Input
  1099511627776 produced (256, 0). Bits 32 through 39 are unused.
* Under ruling DEV-478(1) for #4021, `files` asserts EMLINK for O_NOFOLLOW
  on a final symlink and ELOOP for a loop on FreeBSD, as open(2) documents.
  Linux and macOS keep the equality.
  `deferred_apis_refuse_native_calls` refuses only the deferred child wait
  and asserts that the terminal attribute and signal-mask queries succeed.
* Under ruling DEV-479(2) for #4034, `files` asserts on FreeBSD that a new
  file takes the containing directory's group, as open(2) documents. Linux
  and macOS keep the effective group assertion. fd(4) states that devfs(4)
  provides only `/dev/fd/0` to `/dev/fd/2` unless fdescfs(4) is mounted.
  The guest stays stock, without fdescfs. When the descriptor's node is
  missing, `inherit_pipe` passes a named pipe (mkfifo(2)) in a private 0700
  directory instead. A thread copies the pipe into it and removes the
  directory once the child opens it. `inherited_pipe_operand` checks this
  choice, and `unopened_pipe_operand` checks that a child that exits without
  opening the operand still ends the writer with EPIPE.
* `child_usage` once read `ru_maxrss` 16212 KiB for a child that touched
  16 MiB and exited. getrusage(2) counts memory in statistics clock ticks
  of execution, and `kern.clockrate` reported stathz 127. Two recorded
  probes ran 40 children per mode. Children that exited at once read below
  16 MiB in 4 and then 2 of 40. Children that slept for 30 ms after touching
  the memory fell below in 8 of 40. None of the 40 that stayed on a CPU for
  30 ms fell below. Their readings ranged from 20008 to 20036 KiB. On FreeBSD the test's child now runs for
  50 ms before it exits. The bound is unchanged.
