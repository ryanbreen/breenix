#!/usr/bin/env bash
# Disposable ARM64 QEMU disks. Build from the normal ARM image and a prepared
# installer-format operator-account file; boot stays in the foreground so it
# holds the mac-boot lease. Stop from another terminal to remove the run.
#
# vm-persistent.sh qemu build --run-dir DIR [--system-image IMAGE] --operator-account FILE [--fault panic-reboot|watchdog]
# vm-persistent.sh qemu boot --run-dir DIR --mode console|desktop [--no-display] [--kernel FILE] [--slot current|next]
#                               [--memory-mib MIB] [--ssh-port PORT] [--collab-port PORT] [--resolution WxH[@SCALE]]
#                               [--title NAME] [--share-clipboard]
# vm-persistent.sh qemu promote|rollback --run-dir DIR
# vm-persistent.sh qemu stage-candidate --run-dir DIR
# vm-persistent.sh qemu install --run-dir DIR
# vm-persistent.sh qemu migrate|check-manifests|cutover|rescue|return --run-dir DIR
# vm-persistent.sh qemu probe-migration --run-dir DIR --identity FILE --host-key FILE
# vm-persistent.sh qemu begin-retirement|reclaim-ext2 --run-dir DIR
# Each migration action stages the next boot. Cold-check the stopped migration
# before cutover, then promote a verified NEXT before staging rescue and return.
# vm-persistent.sh qemu fault-boot --run-dir DIR [--inject feeder-hang|health-hang]
# vm-persistent.sh qemu reboot --run-dir DIR
# vm-persistent.sh qemu stop --run-dir DIR [--keep]
#
# stop deletes the run. The development VM (scripts/devvm.sh) is marked
# .breenix-vm-keep instead of .breenix-vm-persistent: it can only be stopped with
# --keep, only its boots may name their memory, ports, resolution, title, and
# clipboard, and they take no mac-boot lease. --collab-port forwards that host port,
# bound on 0.0.0.0, to Gus Kit's collaboration port, 7890 (docs/guskit-sharing.md in its repository).
# --title names its window, and --share-clipboard joins its clipboard with the Mac's
# (docs/gui/shared-clipboard.md).
set -euo pipefail
ROOT=$(cd "$(dirname "$0")/.." && pwd)
umask 077
usage() { echo 'usage: vm-persistent.sh qemu build|boot|fault-boot|reboot|stop|promote|rollback|stage-candidate|install|migrate|check-manifests|cutover|rescue|return|probe-migration|begin-retirement|reclaim-ext2 --run-dir DIR [--operator-account FILE [--system-image IMAGE | --fault panic-reboot|watchdog] | --mode console|desktop [--no-display] [--kernel FILE] [--slot current|next] [--memory-mib MIB] [--ssh-port PORT] [--collab-port PORT] [--resolution WxH[@SCALE]] [--title NAME] [--share-clipboard] | --keep | --inject feeder-hang|health-hang | --identity FILE --host-key FILE]' >&2; exit 2; }
[ "$#" -ge 2 ] && [ "$1" = qemu ] || usage
op=$2; shift 2
case "$op" in build|boot|fault-boot|reboot|stop|promote|rollback|stage-candidate|install|migrate|check-manifests|cutover|rescue|return|probe-migration|begin-retirement|reclaim-ext2) ;; *) usage ;; esac
run= system= account= kernel= mode= fault= inject= slot= identity= host_key= memory= ssh_port= collab_port= resolution= title= clipboard= keep=
display_option=()
while [ "$#" -gt 0 ]; do
    if [ "$1" = --no-display ]; then
        [ "$op" = boot ] && [ "${#display_option[@]}" -eq 0 ] || usage
        display_option=(--no-display)
        shift
        continue
    fi
    if [ "$1" = --share-clipboard ]; then
        [ "$op" = boot ] && [ -z "$clipboard" ] || usage
        clipboard=1
        shift
        continue
    fi
    if [ "$1" = --keep ]; then
        [ "$op" = stop ] && [ -z "$keep" ] || usage
        keep=1
        shift
        continue
    fi
    [ "$#" -ge 2 ] && [ -n "$2" ] || usage
    case "$1" in
        --run-dir) [ -z "$run" ] || usage; run=$2 ;;
        --system-image) [ -z "$system" ] || usage; system=$2 ;;
        --operator-account) [ -z "$account" ] || usage; account=$2 ;;
        --kernel) [ -z "$kernel" ] || usage; kernel=$2 ;;
        --fault) [ -z "$fault" ] || usage; fault=$2 ;;
        --mode) [ -z "$mode" ] || usage; mode=$2 ;;
        --inject) [ -z "$inject" ] || usage; inject=$2 ;;
        --slot) [ -z "$slot" ] || usage; slot=$2 ;;
        --identity) [ -z "$identity" ] || usage; identity=$2 ;;
        --host-key) [ -z "$host_key" ] || usage; host_key=$2 ;;
        --memory-mib) [ -z "$memory" ] || usage; memory=$2 ;;
        --ssh-port) [ -z "$ssh_port" ] || usage; ssh_port=$2 ;;
        --collab-port) [ -z "$collab_port" ] || usage; collab_port=$2 ;;
        --resolution) [ -z "$resolution" ] || usage; resolution=$2 ;;
        --title) [ -z "$title" ] || usage; title=$2 ;;
        *) usage ;;
    esac
    shift 2
done
[ -n "$run" ] || usage
[ "$op" = probe-migration ] || [ -z "$identity$host_key" ] || usage
[ "$op" = boot ] || [ -z "$memory$ssh_port$collab_port$resolution$title" ] || usage
case "$memory$ssh_port$collab_port" in *[!0-9]*) usage ;; esac
[ -z "$resolution" ] || [[ "$resolution" =~ ^([0-9]+)x([0-9]+)(@[12])?$ ]] || usage
case "$title" in *[!a-zA-Z0-9_.:\ -]*) usage ;; esac
launch_option=()
[ -z "$memory" ] || launch_option+=(--memory-mib "$memory")
[ -z "$ssh_port" ] || launch_option+=(--ssh-port "$ssh_port")
[ -z "$collab_port" ] || launch_option+=(--collab-port "$collab_port")
[ -z "$resolution" ] || launch_option+=(--resolution "$resolution")
[ -z "$title" ] || launch_option+=(--title "$title")
[ -z "$clipboard" ] || launch_option+=(--share-clipboard)
case "$op" in
    build) [ -z "$inject$slot" ] && [ -n "$account" ] && [ -z "$kernel" ] && [ -z "$mode" ] || usage
           case "$fault" in ""|panic-reboot|watchdog) ;; *) usage ;; esac
           [ -z "$fault" ] || [ -z "$system" ] || usage ;;
    boot) [ -z "$inject" ] && [ -z "$fault" ] && [ -z "$system" ] && [ -z "$account" ] || usage
          case "$mode" in console|desktop) ;; *) usage ;; esac
          case "$slot" in ''|current|next) ;; *) usage ;; esac; slot=${slot:-current} ;;
    fault-boot) [ -z "$system$account$kernel$mode$fault$slot" ] || usage
                case "$inject" in ""|feeder-hang|health-hang) ;; *) usage ;; esac; mode=console ;;
    stage-candidate) [ -z "$inject$fault$system$account$kernel$mode$slot" ] || usage ;;
    probe-migration) [ -z "$inject$fault$system$account$kernel$mode$slot" ] || usage
                     [ -f "$identity" ] && [ -f "$host_key" ] || usage ;;
    reboot|stop|promote|rollback|install|migrate|check-manifests|cutover|rescue|return|begin-retirement|reclaim-ext2)
        [ -z "$inject$fault$system$account$kernel$mode$slot" ] || usage ;;
esac
# debugfs command files and QEMU comma-separated options cannot safely encode
# these characters; reject them instead of interpreting caller-supplied syntax.
case "$run" in *[!a-zA-Z0-9_./-]*) echo 'invalid run directory path' >&2; exit 2 ;; esac
case "$run" in /*) ;; *) run="$PWD/$run" ;; esac
# Whether BreenGL is the one that this commit names, so that what is built here is that commit's.
breengel_named() { [ ! -L "$ROOT/breengel" ] || "$ROOT/scripts/lanes.py" named "$@"; }
breenfs_tools="${BREENFS_TOOLS_DIR:-${CARGO_TARGET_DIR:-$ROOT/tools/breenfs/target}/release}"
if [ "$op" = build ]; then
    [ -f "$account" ] && { [ -z "$system" ] || [ -f "$system" ]; } || { echo 'system image and operator account must exist' >&2; exit 1; }
    mkdir -m 700 "$run" || exit 1
    run=$(cd "$run" && pwd -P)
    trap 'rm -rf -- "$run"' EXIT
    # Supplied images remain usable for diagnostics, but cannot attest a commit.
    # The source path rebuilds both outputs before sealing their actual bytes.
    source_commit=
    if [ -z "$system" ]; then
        [ -z "$(git -C "$ROOT" status --porcelain)" ] && breengel_named --place || { echo 'source build requires a clean checkout' >&2; exit 1; }
        source_commit=$(git -C "$ROOT" rev-parse HEAD)
        export CARGO_BUILD_JOBS=4
        unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR
        (cd "$ROOT" && cargo build --release --target aarch64-breenix-kernel.json -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64)
        cp "$ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64" "$run/kernel"
        if [ -n "$fault" ]; then
            feature=server_reboot_fault
            [ "$fault" != watchdog ] || feature=watchdog_fault_inject
            (cd "$ROOT" && cargo build --release --target aarch64-breenix-kernel.json -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64 --features "$feature")
            cp "$ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64" "$run/fault-kernel"
            printf '%s\n' "$fault" > "$run/fault-kind"
            cp "$run/kernel" "$ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64"
        fi
        "$ROOT/userspace/programs/build.sh" --arch aarch64
        BREENIX_REPRODUCIBLE_EXT2=1 "$ROOT/scripts/create_ext2_disk.sh" --arch aarch64
        [ "$source_commit" = "$(git -C "$ROOT" rev-parse HEAD)" ] && [ -z "$(git -C "$ROOT" status --porcelain)" ] && breengel_named || { echo 'sources changed during build' >&2; exit 1; }
        system="$ROOT/target/ext2-aarch64.img"
    elif [ -f "$ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64" ]; then
        # Snapshot the diagnostic default now. Imported images remain ineligible.
        cp "$ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64" "$run/kernel"
    fi
    cp "$system" "$run/system.img"
    cp "$account" "$run/operator-account"
    chmod 600 "$run/system.img" "$run/operator-account"
    PATH="$PATH:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin"
    export PATH
    command -v debugfs >/dev/null && command -v mke2fs >/dev/null && command -v tune2fs >/dev/null || { echo 'e2fsprogs is required' >&2; exit 1; }
    python3 "$ROOT/scripts/vm_site.py" power-token --out "$run/power-token"
    # debugfs returns success even when a command fails; read back each change.
    debugfs -w -R 'rm /etc/breenix/boot-target' "$run/system.img" >/dev/null 2>&1 || true
    debugfs -w -R 'rm /etc/breenix/power-token' "$run/system.img" >/dev/null 2>&1 || true
    debugfs -w -R "write $run/power-token /etc/breenix/power-token" "$run/system.img" >/dev/null 2>&1
    debugfs -w -R 'set_inode_field /etc/breenix/power-token mode 0100400' "$run/system.img" >/dev/null 2>&1
    debugfs -w -R 'set_inode_field /etc/breenix/power-token uid 0' "$run/system.img" >/dev/null 2>&1
    debugfs -w -R 'set_inode_field /etc/breenix/power-token gid 0' "$run/system.img" >/dev/null 2>&1
    debugfs -R 'cat /etc/breenix/power-token' "$run/system.img" 2>/dev/null > "$run/readback"
    cmp -s "$run/power-token" "$run/readback" || { echo 'power token staging failed' >&2; exit 1; }
    token_stat=$(debugfs -R 'stat /etc/breenix/power-token' "$run/system.img" 2>/dev/null)
    [[ $token_stat =~ Mode:[[:space:]]+0400 ]] && [[ $token_stat =~ User:[[:space:]]+0[[:space:]]+Group:[[:space:]]+0 ]] || { echo 'power token metadata staging failed' >&2; exit 1; }
    debugfs -w -R 'rm /etc/breenix/operator-account' "$run/system.img" >/dev/null 2>&1 || true
    debugfs -w -R "write $run/operator-account /etc/breenix/operator-account" "$run/system.img" >/dev/null 2>&1
    debugfs -w -R 'set_inode_field /etc/breenix/operator-account mode 0100600' "$run/system.img" >/dev/null 2>&1
    debugfs -R 'cat /etc/breenix/operator-account' "$run/system.img" 2>/dev/null > "$run/readback"
    cmp -s "$run/operator-account" "$run/readback" || { echo 'operator account staging failed' >&2; exit 1; }
    if debugfs -R 'stat /etc/breenix/boot-target' "$run/system.img" 2>/dev/null | grep -q 'Inode:'; then
        echo 'boot target removal failed' >&2; exit 1
    fi
    rm "$run/operator-account" "$run/readback"
    python3 "$ROOT/scripts/vm-image.py" "$run/system.img" "$account"
    truncate -s 1G "$run/home.img"
    mke2fs -q -t ext2 -F "$run/home.img"
    if [ -z "${BREENFS_TOOLS_DIR:-}" ]; then
        export CARGO_BUILD_JOBS=4
        CARGO_TARGET_DIR="$(dirname "$breenfs_tools")" cargo build --release \
            --manifest-path "$ROOT/tools/breenfs/Cargo.toml" \
            --bin breenfs-mkfs --bin breenfs-check --bin breenfs-extract
    fi
    python3 -B "$ROOT/scripts/vm-artifacts.py" migration-images "$ROOT" "$run" "$breenfs_tools"
    python3 "$ROOT/scripts/vm-artifacts.py" seal "$ROOT" "$run" "$source_commit"
    : > "$run/.breenix-vm-persistent"
    trap - EXIT
    echo "$run"
    exit 0
fi
kept=
[ ! -f "$run/.breenix-vm-keep" ] || kept=1
[ -d "$run" ] && [ ! -L "$run" ] && { [ -n "$kept" ] || [ -f "$run/.breenix-vm-persistent" ]; } || { echo 'not a persistent VM run directory' >&2; exit 1; }
[ -n "$kept" ] || [ -z "$memory$ssh_port$collab_port$resolution$title$clipboard$keep" ] || { echo '--memory-mib, --ssh-port, --collab-port, --resolution, --title, --share-clipboard, and --keep are for the development VM' >&2; exit 2; }
if [ -n "$kept" ]; then
    case "$op:$keep" in
        boot:|stop:1) ;;
        *) echo 'this run is the development VM; use scripts/devvm.sh' >&2; exit 1 ;;
    esac
fi
# Retain the caller's path for the new intent argument across supervision.
# Existing disk, socket and kernel arguments continue to use physical paths.
intent_run=$run
run=$(cd "$run" && pwd -P)
retirement="$run/retirement.json"
outside_retirement() {
    [ ! -e "$retirement" ] || { echo 'operation unavailable during ext2 retirement' >&2; exit 1; }
}
case "$op" in
    probe-migration)
        export PATH="$PATH:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin"
        exec python3 -B "$ROOT/scripts/vm-artifacts.py" probe-cycle "$ROOT" "$run" "$identity" "$host_key" ;;
    migrate|check-manifests|cutover|rescue|return|begin-retirement|reclaim-ext2)
        mkdir "$run/boot.lock" || { echo 'run is already booting or staging' >&2; exit 1; }
        trap 'rmdir "$run/boot.lock"' EXIT
        case "$op" in begin-retirement|reclaim-ext2) ;; *) outside_retirement ;; esac
        python3 -B "$ROOT/scripts/vm-artifacts.py" "$op" "$ROOT" "$run" "$breenfs_tools"
        exit 0 ;;
    stage-candidate|fault-boot)
        [ ! -e "$run/migration-cycle.json" ] || { echo 'operation unavailable after the ext2 images are frozen' >&2; exit 1; } ;;
    reboot) outside_retirement ;;
esac
if [ "$op" = stage-candidate ]; then
    mkdir "$run/boot.lock" || { echo 'run is already booting or staging' >&2; exit 1; }
    candidate_tmp=
    trap 'if [ -n "$candidate_tmp" ]; then rm -rf -- "$candidate_tmp"; fi; rmdir "$run/boot.lock"' EXIT
    [ ! -e "$run/migration-cycle.json" ] || { echo 'the ext2 images are frozen' >&2; exit 1; }
    candidate_tmp=$(mktemp -d "$run/candidate-stage.XXXXXX")
    [ -z "$(git -C "$ROOT" status --porcelain)" ] && breengel_named --place || { echo 'source build requires a clean checkout' >&2; exit 1; }
    source_commit=$(git -C "$ROOT" rev-parse HEAD)
    export CARGO_BUILD_JOBS=4
    unset CARGO_TARGET_DIR CARGO_BUILD_TARGET_DIR
    "$ROOT/userspace/programs/build.sh" --arch aarch64
    (cd "$ROOT" && BREENIX_REPRODUCIBLE_EXT2=1 "$ROOT/scripts/create_ext2_disk.sh" --arch aarch64)
    [ "$source_commit" = "$(git -C "$ROOT" rev-parse HEAD)" ] && [ -z "$(git -C "$ROOT" status --porcelain)" ] && breengel_named || { echo 'sources changed during build' >&2; exit 1; }
    cp "$ROOT/target/ext2-aarch64.img" "$candidate_tmp/image"
    python3 -B "$ROOT/scripts/vm_site.py" operator-account --out "$candidate_tmp/account"
    PATH="$PATH:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin"
    export PATH
    command -v debugfs >/dev/null || { echo 'debugfs is required' >&2; exit 1; }
    debugfs -w -R 'rm /etc/breenix/operator-account' "$candidate_tmp/image" >/dev/null 2>&1 || true
    debugfs -w -R "write $candidate_tmp/account /etc/breenix/operator-account" "$candidate_tmp/image" >/dev/null 2>&1
    debugfs -w -R 'set_inode_field /etc/breenix/operator-account mode 0100600' "$candidate_tmp/image" >/dev/null 2>&1
    debugfs -w -R 'set_inode_field /etc/breenix/operator-account uid 0' "$candidate_tmp/image" >/dev/null 2>&1
    debugfs -w -R 'set_inode_field /etc/breenix/operator-account gid 0' "$candidate_tmp/image" >/dev/null 2>&1
    debugfs -R 'cat /etc/breenix/operator-account' "$candidate_tmp/image" 2>/dev/null > "$candidate_tmp/readback"
    cmp -s "$candidate_tmp/account" "$candidate_tmp/readback" || { echo 'operator account staging failed' >&2; exit 1; }
    account_stat=$(debugfs -R 'stat /etc/breenix/operator-account' "$candidate_tmp/image" 2>/dev/null)
    [[ $account_stat =~ Mode:[[:space:]]+0600 ]] && [[ $account_stat =~ User:[[:space:]]+0[[:space:]]+Group:[[:space:]]+0 ]] || { echo 'operator account metadata staging failed' >&2; exit 1; }
    python3 -B "$ROOT/scripts/vm-artifacts.py" seal-candidate "$ROOT" "$run" "$candidate_tmp" "$source_commit"
    exit 0
fi
if [ "$op" = promote ] || [ "$op" = rollback ]; then
    mkdir "$run/boot.lock" || { echo 'run is already booting' >&2; exit 1; }
    trap 'rmdir "$run/boot.lock"' EXIT
    outside_retirement
    if [ -f "$run/migration-cycle.json" ]; then
        python3 -B "$ROOT/scripts/vm-artifacts.py" "$op-cycle" "$ROOT" "$run" ''
    else
        python3 "$ROOT/scripts/vm_slots.py" "$op" "$run"
    fi
    exit 0
fi
if [ "$op" = reboot ]; then
    exec python3 "$ROOT/scripts/vm-reboot.py" "$run"
fi
if [ "$op" = stop ]; then
    if [ -d "$run/boot.lock" ]; then
        python3 - "$run/qmp.sock" <<'PY'
import json, socket, sys
s = socket.socket(socket.AF_UNIX)
s.settimeout(10)
s.connect(sys.argv[1])
f = s.makefile('rwb', buffering=0)
def response():
    while True:
        message = json.loads(f.readline())
        if 'return' in message or 'error' in message:
            if 'error' in message:
                raise RuntimeError(message['error'])
            return
json.loads(f.readline())
f.write(b'{"execute":"qmp_capabilities"}\n')
response()
f.write(b'{"execute":"quit"}\n')
response()
PY
        # The boot owner removes this only after QEMU has exited.
        for _ in {1..100}; do [ -d "$run/boot.lock" ] || break; sleep .1; done
        [ ! -d "$run/boot.lock" ] || { echo 'QEMU has not exited; run retained' >&2; exit 1; }
    fi
    [ -z "$keep" ] || exit 0
    rm -rf -- "$run"
    exit 0
fi
if [ "$op" = install ]; then mode=console; fi
if [ "$op" = fault-boot ]; then kernel="$run/fault-kernel"; fi
if [ -z "$kernel" ]; then kernel="$run/kernel"; fi
[ -f "$run/system.img" ] && [ -f "$run/home.img" ] || { echo 'missing image' >&2; exit 1; }
[ ${#run} -lt 90 ] || { echo 'run path is too long for unix sockets' >&2; exit 1; }
# Re-exec under the slot supervisor before taking the run lock.
if [ -z "${BREENIX_VM_PERSISTENT_SUPERVISED:-}" ]; then
    export BREENIX_VM_PERSISTENT_SUPERVISED=1
    source "$ROOT/scripts/host-slots.sh"
    if [ "$op" = fault-boot ]; then
        args=()
        [ -z "$inject" ] || args=(--inject "$inject")
        host_slots_start "$ROOT/scripts/vm-persistent.sh" qemu fault-boot --run-dir "$run" ${args[@]+"${args[@]}"}
    elif [ "$op" = install ]; then
        host_slots_start "$ROOT/scripts/vm-persistent.sh" qemu install --run-dir "$intent_run"
    else
        host_slots_start "$ROOT/scripts/vm-persistent.sh" qemu boot --run-dir "$intent_run" --kernel "$kernel" \
            --mode "$mode" --slot "$slot" ${display_option[@]+"${display_option[@]}"} \
            ${launch_option[@]+"${launch_option[@]}"}
    fi
fi
source "$ROOT/scripts/host-slots.sh"
mkdir "$run/boot.lock" || { echo 'run is already booting' >&2; exit 1; }
pump=
monitor=
cleanup() {
    if [ -n "$monitor" ]; then
        kill -TERM "$monitor" 2>/dev/null || true
        wait "$monitor" 2>/dev/null || true
    fi
    if [ -n "$pump" ]; then
        kill -TERM "$pump" 2>/dev/null || true
        wait "$pump" 2>/dev/null || true
    fi
    rmdir "$run/boot.lock" 2>/dev/null || true; }
trap cleanup EXIT
case "$op" in
    fault-boot)
        [ ! -e "$run/migration-cycle.json" ] || { echo 'the ext2 images are frozen' >&2; exit 1; } ;;
    install)
        [ ! -e "$run/migration-cycle.json" ] || [ -f "$retirement" ] || { echo 'the ext2 images are frozen' >&2; exit 1; } ;;
esac
verify=verify
if [ "$op" = fault-boot ]; then verify=verify-fault; fi
slot_args=()
cycle_phase=
retirement_drives=()
if [ -n "$kept" ]; then
    # The intent names both volumes; without one the kernel mounts no BreenFS /home.
    python3 "$ROOT/scripts/vm-artifacts.py" verify "$ROOT" "$run" "$kernel"
    slot_args=(-fw_cfg "name=opt/breenix/intent,file=$intent_run/boot-intent")
elif [ -f "$retirement" ]; then
    [ "$mode" = console ] || { echo 'ext2 retirement uses console mode' >&2; exit 1; }
    drive_args=$(python3 -B "$ROOT/scripts/vm-artifacts.py" prepare-retirement "$ROOT" "$run" "$op:$slot")
    while IFS= read -r arg; do retirement_drives+=("$arg"); done <<< "$drive_args"
    slot_args=(-fw_cfg "name=opt/breenix/intent,file=$intent_run/boot-intent")
elif [ "$op" = boot ] && [ -f "$run/migration-cycle.json" ]; then
    cycle_phase=$(python3 -B "$ROOT/scripts/vm-artifacts.py" verify-cycle "$ROOT" "$run" '')
    slot_args=(-fw_cfg "name=opt/breenix/intent,file=$intent_run/boot-intent")
elif [ "$op" = boot ] && { [ -e "$run/slots.json" ] || [ -L "$run/slots.json" ]; }; then
    python3 "$ROOT/scripts/vm-artifacts.py" verify-slot "$ROOT" "$run" "$slot"
    slot_args=(-fw_cfg "name=opt/breenix/intent,file=$intent_run/boot-intent")
else
    [ -f "$kernel" ] || { echo 'missing kernel' >&2; exit 1; }
    python3 "$ROOT/scripts/vm-artifacts.py" "$verify" "$ROOT" "$run" "$kernel"
fi
if [ "$op" = install ] && [ ! -f "$retirement" ]; then
    python3 "$ROOT/scripts/vm_install.py" prepare "$run"
    slot_args=(-fw_cfg "name=opt/breenix/intent,file=$intent_run/boot-intent")
fi
fault_kind=
if [ "$op" = fault-boot ]; then
    fault_kind=$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1])).get("faultKind", ""))' "$run/verified-build.json")
    case "$fault_kind:$inject" in
        panic-reboot:|watchdog:feeder-hang|watchdog:health-hang) ;;
        *) echo 'fault injection does not match the built kernel' >&2; exit 1 ;;
    esac
    if [ "$fault_kind" = watchdog ]; then
        PATH="$PATH:/opt/homebrew/opt/e2fsprogs/sbin:/usr/local/opt/e2fsprogs/sbin"
        printf '%s\n' "$inject" > "$run/watchdog-intent"
        debugfs -w -R 'rm /etc/breenix/watchdog-fault' "$run/system.img" >/dev/null 2>&1 || true
        debugfs -w -R "write $run/watchdog-intent /etc/breenix/watchdog-fault" "$run/system.img" >/dev/null 2>&1
        debugfs -R 'cat /etc/breenix/watchdog-fault' "$run/system.img" 2>/dev/null > "$run/watchdog-readback"
        cmp -s "$run/watchdog-intent" "$run/watchdog-readback" || { echo 'watchdog intent staging failed' >&2; exit 1; }
        python3 "$ROOT/scripts/vm-artifacts.py" stage-intent "$ROOT" "$run" ''
        rm "$run/watchdog-intent" "$run/watchdog-readback"
    fi
fi
if [ "$op" = fault-boot ]; then printf "fault-test\n" > "$run/boot-kind"; else rm -f "$run/boot-kind"; fi
kernel="$run/boot-kernel"
[ -n "$kept" ] || host_slot_acquire mac-boot
if [ -n "$kept" ] && [ "${BREENIX_DEVVM_QUEUE:-}" = 1 ]; then
    # stop may have cancelled this start by claiming the marker.
    rm "$run/queued" || exit 1
fi
printf '%s\n' "$mode" > "$run/mode"
# A tools tree that devvm.sh send copied to another Mac has no .git and names its commit.
if [ -f "$ROOT/.breenix-commit" ]; then
    cp "$ROOT/.breenix-commit" "$run/tools-commit"
else
    git -C "$ROOT" rev-parse HEAD > "$run/tools-commit"
fi
mkdir -p "${TMPDIR:-/tmp}/breenix-boot"
serial=$(mktemp "${TMPDIR:-/tmp}/breenix-boot/vm-persistent.XXXXXX")
printf '%s\n' "$serial" > "$run/serial-path"
host_slot_serial "$serial"
headless=0
if [ -f "$retirement" ] || [ "${#display_option[@]}" -ne 0 ]; then
    headless=1
    export BREENIX_QUIET=1 BREENIX_QUIET_MAX_LOAD=8
fi
if [ -f "$retirement" ]; then
    rm -f "$run/events.sock"
fi
host_slot_quiet
rm -f "$run/serial.sock" "$run/console.sock"
python3 "$ROOT/scripts/vm-serial-pump.py" "$run" "$serial" &
pump=$!
for _ in {1..100}; do
    [ -S "$run/serial.sock" ] && [ -S "$run/console.sock" ] && break
    kill -0 "$pump" 2>/dev/null || { echo 'serial pump exited' >&2; exit 1; }
    sleep .05
done
[ -S "$run/serial.sock" ] && [ -S "$run/console.sock" ] || { echo 'serial pump did not start' >&2; exit 1; }
# A named port that is already in use fails here, before QEMU starts.
port=$(python3 -c 'import socket,sys; s=socket.socket(); s.setsockopt(socket.SOL_SOCKET,socket.SO_REUSEADDR,1); s.bind(("127.0.0.1",int(sys.argv[1]))); print(s.getsockname()[1]); s.close()' "${ssh_port:-0}")
printf '%s\n' "$port" > "$run/ssh-port"
netdev="user,id=net0,hostfwd=tcp:127.0.0.1:$port-:22"
[ -z "$collab_port" ] || netdev+=",hostfwd=tcp:0.0.0.0:$collab_port-:7890"
qemu=qemu-system-aarch64
display=(-display none)
gpu=()
if [ "$(uname -s)" = Darwin ]; then
    qemu="${BREENIX_QEMU_GL_BINARY:-$("$ROOT/scripts/build-qemu-gl.sh" --print-path)}"
    # A tools tree that devvm.sh send copied to another Mac changes no setting there (DEV-646),
    # so its QEMU may be napped while its window is hidden.
    [ -f "$ROOT/.breenix-commit" ] || defaults write org.breenix.qemu-gl NSAppSleepDisabled -bool YES
    # The QoS library selects a sleep-excluding clock for this QEMU process.
    export BREENIX_QEMU_SUSPEND_CLOCK=1
    export ANGLE_DEFAULT_PLATFORM="${ANGLE_DEFAULT_PLATFORM-metal}"
    if [ "$headless" -eq 0 ]; then
        display=(-display cocoa,gl=es)
        gpu=(-device virtio-gpu-gl-pci)
        if [ -n "$resolution" ]; then
            # The device's size is the window's until the guest draws, and fw_cfg tells the guest.
            size=${resolution%@*}
            gpu=(-device "virtio-gpu-gl-pci,xres=${size%x*},yres=${size#*x}"
                 -fw_cfg "name=opt/breenix/resolution,string=$resolution")
        fi
    fi
fi
profile=$(python3 "$ROOT/scripts/qemu-arm64.py" --print-profile "$qemu" -M virt,gic-version=3 -cpu max)
printf '%s\n' "$profile" > "$run/qemu-profile"
export BREENIX_VIGIL_ARCH=aarch64 BREENIX_VIGIL_DISPLAY=false
if [ "$(uname -s)" = Darwin ] && [ "$headless" -eq 0 ]; then export BREENIX_VIGIL_DISPLAY=true; fi
vigil=$("$ROOT/scripts/vigil-record.sh" start qemu "$mode" '' "$serial" '' "$profile")
# On interruption stop and reap only this launch before releasing its run lock.
child=
stop_child() {
    if [ -n "$child" ]; then
        kill -TERM "$child" 2>/dev/null || true
        wait "$child" 2>/dev/null || true
        child=
    fi
    "$ROOT/scripts/vigil-record.sh" finish "$vigil" 143
    exit 143
}
trap stop_child TERM HUP INT
disks=(-device virtio-blk-device,drive=home -drive "if=none,id=home,format=raw,file=$run/home.img"
       -device virtio-blk-device,drive=ext2 -drive "if=none,id=ext2,format=raw,file=$run/system.img")
if [ -f "$retirement" ]; then
    disks=("${retirement_drives[@]}")
elif [ "$op" = install ]; then
    disks=(-device virtio-blk-device,drive=home -drive "if=none,id=home,format=raw,file=$run/system.img"
           -device virtio-blk-device,drive=ext2 -drive "if=none,id=ext2,format=raw,file=$run/install-root.img")
fi
case "$cycle_phase" in
    migrate)
        disks=(-device virtio-blk-device,drive=breenfs-home -drive "if=none,id=breenfs-home,format=raw,file=$run/breenfs-home.img"
               -device virtio-blk-device,drive=breenfs-system -drive "if=none,id=breenfs-system,format=raw,file=$run/breenfs-system.img"
               -device virtio-blk-device,drive=home -drive "if=none,id=home,format=raw,file=$run/home.img,readonly=on"
               -device virtio-blk-device,drive=ext2 -drive "if=none,id=ext2,format=raw,file=$run/system.img,readonly=on"
               -device virtio-blk-device,drive=test-root -drive "if=none,id=test-root,format=raw,file=$run/test-root.img,readonly=on") ;;
    cutover|return)
        disks=(-device virtio-blk-device,drive=home -drive "if=none,id=home,format=raw,file=$run/breenfs-home.img"
               -device virtio-blk-device,drive=ext2 -drive "if=none,id=ext2,format=raw,file=$run/breenfs-system.img") ;;
    rescue)
        disks=(-device virtio-blk-device,drive=home -drive "if=none,id=home,format=raw,file=$run/home.img,readonly=on"
               -device virtio-blk-device,drive=ext2 -drive "if=none,id=ext2,format=raw,file=$run/system.img,readonly=on") ;;
esac
# The Mac's clipboard, over the port that the published SPICE agent protocol names. Before the
# disks, because the last device has the lowest address, where the kernel looks for its root disk.
share=()
[ -z "$clipboard" ] || share=(-chardev qemu-vdagent,id=clipboard,clipboard=on,mouse=off -device virtio-serial-device,max_ports=2
                              -device virtserialport,chardev=clipboard,name=com.redhat.spice.0)
action=(-device i6300esb -action watchdog=reset)
if [ "$op" = fault-boot ] && [ "$fault_kind" = panic-reboot ]; then disks=(); action+=(-action reboot=shutdown); fi
if [ "$headless" -eq 1 ] && ! python3 -c 'import os, sys; sys.exit(os.getloadavg()[0] > 8)'; then
    echo 'headless VM boot requires host load at or below 8' >&2
    "$ROOT/scripts/vigil-record.sh" finish "$vigil" 1
    exit 1
fi
if [ "$op" = install ]; then
    rm -f "$run/install-monitor-ready" "$run/install-qemu-pid"
    python3 "$ROOT/scripts/vm_install.py" monitor "$run" &
    monitor=$!
    for _ in {1..100}; do
        [ -f "$run/install-monitor-ready" ] && break
        kill -0 "$monitor" 2>/dev/null || { echo 'install monitor exited' >&2; "$ROOT/scripts/vigil-record.sh" finish "$vigil" 1; exit 1; }
        sleep .05
    done
    [ -f "$run/install-monitor-ready" ] || { echo 'install monitor did not start' >&2; "$ROOT/scripts/vigil-record.sh" finish "$vigil" 1; exit 1; }
fi
if [ -f "$retirement" ] && ! python3 -B "$ROOT/scripts/vm-artifacts.py" start-retirement "$ROOT" "$run" ''; then
    "$ROOT/scripts/vigil-record.sh" finish "$vigil" 1
    exit 1
fi
set +e
# ${name[@]+...} keeps an empty array legal under set -u in macOS's own bash 3.2, which a Mac
# that received the VM from devvm.sh send may be running this with.
python3 "$ROOT/scripts/qemu-arm64.py" "$qemu" -rtc base=utc -M virt,gic-version=3 -cpu max -m "${memory:-512}" -smp 4 \
    -name "${title:-Test: persistent VM $op $mode}" ${share[@]+"${share[@]}"} \
    -kernel "$kernel" -fw_cfg "name=opt/breenix/mode,string=$mode" ${slot_args[@]+"${slot_args[@]}"} "${display[@]}" -qmp "unix:$run/qmp.sock,server=on,wait=off" -qmp "unix:$run/events.sock,server=on,wait=off" \
    ${gpu[@]+"${gpu[@]}"} -device virtio-gpu-device -device virtio-keyboard-device -device virtio-tablet-device \
    ${disks[@]+"${disks[@]}"} "${action[@]}" \
    -device virtio-rng-device -device virtio-net-device,netdev=net0 \
    -netdev "$netdev" \
    -chardev "socket,id=con,path=$run/serial.sock,server=off" -serial chardev:con &
child=$!
if [ "$op" = install ]; then printf '%s\n' "$child" > "$run/install-qemu-pid"; fi
install_code=0
if [ "$op" = install ]; then
    wait "$monitor" || install_code=$?
    monitor=
    if [ "$install_code" -ne 0 ]; then kill -TERM "$child" 2>/dev/null || true; fi
fi
wait "$child"
code=$?
child=
# Allow the pump to consume the socket's remaining bytes before stopping it.
for _ in {1..100}; do
    kill -0 "$pump" 2>/dev/null || break
    sleep .05
done
if kill -0 "$pump" 2>/dev/null; then
    kill -TERM "$pump" 2>/dev/null || true
fi
wait "$pump" 2>/dev/null || true
pump=
set -e
if [ -f "$retirement" ]; then
    python3 -B "$ROOT/scripts/vm-artifacts.py" finish-retirement "$ROOT" "$run" "$code:$install_code" || code=1
    rm -f "$run/install-references" "$run/install-monitor-ready" "$run/install-qemu-pid"
elif [ "$op" = install ]; then
    # The installer may have written the system disk even on failure.
    python3 "$ROOT/scripts/vm-artifacts.py" stage-intent "$ROOT" "$run" '' || code=1
    if [ "$code" -eq 0 ] && [ "$install_code" -eq 0 ]; then
        candidate_kernel=$(python3 "$ROOT/scripts/vm_install.py" publish "$run") || code=1
        if [ "$code" -eq 0 ]; then
            python3 "$ROOT/scripts/vm-artifacts.py" seal-slot "$ROOT" "$run" "$run/$candidate_kernel" || code=1
        fi
        if [ "$code" -eq 0 ]; then
            python3 "$ROOT/scripts/vm_install.py" commit "$run" || code=1
        fi
    else
        code=1
    fi
    rm -f "$run/install-root.img" "$run/install-references" "$run/install-monitor-ready" "$run/install-qemu-pid"
fi
if [ -n "$cycle_phase" ]; then
    python3 -B "$ROOT/scripts/vm-artifacts.py" finish-cycle "$ROOT" "$run" "$cycle_phase:$code" || code=1
elif [ ! -f "$retirement" ] && [ "$code" -eq 0 ] && [ "$op" = boot ]; then
    python3 "$ROOT/scripts/vm-artifacts.py" continuation "$ROOT" "$run" ""
fi
host_slot_header "$serial"
"$ROOT/scripts/vigil-record.sh" finish "$vigil" "$code"
exit "$code"
