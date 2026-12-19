# FreeBSD replay guest

Use the unprivileged account on the private Incus guest for trusted suites
except [chroot](#chroot-in-a-temporary-jail).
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

### Rebuilding without a guest administrator

Use a new instance name starting with `freebsd-`, a fresh ISO volume name,
and a private staging directory on the jump host. Keep the existing VM and
its host key intact. Use the same reviewed pins, bridge, and storage pool.
Run the Incus steps under the deployment lock. For an interactive session,
run `~/.claude/tools/deploy-lock.sh run "$lock" -- sh` locally after
loading the private assignments, then load them again inside that shell.
Leave that shell before calling the VM helper, which acquires the lock itself.

On the Mac, choose a new unprivileged account name in `account` and a
private path in `signer` for a separate Ed25519 bundle signing key. Keep
the signing key for future builds. Only the two public keys go into the
seed. Use a new local output directory and the login key from the config.

```sh
umask 077
mkdir -p target
ssh-keygen -t ed25519 -f "$signer"
python3 scripts/freebsd-seed.py target/seed "$account" "$identity.pub" "$signer.pub"
nice -n 15 xorriso -as mkisofs -R -J -V cidata -o target/seed.iso target/seed
shasum -a 256 scripts/freebsd-chroot-jail.sh
scp target/seed.iso "$jump:$stage/"
```

On the jump host, enter that staging directory. Set `pool` to the default
profile's storage pool, `image` to a new image alias, and `seed` to the new
volume name. Use the new instance name and the private CPU assignments.
Run with `set -e` so a checksum or pin mismatch stops provisioning.

```sh
set -e
file=FreeBSD-15.2-RELEASE-amd64-BASIC-CLOUDINIT-ufs.qcow2.xz
curl -fSLo disk.qcow2.xz "https://download.freebsd.org/releases/VM-IMAGES/15.2-RELEASE/amd64/Latest/$file"
printf '%s  disk.qcow2.xz\n' e07479cac65f61f44623b3251aeae53223887e0fc2347d84ed190f01e9d1425b | sha256sum -c -
nice -n 15 xz -d -T 4 disk.qcow2.xz
printf 'architecture: x86_64\ncreation_date: %s\nproperties:\n  os: FreeBSD\n  release: 15.2-RELEASE\n' "$(date +%s)" > metadata.yaml
tar -czf meta.tar.gz metadata.yaml
incus image import meta.tar.gz disk.qcow2 --alias "$image"
incus storage volume import "$pool" seed.iso "$seed" --type=iso
incus init "$image" "$instance" --vm -c security.secureboot=false \
  -c boot.autostart=false -c limits.cpu="$pins" -c limits.memory=8GiB -d root,size=40GiB
incus config device add "$instance" seed disk pool="$pool" source="$seed"
test "$(incus config get "$gate" limits.cpu --expanded)" = "${gate_pins:?}"
test "$(incus config get "$instance" limits.cpu --expanded)" = "${pins:?}"
incus start "$instance"
incus console "$instance"
```

The seed locks the root password and checks the lock before configuring
SSH. Provisioning needs no root console login. Require the serial message
`Root console password locked` and a final `Seed status 0` on a fresh VM.

nuageinit(7) reads the lowercase `cidata` label. xorriso warns that this
label falls outside the ISO 9660 uppercase character set. The seed prints the
effective sshd settings, the Ed25519 public host key, the installed script
digest, and a completion message on the serial console. Require public-key
authentication, password and keyboard-interactive authentication disabled,
root login disabled, and the dedicated account alone in AllowUsers.
Compare the digest with the local one. Get the private address from
`incus info "$instance"`. Back on the Mac, set `instance` to the new name,
`address` to that address, and `host_key` to the key type and base64 key
from the console. Keep `account` from the seed step. In Bash or zsh, write
a fresh config that sources the default config first to inherit the lock,
jump settings, identity, and CPU assignments. Override only the instance,
login destination, and absolute pin path. Leave the default pin file intact.

```sh
umask 077
dir=$(mktemp -d "$HOME/.config/breenix/rebuilt.XXXXXXXX")
printf '%s %s\n' "${address:?}" "${host_key:?}" > "$dir/known_hosts"
export FREEBSD_VM_CONFIG="$dir/config"
{
    printf '%s\n' '. "$HOME/.config/breenix/freebsd-vm"'
    printf 'instance=%q\nguest=%q\nknown_hosts=%q\n' \
        "${instance:?}" "${account:?}@$address" "$dir/known_hosts"
} > "$FREEBSD_VM_CONFIG"
scripts/freebsd-vm.sh ssh uname -mrs
```

mac_do(4) controls credential changes by mdo(1). Its executable list
selects the program that requests the change, leaving mdo's command
unrestricted. The seed installs doas with one rule for the root-owned
script. The reviewed FreeBSD 15.2 guest reported doas `6.4_2` with
`pkg query '%v' doas`. The trailing `args` permits the command only without arguments,
as described in doas.conf(5). Test the rule and
the rejection of unsigned input and input signed by another key before replay.

```sh
scripts/freebsd-vm.sh ssh nice -n 15 sh -s < tests/freebsd-jail-access.sh
```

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
COPYFILE_DISABLE=1 tar -cf - userland/cat/suite userland/cat/Cargo.toml \
  -C "$PWD/tools/breplay/target/$target/release" breplay \
  -C "$out/artifacts/$target/release" cat |
  scripts/freebsd-vm.sh ssh tar -xf -
scripts/freebsd-vm.sh ssh nice -n 15 ./breplay ./cat userland/cat/suite work-cat
```

Copy each command's `Cargo.toml` beside its suite. The version cases read
the expected number from it, and fail without it.

### A run for the release page

Set `BREPLAY_PACKAGES` to the names in `core.txt` and stage the 161 checked
commands in one directory, so that each suite finds its helpers. Leave
chroot out of the ordinary replay loop. Replay the other suites one at a
time and save each record under the build's commit, as the
[release page](release-page.md#saving-records) describes. For one suite:

```sh
set -o pipefail
scripts/freebsd-vm.sh ssh nice -n 15 ./breplay ./cat userland/cat/suite work-cat |
  python3 scripts/release_records.py --commit "$(git rev-parse HEAD)"
```

The records go under `freebsd-x86_64-individual`. In the page's manifest, a
run with host `freebsd`, arch `x86_64`, and version `15.2` reads them.

Replay renice over its own connection. Its `user` case raises the nice value
of the account's processes, which an unprivileged account cannot undo.
The runner first lists the account's processes with ps(1). It requires PID,
PPID, UID, and RUID on each row and runs the case only when the account's
processes are the runner, its login ancestors, and the probe.

### Chroot in a temporary jail

Use the guarded build above with `BREPLAY_PACKAGES="chroot id touch bu"` or
the full core selection and `bu`. From the same clean checkout, bundle just the
runner, the three checked executables, the suite, and its package manifest.
Keep the commit and both SHA-256 digests with the bundle.

```sh
git rev-parse HEAD
COPYFILE_DISABLE=1 tar -cf target/chroot.tar userland/chroot/suite userland/chroot/Cargo.toml \
  -C "$PWD/tools/breplay/target/$target/release" breplay \
  -C "$out/artifacts/$target/release" chroot id touch
shasum -a 256 scripts/freebsd-chroot-jail.sh target/chroot.tar
```

That bundle replays the individual binary. For the `bu` form, make a second
bundle with `bu` in place of `chroot id touch`, and sign and send it the same
way. The script takes no arguments, so the signed bundle selects the form:
one that holds `bu` is replayed with `--package bu`, and the runner links
chroot and its helpers to it. Each bundle gives one record, under
`freebsd-x86_64-individual` or `freebsd-x86_64-bu`.

Sign only the reviewed bundle from the guarded build. Keep the signing
key on the build machine. A signature authorizes the bundled runner and
its inputs to run as root inside the jail. Send the base64 signature on
one line followed by the archive. Use a fresh output path for the signature.

```sh
set -eo pipefail
ssh-keygen -Y sign -f "$signer" -n breplay-chroot target/chroot.tar
base64 < target/chroot.tar.sig | tr -d '\n' > target/request
printf '\n' >> target/request
cat target/chroot.tar >> target/request
scripts/freebsd-vm.sh ssh doas -n /usr/local/sbin/freebsd-chroot-jail \
  < target/request > target/chroot.json
```

The installed script reads up to 64 MiB into a private nosuid tmpfs and
verifies the archive with the seed's signing key before extraction. It
copies the FreeBSD 15.2 runtime, creates a fresh jail(8) with IPv4 and
IPv6 disabled and devfs ruleset 4, and uses jexec(8) for extraction and
replay. On exit it attempts jail removal, both unmounts, and directory
removal. It reports each failed step and returns failure if cleanup fails.
The doas rule remains for subsequent signed builds. After a cleanup error,
inspect the named resources before another run. The unprivileged regression
test is `nice -n 15 sh tests/freebsd-chroot-jail.sh` from the checkout root.
On macOS run it with `dash`, because `/bin/sh` there writes text that a closed
pipe refused to the next open output, and the test sees it as a difference.

The guest keeps the script that its seed installed, and the replay account
cannot replace it. After a change to the script, compare its digest with
`sha256 /usr/local/sbin/freebsd-chroot-jail` in the guest, and
[rebuild the guest](#rebuilding-without-a-guest-administrator) if they differ.

breplay checks real and effective IDs. For root it requires a successful
`/sbin/sysctl -n security.jail.jailed` reporting 1, as documented in
jail(8). This query establishes jail membership. The script supplies the
filesystem and network restrictions. The program and binary must both be
chroot, and each case must declare `BTEST_ROOT=1`. Run the runner's unit tests outside the jail as
the replay account. The refusal test uses the guest's actual unjailed
sysctl result without changing credentials.

Return the JSON to the collecting checkout, keeping the command's exit
status. Inspect any failures before saving the record. With the checkout
still at the build commit, use

```sh
python3 scripts/release_records.py --commit "$(git rev-parse HEAD)" < target/chroot.json
```

## Probe record

### Core replay

The [case table](freebsd-15.2/runtime.tsv) comes from a single guarded
breplay run on FreeBSD 15.2 amd64 on 2026-12-18. The origin column names
the source commit for the runner, commands, and suites. The command and
case columns identify a manifest case after fuzz expansion. The status
and reason come from breplay's JSON, with a dash for a null detail.

The 161 suites account for 2,495 cases. Of these, 2,464 passed, 0 failed,
and 31 were unsupported. Of the 161 suites, 149 passed in full, and 12
included unsupported cases. Of the 18 failures in #4049, 17 passed, and
tar `clamped` required a facility absent on this host.

The runner reported 15 privileged cases and 16 under “host lacks the
facility”. The latter label includes runner restrictions. In particular,
watch `key-suspend` needs supervision of a stopped foreground job, which
this version of playback lacks. FreeBSD supports job control. The table
preserves that run's label for audit, and the case remains unverified.
Replay now supervises this foreground job and compares its stopped and
final terminal settings with the shared capture (#4053).

### Release run observations

On 2026-12-18 the 161 suites ran once with option recording, at commit
1265b708a8dd: 2,540 cases passed, 13 failed, and 18 were unsupported. The
nine suites that a fix or a staging error touched ran again at 1c9c40ddfeee:
54 passed, 0 failed, and 8 were unsupported.

Taking the later result of each suite gives 2,571 cases, of which 2,554
passed, 0 failed, and 17 were unsupported: 8 privileged, and 9 that need
procfs, per-descriptor nodes, or O_NOATIME. Those passing cases covered 646
of the 649 daily options. The other three are chroot's. These totals span
two commits. No commit has a full run without failures, so they are
observations and earn no credit on the release page.

* The root file system's device is `/dev/gpt/rootfs`. Its 15 characters
  widen the first column of `df -T .` and `df -hi .` by one, so the `types`
  and `inodes` cases have FreeBSD goldens. Each is one byte longer than the
  shared golden, so it ends at the same place in the header. A guest with
  another root device needs its own.
* hostname(1) documents `-f` as the default behavior and `-d` as the domain
  in the node name. Both printed the node name, which has no dot. The same
  options of our command ask the resolver. The runner takes the expected
  name from `getent hosts`, whose canonical name had a domain.
* chroot(2) needs root. `security.bsd.unprivileged_chroot` was 0, so the
  unprivileged runs reported `identity`, `groups`, and `directory` as unsupported.

### FreeBSD 15.2 observations for #4049

* On a regular file, `stat -f '%r'` returned 18446744073709551615.
  Encoding that sentinel overflowed the cpio fields and left only the
  trailer. The newc, crc, odc, and bin cases require the original member
  bytes. Only character and block devices supply a device number.
* Creating a symbolic link under masks 022 and 000 gave modes 0755 and
  0777, respectively. The runner clears the mask during fixture creation,
  and extraction clears it around symlinkat(2). Both restore the previous
  mask before returning an error. The tree comparison still checks 0777.
* The descriptor case unlocks fd 1. FreeBSD rejected the pipe with
  “Operation not supported” and accepted a regular file. The runner reads
  the unlinked output file back under the same 1 MiB limit.
* On a private PTY, `stty 38400`, `stty 0`, and `stty -g` gave
  `ispeed=50:ospeed=50`. The zero_speed probe checks the rates and the
  B50 encoding in the terminal record. In 2 of 2 cases (`zero` and
  `ozero`), the expected output includes the requested speed and an
  incomplete-change diagnostic on readback.
* The monitor catches blocked SIGCHLD so the exit can wake sigtimedwait(2).
  The freebsd_wait probe checks notification before reaping and forces
  a child launch inside the scan. The scan-error probe checks mask restoration.
* FreeBSD open(2) lacks the per-open O_NOATIME flag. The tar clamped case
  requires `--atime-preserve=system`. Changing timestamps after reading
  cannot provide that behavior. The `refuse_system_atime` test checks the
  diagnostic and exit status. The `clamped-unsorted` sibling exercises
  `--clamp-mtime` and unsorted order without requesting that facility.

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
  `native_queries_and_scan_error` also checks the terminal attribute and
  signal-mask queries.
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
