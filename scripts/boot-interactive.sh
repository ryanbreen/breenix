#!/bin/bash
# Build the ARM64 kernel and userspace disk, then boot with the serial
# console on this terminal. In the default `tests` mode this is the boot-path gate
# (docs/boot-path.md) with a console you can watch and type into.
#
#   scripts/boot-interactive.sh [--mode MODE] [--program PATH] [--suite ID [--case CATEGORY[/CASE]]] [--serial-log FILE]
#                               [--idle-exit SECONDS] [--gate-timeout SECONDS] [--display | --no-display]
#                               [--qmp SOCKET] [--no-build | --build-only] [--cpus N] [--gpu-gl]
#
#   Suite mode observes DONE, holds the panel briefly, then exits with its verdict.
#   --mode MODE          tests (default): the testing kernel and its test loader
#                        probe | shell | desktop | program | suite: the production kernel, told the mode
#                        via -fw_cfg name=opt/breenix/mode (see "Boot modes" in docs/boot-path.md);
#                        desktop's window manager composes through the GPU core, so it needs --gpu-gl
#   --program PATH       for --mode program: the absolute guest path /sbin/probe runs (probe --run PATH)
#   --scratch-disk FILE  for --mode program: attach FILE, made by scripts/disk-write-scratch.sh, as a
#                        second disk the guest may write
#   --collab-host [PORT] forward LAN TCP PORT to guest collaboration port 7890 (default 7890;
#                        desktop and program modes only)
#   BREENIX_COLLAB_HOST_BIND=127.0.0.1 limits that forward to this host for collab-pair.py;
#                        the operator's default is 0.0.0.0 for LAN sharing.
#   --root-fs ext2|breenfs  root filesystem (default ext2)
#   --power-cut-after S | --power-cut-window node-writes|first-flush|between-rings | --breenfs-bit-flip
#                        headless filesystem power-cut/writer on a disposable BreenFS root
#   --milestone EFFORT/ID  score a built suite boot against that commit's measured categories
#   --case CATEGORY[/CASE]       for --mode suite: run one category or case (not full-suite evidence; not filed in Vigil)
#   --suite ID           for --mode suite: the effort suite (docs/suites/ID.json) run as PID 1, /sbin/suite-ID
#                        console selects --gpu-gl for its display-owner and scanout cases
#                        users selects --gpu-gl when its window case runs
#   --suite ID,ID,...|all  for --mode suite: several suites in one boot, in order (docs/suites/README.md,
#                        "Several suites in one boot"); the word all names the ARM64 QEMU effort suites (the GPU suite
#                        with --gpu-gl); --gate-timeout bounds each suite's wait for DONE
#                        claim-lint:ok: scripts/suite-sequence.py (resolve) expands the word.
#   --screen-checkpoints on|off  enable end/named scanout checkpoints (default on)
#   --screen-capture DISK  create a new sparse 8 GiB SCR1 disk (needs --screen-proof, or --suite window-manager)
#   --screen-proof       show text-free intent frames after pictured cases (default pace 1000 ms)
#   --pace MS            hold each completed case on screen, outside its measured window (default 0)
#   --qmp SOCKET         open a QMP socket so another process can screenshot the VM screen:
#                        scripts/qmp-screendump.py SOCKET out.png (works with --no-display)
#   --serial-log FILE    also write everything the guest prints to FILE (default: a unique file under $TMPDIR/breenix-boot/)
#   --until-desktop-ready  stop with a verdict when desktop stages complete (desktop mode only)
#   --idle-exit SECONDS  stop the VM after this many seconds without new serial output (default 300; 0 turns it off)
#   --gate-timeout SECONDS  per-suite DONE deadline (default 1800), even with --idle-exit 0
#                        c-workload-on-box defaults to each suite's allowances plus 25%
#   BREENIX_SUITE_HOLD    suite panel hold after a 2 s render delay (default 5 s)
#   --display            open QEMU's display window (the default on a Mac desktop session; BREENIX_QEMU_NOGUI=1 turns it off)
#   --no-display         serial only, even for desktop
#   --no-build           boot the kernel and disk already in target/; tests mode first refuses a disk
#                        that lacks one of the testing kernel's binaries (scripts/check-test-binaries.py)
#   --build-only         build the selected mode and exit before starting a VM
#   --transfer-artifact FILE  stage a hashed host input for --suite transfer-fixture
#   --cpus N             guest processors, 1 to 8, the ARM64 kernel's MAX_CPUS (default 4); suite cases
#                        needing more processors than this fail with their CPU prerequisite
#   --accel hvf|tcg      ARM64 accelerator (default hvf on Apple Silicon, tcg elsewhere)
#   --cpu MODEL          QEMU CPU model (default max; cortex-a72 selects the strict TCG profile)
#   --gpu-gl             also attach virtio-gpu-gl-pci, on the GL QEMU that scripts/build-qemu-gl.sh installs
#                        (VirGL on ANGLE's Metal backend), as the window's display: the GPU core drives it, and
#                        after its handoff the window shows the GPU kernel console. The window is -display cocoa,gl=es, a run without
#                        one has SPICE GL on a local socket. After the VM stops, scripts/check-host-renderer.py
#                        judges the run's host renderer attestation, host-renderer.json beside the serial log,
#                        and a refused attestation fails the boot. BREENIX_QEMU_GL_BINARY names another GL
#                        QEMU, such as the planted software-renderer copy (scripts/qemu-gl/plant-software-renderer.sh).
#
# Ctrl-A X quits QEMU; Ctrl-A C toggles the QEMU monitor. Ctrl-C goes to the guest.
# Each step prints a "==> " line so a watcher can tell building from booting.
# --help prints this header.

set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
source "$ROOT/scripts/host-slots.sh"
host_slots_start "$ROOT/scripts/$(basename "${BASH_SOURCE[0]}")" "$@"
BOOT_ARGS=("$@")
SERIAL_LOG="${TMPDIR:-/tmp}/breenix-boot/serial-$(date -u +%Y%m%dT%H%M%SZ)-$$.txt"
SERIAL_REQUESTED=0
BREENFS_FAULT_ARGS=()
IDLE_EXIT=300
GATE_TIMEOUT=1800
GATE_TIMEOUT_EXPLICIT=0
DISPLAY_MODE=
BUILD=1
BUILD_ONLY=0
CPUS=4
CPU=max
MODE=tests
ROOT_FS=ext2
PROGRAM=
SCRATCH_DISK=
SUITE=
MILESTONE=
TRANSFER_ARTIFACT=
TRANSFER_RUN_DIR=
ONLY=
PACE=
SCREEN_CHECKPOINTS=on
SCREEN_PROOF=0
SCREEN_CAPTURE=
QMP_SOCKET=
QMP_REQUESTED=0
GPU_GL=0
UNTIL_DESKTOP_READY=0
COLLAB_HOST_PORT=
COLLAB_HOST=0
COLLAB_HOST_BIND=${BREENIX_COLLAB_HOST_BIND:-0.0.0.0}

while [ "$#" -gt 0 ]; do
    case "$1" in
        --mode|--root-fs|--program|--scratch-disk|--suite|--milestone|--transfer-artifact|--case|--screen-capture|--screen-checkpoints|--pace|--serial-log|--power-cut-after|--power-cut-window|--idle-exit|--gate-timeout|--qmp|--accel|--cpus|--cpu)
            [ "$#" -ge 2 ] || { echo "$1 needs a value" >&2; exit 2; } ;;
    esac
    case "$1" in
        --mode) MODE="$2"; shift 2 ;;
        --root-fs) ROOT_FS="$2"; shift 2 ;;
        --accel) export BREENIX_ARM64_QEMU_ACCEL="$2"; shift 2 ;;
        --cpu) CPU="$2"; shift 2 ;;
        --program) PROGRAM="$2"; shift 2 ;;
        --scratch-disk) SCRATCH_DISK="$2"; shift 2 ;;
        --collab-host)
            COLLAB_HOST=1; COLLAB_HOST_PORT=7890; shift
            if [ "$#" -gt 0 ] && [[ "$1" != --* ]]; then COLLAB_HOST_PORT="$1"; shift; fi ;;
        --suite) SUITE="$2"; shift 2 ;;
        --milestone) [ -n "$2" ] || { echo "--milestone needs EFFORT/ID" >&2; exit 2; }; MILESTONE="$2"; shift 2 ;;
        --transfer-artifact) [ -n "$2" ] || { echo "--transfer-artifact needs a file" >&2; exit 2; }; TRANSFER_ARTIFACT="$2"; shift 2 ;;
        --case) [ -n "$2" ] || { echo "--case needs a category or category/case id" >&2; exit 2; }; ONLY="$2"; shift 2 ;;
        --screen-checkpoints) SCREEN_CHECKPOINTS="$2"; shift 2 ;;
        --screen-capture) SCREEN_CAPTURE="$2"; shift 2 ;;
        --screen-proof) SCREEN_PROOF=1; shift ;;
        --pace) [ -n "$2" ] || { echo "--pace needs milliseconds" >&2; exit 2; }; PACE="$2"; shift 2 ;;
        --qmp) QMP_SOCKET="$2"; QMP_REQUESTED=1; shift 2 ;;
        --serial-log) SERIAL_LOG="$2"; SERIAL_REQUESTED=1; shift 2 ;;
        --power-cut-after|--power-cut-window)
            [ "${#BREENFS_FAULT_ARGS[@]}" -eq 0 ] || { echo "select one BreenFS diagnostic" >&2; exit 2; }
            BREENFS_FAULT_ARGS=("$1" "$2"); shift 2 ;;
        --breenfs-bit-flip)
            [ "${#BREENFS_FAULT_ARGS[@]}" -eq 0 ] || { echo "select one BreenFS diagnostic" >&2; exit 2; }
            BREENFS_FAULT_ARGS=("$1"); shift ;;
        --idle-exit) IDLE_EXIT="$2"; shift 2 ;;
        --gate-timeout) GATE_TIMEOUT="$2"; GATE_TIMEOUT_EXPLICIT=1; shift 2 ;;
        --display) DISPLAY_MODE=cocoa; shift ;;
        --no-display) DISPLAY_MODE=none; shift ;;
        --no-build) BUILD=0; shift ;;
        --build-only) BUILD_ONLY=1; shift ;;
        --cpus) CPUS="$2"; shift 2 ;;
        --gpu-gl) GPU_GL=1; shift ;;
        --until-desktop-ready) UNTIL_DESKTOP_READY=1; shift ;;
        -h|--help) sed -n '2,/^# --help/p' "$0"; exit 0 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done
case "$ROOT_FS" in ext2|breenfs) ;; *) echo "--root-fs needs ext2 or breenfs" >&2; exit 2 ;; esac
[ "$BUILD_ONLY" -eq 0 ] || [ "$BUILD" -eq 1 ] || { echo "--build-only conflicts with --no-build" >&2; exit 2; }
[[ "$CPUS" =~ ^[1-8]$ ]] || { echo "--cpus needs 1 to 8 (the ARM64 kernel's MAX_CPUS), got: $CPUS" >&2; exit 2; }
case "$MODE" in
    tests|probe|shell|desktop|program|suite) ;;
    *) echo "unknown mode: $MODE (expected tests, probe, shell, desktop, program or suite)" >&2; exit 2 ;;
esac
BREENFS_DIAGNOSTIC=0
if [ "${#BREENFS_FAULT_ARGS[@]}" -ne 0 ]; then
    [ "$MODE/$SUITE/$ONLY/$ROOT_FS" = suite/filesystem/power-cut/writer/breenfs ] || {
        echo "BreenFS diagnostics need --mode suite --suite filesystem --case power-cut/writer --root-fs breenfs" >&2
        exit 2
    }
    if [ "$GPU_GL" -eq 1 ] || [ "$DISPLAY_MODE" = cocoa ] || [ "$QMP_REQUESTED" -eq 1 ] ||
        [ -n "$PACE${BREENIX_KERNEL_FEATURES:-}" ]; then
        echo "BreenFS diagnostics use their own headless profile and kernel features" >&2
        exit 2
    fi
    PYTHONPATH="$ROOT/scripts" python3 - "$GATE_TIMEOUT" "${BREENFS_FAULT_ARGS[@]}" <<'PYFAULT'
import argparse
from metal import metal_power_cut

parser = argparse.ArgumentParser(prog="boot-interactive.sh")
parser.add_argument("timeout", type=metal_power_cut.positive_seconds)
metal_power_cut.add_options(parser)
args = parser.parse_args()
if args.power_cut_after is not None and args.power_cut_after >= args.timeout:
    parser.error("--power-cut-after must be less than --gate-timeout")
PYFAULT
    BREENFS_DIAGNOSTIC=1
    DISPLAY_MODE=none
elif [ "$SUITE" = filesystem ] && [[ "$ONLY" == power-cut/* ]]; then
    echo "BreenFS writer and recovery require a power-cut or bit-flip cycle" >&2
    exit 2
fi
if [ "$COLLAB_HOST" -eq 1 ]; then
    [ "$MODE" = desktop ] || [ "$MODE" = program ] || { echo "--collab-host requires desktop or program mode" >&2; exit 2; }
    COLLAB_HOST_PORT=$(python3 - "$COLLAB_HOST_PORT" "$COLLAB_HOST_BIND" <<'PY'
import socket
import sys

value = sys.argv[1]
if not value.isascii() or not value.isdecimal() or len(value.lstrip('0')) > 5 or not 1 <= int(value) <= 65535:
    sys.exit('--collab-host needs a port from 1 to 65535')
port = int(value)
bind = sys.argv[2]
if bind not in ('0.0.0.0', '127.0.0.1'):
    sys.exit('BREENIX_COLLAB_HOST_BIND must be 0.0.0.0 or 127.0.0.1')
try:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind((bind, port))
except OSError as error:
    sys.exit(f'--collab-host port {port} cannot be bound: {error}')
print(port)
PY
    ) || exit 2
fi
[ "$UNTIL_DESKTOP_READY" -eq 0 ] || [ "$MODE" = desktop ] || { echo "--until-desktop-ready requires desktop mode" >&2; exit 2; }
case "$SCREEN_CHECKPOINTS" in on|off) ;; *) echo "--screen-checkpoints needs on or off" >&2; exit 2 ;; esac
if [ "$MODE" = program ]; then
    case "$PROGRAM" in
        /*) ;;
        "") echo "--mode program needs --program PATH" >&2; exit 2 ;;
        *) echo "--program needs an absolute guest path, got: $PROGRAM" >&2; exit 2 ;;
    esac
elif [ -n "$PROGRAM" ]; then
    echo "--program is only for --mode program" >&2; exit 2
fi
if [ -n "$SCRATCH_DISK" ]; then
    [ "$MODE" = program ] || { echo "--scratch-disk is only for --mode program" >&2; exit 2; }
    [ "$(head -n 1 "$SCRATCH_DISK" 2>/dev/null | head -c 31)" = "BREENIX DISK WRITE TEST SCRATCH" ] ||
        { echo "--scratch-disk needs an image from scripts/disk-write-scratch.sh" >&2; exit 2; }
fi
GUEST_MEMORY_MIB=512
if [ "$MODE" = suite ]; then
    [ -n "$SUITE" ] || { echo "--mode suite needs --suite ID" >&2; exit 2; }
    GPU_3D=()
    [ "$GPU_GL" -eq 0 ] || GPU_3D=(--gpu-3d)
    SUITE=$(python3 "$ROOT/scripts/suite-sequence.py" resolve "$SUITE" --target arm64-qemu ${GPU_3D[@]+"${GPU_3D[@]}"}) || exit 2
    GUEST_MEMORY_MIB=$(python3 "$ROOT/scripts/suite-sequence.py" memory "$SUITE") || exit 2
    # Console observes the GPU core's scanout and suspended display-owner work;
    # the MMIO framebuffer alone cannot provide those operations.
    if [[ ",$SUITE," == *,console,* ]]; then GPU_GL=1; fi
    # The users window case creates real GPU-backed windows for two accounts.
    if [[ ",$SUITE," == *,users,* ]]; then
        case "$ONLY" in ''|proc-dev|proc-dev/window-other-eperm) GPU_GL=1 ;; esac
    fi
    if [[ "$SUITE" == *,* ]] && [ -n "$ONLY" ]; then
        echo "--case watches one case of one suite, not a list" >&2; exit 2
    fi
elif [ -n "$SUITE" ]; then
    echo "--suite is only for --mode suite" >&2; exit 2
fi
if [[ ",$SUITE," == *,transfer-fixture,* ]]; then
    if [ "$SUITE" != transfer-fixture ] || [ "$BUILD" -ne 1 ] || [ -n "$ONLY" ] || [ "$COLLAB_HOST" -ne 0 ]; then
        echo "ARM transfer-fixture needs a standalone, built suite boot" >&2
        exit 2
    fi
    if [ "$BUILD_ONLY" -eq 0 ] && [ ! -f "$TRANSFER_ARTIFACT" ]; then
        echo "transfer-fixture needs --transfer-artifact FILE" >&2
        exit 2
    fi
    case "$TRANSFER_ARTIFACT" in /*|'') ;; *) TRANSFER_ARTIFACT="$PWD/$TRANSFER_ARTIFACT" ;; esac
elif [ -n "$TRANSFER_ARTIFACT" ]; then
    echo "--transfer-artifact needs --suite transfer-fixture" >&2
    exit 2
fi
if [ -n "$MILESTONE" ] && { [ "$MODE" != suite ] || [ -n "$ONLY" ] || [ "$BUILD" -ne 1 ] ||
        [[ ",$SUITE," == *,transfer-fixture,* ]]; }; then
    echo "--milestone needs a built suite boot without --case or transfer-fixture" >&2
    exit 2
fi
SELF_HOST=0
if [[ ",$SUITE," == *,self-host,* ]]; then
    if [ "$SUITE" != memory,processes,self-host ] || [ "$MILESTONE" != toolchain/self-host ]; then
        echo "self-host requires --suite memory,processes,self-host --milestone toolchain/self-host" >&2
        exit 2
    fi
    SELF_HOST=1
fi
if [[ ",$SUITE," == *,toolchain,* ]] && [ "$BUILD" -ne 1 ]; then
    echo "toolchain needs a built suite boot" >&2
    exit 2
fi
if [ -z "$MILESTONE" ] && [ "$BUILD_ONLY" -eq 0 ] && [ "$MODE" = suite ] && [ "$SUITE" != transfer-fixture ] && [ -z "$ONLY" ] && [ -z "${BREENIX_SUITE_ATTEMPT:-}" ]; then
    exec python3 "$ROOT/scripts/suite-sequence.py" run "$SUITE" "$SERIAL_LOG" bash "$ROOT/scripts/boot-interactive.sh" "${BOOT_ARGS[@]}"
fi
if [ -n "$ONLY" ]; then
    [ "$MODE" = suite ] && [[ "$ONLY" =~ ^[a-zA-Z0-9_./-]+$ ]] || {
        echo "--case needs --mode suite and a category or category/case id" >&2; exit 2;
    }
fi
if [ "$SCREEN_PROOF" -eq 1 ]; then
    [ "$MODE" = suite ] && [[ "$SUITE" =~ ^(gpu|breengel)(,(gpu|breengel))*$ ]] || {
        echo "--screen-proof needs gpu or breengel suites" >&2; exit 2;
    }
    [ "$SCREEN_CHECKPOINTS" = on ] || { echo "--screen-proof needs screen checkpoints on" >&2; exit 2; }
    PACE=${PACE:-1000}
fi
if [ -n "$SCREEN_CAPTURE" ]; then
    # The window manager's reference cases capture their end pictures without intent frames.
    [ "$SCREEN_PROOF" -eq 1 ] || [ "$MODE/$SUITE" = suite/window-manager ] || {
        echo "--screen-capture needs --screen-proof, or --suite window-manager" >&2; exit 2;
    }
    case "$SCREEN_CAPTURE" in /*) ;; *) SCREEN_CAPTURE="$PWD/$SCREEN_CAPTURE" ;; esac
    [ ! -e "$SCREEN_CAPTURE" ] && [ ! -L "$SCREEN_CAPTURE" ] || { echo "capture disk already exists" >&2; exit 2; }
    MODE_ARGS_CAPTURE=(-fw_cfg "name=opt/breenix/screen-capture,string=on")
else
    MODE_ARGS_CAPTURE=()
fi
if [ -n "$PACE" ]; then
    [ "$MODE" = suite ] && [[ "$PACE" =~ ^[0-9]+$ ]] && [ "${#PACE}" -le 10 ] && [ "$PACE" -le 4294967295 ] || {
        echo "--pace needs --mode suite and milliseconds from 0 to 4294967295" >&2; exit 2;
    }
    if [ "$SCREEN_PROOF" -eq 1 ]; then
        # Count the intent hold as well as BreenGL's existing stage spotlight.
        python3 - "$ROOT" "$SUITE" "$PACE" "$GATE_TIMEOUT" "$IDLE_EXIT" "${ONLY:+1}" <<'PY'
import json
import sys
from pathlib import Path
root, suite, pace, deadline, idle, selected = sys.argv[1:]
pace, deadline, idle = int(pace), float(deadline), float(idle)
holds = 0
for suite_id in suite.split(','):
    manifest = json.loads((Path(root) / 'docs/suites' / (suite_id + '.json')).read_text())
    count = int(selected) if selected else sum(len(c['cases']) for c in manifest['categories'])
    holds += count * (2 if suite_id == 'breengel' else 1)
if deadline <= 0 or idle < 0 or (pace and (pace + 1000 >= 120000
        or (idle and pace + 1000 >= idle * 1000) or pace * holds + 60000 >= deadline * 1000)):
    sys.exit('screen intent pace exceeds the progress, idle or completion budget')
PY
    else
        python3 "$ROOT/scripts/showcase-pace.py" --suite "$SUITE" --pace "$PACE" \
            --cases "${ONLY:+1}" --gate-timeout "$GATE_TIMEOUT" --idle-exit "$IDLE_EXIT"
    fi
fi
if [ -z "$DISPLAY_MODE" ]; then
    # On the operator's Mac every boot opens QEMU's window, as Parallels and VMware boots do, so a boot can be watched.
    # BREENIX_QEMU_NOGUI=1 (unattended automation), an ssh session or a host without a window server stays serial-only.
    if [ "$MODE" = desktop ]; then
        DISPLAY_MODE=cocoa
    elif [ "$(uname -s)" = Darwin ] && [ -z "${BREENIX_QEMU_NOGUI:-}" ] && [ -z "${SSH_CONNECTION:-}" ]; then
        DISPLAY_MODE=cocoa
    else
        DISPLAY_MODE=none
    fi
fi
DISPLAY_ARGS=(-display "$DISPLAY_MODE")
QEMU=qemu-system-aarch64
GPU_ARGS=()
if [ "$BUILD_ONLY" -eq 1 ]; then
    :
elif [ "$GPU_GL" -eq 1 ]; then
    QEMU="${BREENIX_QEMU_GL_BINARY:-$("$ROOT/scripts/build-qemu-gl.sh" --print-path)}" || {
        echo "--gpu-gl needs the GL QEMU: run scripts/build-qemu-gl.sh" >&2; exit 1;
    }
    # The bundle draws one guest pixel per device pixel (a 2560x1600 guest in a 1280x800-point
    # window) and, like QEMU-1x, is kept out of App Nap (#1292).
    defaults write org.breenix.qemu-gl NSAppSleepDisabled -bool YES
    # UTM's default ANGLE backend, Metal, unless the caller sets the variable (empty: ANGLE's own
    # default, its OpenGL backend).
    export ANGLE_DEFAULT_PLATFORM="${ANGLE_DEFAULT_PLATFORM-metal}"
    if [ "$DISPLAY_MODE" = cocoa ]; then
        DISPLAY_ARGS=(-display cocoa,gl=es)
    else
        SPICE_SOCKET="/tmp/breenix-spice-$$.sock"
        DISPLAY_ARGS=(-display none -spice "unix=on,addr=$SPICE_SOCKET,disable-ticketing=on,gl=es")
    fi
    # Register this display before MMIO below, so PRESENT updates console 0 in the window.
    GPU_ARGS=(-device virtio-gpu-gl-pci)
elif [ "$DISPLAY_MODE" = cocoa ] && [ "$(uname -s)" = Darwin ]; then
    # Draw the window at one guest pixel per point, as large as a VMware or Parallels window
    # (QEMU's Retina rendering otherwise shows the guest at a quarter of the area).
    QEMU="$("$ROOT/scripts/qemu-1x-app.sh" qemu-system-aarch64)"
    if [ "$QEMU" != qemu-system-aarch64 ] && QEMU_REAL="$(realpath "$(command -v qemu-system-aarch64)")"; then
        # The copy lives outside Homebrew, so name the firmware and keymap directory it would find beside itself.
        DISPLAY_ARGS+=(-L "$(dirname "$(dirname "$QEMU_REAL")")/share/qemu")
    fi
fi
MODE_ARGS=()
KERNEL_FEATURES=(--features testing)
if [ "$MODE" != tests ]; then
    MODE_ARGS=(-fw_cfg "name=opt/breenix/mode,string=$MODE")
    KERNEL_FEATURES=()
fi
# Explicit regression/profile features supplement the selected normal profile.
if [ -n "${BREENIX_KERNEL_FEATURES:-}" ]; then
    [[ "$BREENIX_KERNEL_FEATURES" =~ ^[a-zA-Z0-9_-]+(,[a-zA-Z0-9_-]+)*$ ]] || { echo "invalid kernel features" >&2; exit 2; }
    if [ "$MODE" = tests ]; then
        KERNEL_FEATURES=(--features "testing,$BREENIX_KERNEL_FEATURES")
    else
        KERNEL_FEATURES=(--features "$BREENIX_KERNEL_FEATURES")
    fi
fi
if [ "$MODE" = program ]; then
    MODE_ARGS+=(-fw_cfg "name=opt/breenix/program,string=$PROGRAM")
fi
if [ "$MODE" = suite ]; then
    # Tests play into nothing, not over what the owner of the Mac listens to.
    export BREENIX_QEMU_AUDIO="${BREENIX_QEMU_AUDIO:-none}"
    MODE_ARGS+=(-fw_cfg "name=opt/breenix/suite,string=${SUITE%%,*}")
    MODE_ARGS+=(-fw_cfg "name=opt/breenix/hostkeys,string=qmp")
    [ -z "$ONLY" ] || MODE_ARGS+=(-fw_cfg "name=opt/breenix/case,string=$ONLY")
fi
MODE_ARGS+=(-fw_cfg "name=opt/breenix/screen-checkpoints,string=$SCREEN_CHECKPOINTS")
if [ "$SCREEN_PROOF" -eq 1 ]; then
    MODE_ARGS+=(-fw_cfg "name=opt/breenix/screen-proof,string=on")
fi
if [ -n "$PACE" ]; then
    MODE_ARGS+=(-fw_cfg "name=opt/breenix/pace,string=$PACE")
fi
if [ -n "$QMP_SOCKET" ]; then
    case "$QMP_SOCKET" in /*) ;; *) QMP_SOCKET="$PWD/$QMP_SOCKET" ;; esac
fi
case "$SERIAL_LOG" in /*) ;; *) SERIAL_LOG="$PWD/$SERIAL_LOG" ;; esac

cd "$ROOT"
source "$ROOT/scripts/boot-commit.sh"
COMMIT_IDENTITY=$(boot_commit) || exit 2
if [ "$SUITE" = transfer-fixture ] && [ "$BUILD_ONLY" -eq 0 ] && [[ "$COMMIT_IDENTITY" != *' dirty=0' ]]; then
    echo "transfer-fixture evidence needs a clean checkout" >&2
    exit 2
fi
if [ -n "$MILESTONE" ] && [[ "$COMMIT_IDENTITY" != *' dirty=0' ]]; then
    echo "--milestone needs a clean checkout" >&2
    exit 2
fi
echo "==> Commit: $COMMIT_IDENTITY"
KERNEL="$ROOT/target/aarch64-breenix-kernel/release/kernel-aarch64"
DISK="$ROOT/target/ext2-aarch64.img"
KERNEL_BUILD_ARGS=()
if [ "$BREENFS_DIAGNOSTIC" -eq 1 ]; then
    KERNEL_TARGET="$ROOT/target/qemu-breenfs-faults"
    KERNEL_BUILD_ARGS=(--target-dir "$KERNEL_TARGET")
    KERNEL_FEATURES=(--features "breenfs_commit_window,breenfs_corrupt_inject")
    KERNEL="$KERNEL_TARGET/aarch64-breenix-kernel/release/kernel-aarch64"
fi

case "$MODE" in
    program) echo "==> Mode: program $PROGRAM" ;;
    suite) echo "==> Mode: suite $SUITE" ;;
    *) echo "==> Mode: $MODE" ;;
esac
# Background only build subprocesses. A lane may itself be backgrounded; the
# QEMU launcher restores boot policy independently, immediately before exec.
run_build() {
    if [ "$(uname)" = Darwin ]; then
        "$ROOT/scripts/build-background.sh" "$@"
    else
        "$@"
    fi
}
if [ "$BUILD" -eq 1 ]; then
    echo "==> Building userspace"
    run_build "$ROOT/userspace/programs/build.sh" --arch aarch64
    if [ "$MODE" = suite ] && [[ ",$SUITE," == *,rust-host,* ]]; then
        run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --rust-host
    fi
    if [ "$MODE" = suite ] && [[ ",$SUITE," == *,cxx-runtime,* ]]; then
        run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --hosted-bin suite-cxx-runtime --features cxx-runtime
        run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --cxx-runtime
    fi
    if [ "$MODE" = suite ] && [[ ",$SUITE," == *,llvm,* ]]; then
        run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --hosted-bin suite-llvm --features llvm
        run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --llvm
    fi
    if [ "$MODE" = suite ] && [[ ",$SUITE," =~ ,(rust-link|cargo), ]]; then
        run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --rust-link
    fi
    if [ "$MODE" = suite ] && [[ ",$SUITE," =~ ,(rustc|cargo|self-host), ]]; then
        if [[ ",$SUITE," == *,rustc,* ]]; then
            run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --hosted-bin suite-rustc --features rustc
        fi
        if [[ ",$SUITE," == *,cargo,* ]] || [ "$SELF_HOST" -eq 1 ]; then
            run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --cargo-suite
        fi
        if [ "$SELF_HOST" -eq 1 ]; then
            run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --hosted-bin suite-self-host --features self-host
        fi
        run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --rustc
        if [[ ",$SUITE," != *,dynamic,* ]]; then
            run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --kd-libc
            run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --kd-loader
        fi
    fi
    if [ "$MODE" = suite ] && [[ ",$SUITE," == *,dynamic,* ]]; then
        run_build "$ROOT/userspace/programs/build.sh" --arch aarch64 --dynamic
    fi
    echo "==> Building the ext2 disk"
    run_build "$ROOT/scripts/create_ext2_disk.sh" --arch aarch64
    if [ "$MODE" = tests ]; then
        echo "==> Building the testing kernel"
    else
        echo "==> Building the production kernel"
    fi
    # Ordinary production boots use the prod-profile gate's feature set.
    if [ "$MILESTONE" = toolchain/kernel-assembly ]; then
        export BREENIX_KERNEL_ASSEMBLER=bas
    fi
    run_build cargo build --release ${KERNEL_BUILD_ARGS[@]+"${KERNEL_BUILD_ARGS[@]}"} \
        ${KERNEL_FEATURES[@]+"${KERNEL_FEATURES[@]}"} --target aarch64-breenix-kernel.json \
        -Z build-std=core,alloc -Z build-std-features=compiler-builtins-mem -p kernel --bin kernel-aarch64
    "$ROOT/scripts/check-kernel-no-neon.sh" "$KERNEL"
fi
[ -f "$KERNEL" ] || { echo "No kernel at $KERNEL" >&2; exit 1; }
[ -f "$DISK" ] || { echo "No disk at $DISK" >&2; exit 1; }
if [ "$BUILD_ONLY" -eq 1 ]; then
    exit 0
fi
# These feature-only Rust modules leave names in the kernel ELF's symbol table.
# Inspect the image also with --no-build: the caller's environment can be stale.
TERMINAL_PROFILE=$(python3 - "$KERNEL" <<'PYPROFILE'
from pathlib import Path
import sys
image = Path(sys.argv[1]).read_bytes()
if b"gpu_fault_acceptance" in image:
    print("fault")
elif b"capture_oracle" in image:
    print("panic")
PYPROFILE
)
# Terminal kernels cannot produce the completion records of other boot modes.
if [ -n "$TERMINAL_PROFILE" ] && [ "$MODE" != program ]; then
    echo "terminal profile needs --mode program" >&2
    exit 2
fi
if [ "$TERMINAL_PROFILE" = fault ] && [ "$GPU_GL" -ne 1 ]; then
    echo "fault terminal profile needs --gpu-gl" >&2
    exit 2
fi
# The testing kernel loads its test binaries (kernel/src/boot/test_list.rs) from the disk; refuse a
# disk that lacks one before the VM starts, also with --no-build, which boots whatever disk target/ holds.
[ "$MODE" != tests ] || python3 "$ROOT/scripts/check-test-binaries.py" "$DISK"

if [ "$MODE" = suite ] && [[ ",$SUITE," == *",sdk,"* ]]; then
    # The Developer SDK suite's host side builds the SDK and its test apps and stages
    # them onto a copy of the disk (docs/suites/README.md, "Developer SDK").
    echo "==> Staging the Developer SDK suite's host results"
    SDK_DISK="$ROOT/target/ext2-aarch64-sdk.img"
    cp "$DISK" "$SDK_DISK"
    python3 "$ROOT/scripts/sdk-suite.py" --arch aarch64 --image "$SDK_DISK"
    DISK="$SDK_DISK"
fi

host_slot_acquire mac-boot
if [ "$SUITE" = transfer-fixture ]; then
    TRANSFER_RUN_DIR=$(mktemp -d "${TMPDIR:-/tmp}/breenix-transfer.XXXXXX")
    if [ "$SERIAL_REQUESTED" -eq 0 ]; then SERIAL_LOG="$TRANSFER_RUN_DIR/serial.txt"; fi
    echo "==> Transfer evidence: $TRANSFER_RUN_DIR"
fi
TOOLCHAIN_SSH_DIR=
if [ "$MODE" = suite ] && [[ ",$SUITE," == *,toolchain,* ]] && [ -z "$ONLY" ] && [ "$BUILD_ONLY" -eq 0 ]; then
    TOOLCHAIN_SSH_DIR=$(mktemp -d "${TMPDIR:-/tmp}/breenix-toolchain-ssh.XXXXXX")
fi
cleanup_transfer() {
    if [ -n "$TRANSFER_RUN_DIR" ]; then
        rm -f "$TRANSFER_RUN_DIR/identity" "$TRANSFER_RUN_DIR/identity.pub"
    fi
    if [ -n "$TOOLCHAIN_SSH_DIR" ]; then
        rm -f "$TOOLCHAIN_SSH_DIR/identity" "$TOOLCHAIN_SSH_DIR/identity.pub"
    fi
}
trap cleanup_transfer EXIT
if [ "$BREENFS_DIAGNOSTIC" -eq 1 ]; then
    if [ "$SERIAL_REQUESTED" -eq 1 ]; then
        mkdir -m 700 "$(dirname "$SERIAL_LOG")" || {
            echo "BreenFS diagnostics need a fresh --serial-log directory" >&2
            exit 2
        }
    else
        mkdir -p "$(dirname "$SERIAL_LOG")"
        RUN_DIR=$(mktemp -d "$(dirname "$SERIAL_LOG")/power-cut.XXXXXXXX")
        SERIAL_LOG="$RUN_DIR/serial.txt"
    fi
else
    host_slot_serial "$SERIAL_LOG"
    mkdir -p "$(dirname "$SERIAL_LOG")"
    : > "$SERIAL_LOG"
fi
WRITABLE="$(dirname "$SERIAL_LOG")/ext2-writable.img"
if [ -n "$TRANSFER_RUN_DIR" ]; then WRITABLE="$TRANSFER_RUN_DIR/ext2-writable.img"; fi
TOOLCHAIN_RECORD=
if [[ ",$SUITE," == *,toolchain,* ]] || [ "$SELF_HOST" -eq 1 ]; then
    echo "==> Building and staging the reference toolchain corpus"
    (
        toolchain_scratch=$(mktemp -d "$(dirname "$WRITABLE")/.toolchain.XXXXXX")
        trap 'rm -rf "$toolchain_scratch"' EXIT
        bundle="$toolchain_scratch/bundle"
        staging_suites="$SUITE"
        milestone_args=()
        if [ "$SELF_HOST" -eq 1 ]; then
            # The toolchain selector stages the bundle. The boot still runs the original sequence.
            staging_suites=toolchain
        elif [ -n "$MILESTONE" ]; then
            milestone_args=(--milestone "$MILESTONE")
        fi
        receipt_args=()
        if [ "$MILESTONE" = toolchain/kernel-assembly ]; then
            record=$(python3 - "$ROOT" "$KERNEL" <<'PYRECORD'
import importlib.util
from pathlib import Path
import sys
root, elf = map(Path, sys.argv[1:])
spec = importlib.util.spec_from_file_location("toolchain_image", root / "scripts/toolchain-image.py")
image = importlib.util.module_from_spec(spec)
spec.loader.exec_module(image)
records = list((elf.parent / "build").glob("kernel-*/out/kernel-assembly.record"))
matches = []
for record in records:
    try:
        image.verify_kernel_elf(record, elf, "aarch64")
        matches.append(record)
    except (OSError, ValueError):
        pass
if len(matches) != 1:
    raise SystemExit("expected exactly one kernel assembly record matching the booted ELF digest")
print(matches[0])
PYRECORD
            )
            receipt_args=(--kernel-assembly-record "$record")
        fi
        run_build "$ROOT/scripts/build-toolchain.sh" --arch aarch64 --output "$bundle" \
            --libc "$ROOT/libs/libbreenix-libc/target/aarch64-breenix/release/libc.a" \
            ${milestone_args[@]+"${milestone_args[@]}"} ${receipt_args[@]+"${receipt_args[@]}"}
        "$ROOT/scripts/create_ext2_disk.sh" --arch aarch64 --stage-from "$DISK" --output "$WRITABLE" \
            --suite "$staging_suites" --toolchain-bundle "$bundle" ${milestone_args[@]+"${milestone_args[@]}"}
        if [[ "$MILESTONE" = toolchain/c-workload-on-box || "$MILESTONE" = toolchain/kernel-assembly ]]; then
            mv "$bundle/toolchain-scratch.img" "$(dirname "$WRITABLE")/toolchain-scratch.img"
        fi
        if [ "$SELF_HOST" -eq 1 ]; then
            mkfs_target="${CARGO_TARGET_DIR:-$ROOT/tools/breenfs/target}"
            run_build cargo build --release --locked --manifest-path "$ROOT/tools/breenfs/Cargo.toml" \
                --bin breenfs-mkfs --target-dir "$mkfs_target"
            run_build python3 "$ROOT/scripts/rust-host/selfhost-fixture.py" --arch aarch64 \
                "$toolchain_scratch/self-host-scratch" "$mkfs_target/release/breenfs-mkfs" \
                "${WRITABLE%/*}/self-host-scratch.dat"
            mv "$toolchain_scratch/self-host-scratch.img" "${WRITABLE%/*}/self-host-scratch.img"
        fi
        cp "$bundle/build.json" "$SERIAL_LOG.toolchain-build.json"
    )
    if [ "$SELF_HOST" -eq 0 ]; then
        TOOLCHAIN_RECORD="$SERIAL_LOG.toolchain-build.json"
    fi
else
    cp "$DISK" "$WRITABLE"
fi
TRANSFER_PORT=
if [ -n "$TRANSFER_RUN_DIR" ]; then
    TRANSFER_SHA=${COMMIT_IDENTITY%% *}
    TRANSFER_PORT=$(python3 "$ROOT/scripts/metal/transfer-hostssh" --sha "$TRANSFER_SHA" stage-qemu \
        --run-dir "$TRANSFER_RUN_DIR" --artifact "$TRANSFER_ARTIFACT" --image "$WRITABLE" \
        --binary "$ROOT/userspace/programs/aarch64/suite-transfer-fixture.elf")
    for definition in docs/suites/server.json docs/efforts/path.json docs/boot-path.json; do
        mkdir -p "$TRANSFER_RUN_DIR/definition/$(dirname "$definition")"
        cp "$ROOT/$definition" "$TRANSFER_RUN_DIR/definition/$definition"
    done
fi
TOOLCHAIN_SSH_PORT=
if [ -n "$TOOLCHAIN_SSH_DIR" ]; then
    TOOLCHAIN_SSH_PORT=$(python3 "$ROOT/scripts/metal/transfer-hostssh" stage-qemu --toolchain \
        --run-dir "$TOOLCHAIN_SSH_DIR" --image "$WRITABLE")
fi
CAPTURE_ARGS=()
if [ -n "$SCREEN_CAPTURE" ]; then
    python3 "$ROOT/scripts/screens/capture-disk.py" "$SCREEN_CAPTURE" "$WRITABLE"
    # Add capture before root in QEMU's descending MMIO allocation order.
    CAPTURE_ARGS=(-device virtio-blk-device,drive=screen-capture
        -drive "if=none,id=screen-capture,format=raw,file=$SCREEN_CAPTURE,cache=writeback")
fi
source "$ROOT/scripts/lib/root-fs.sh"
root_fs_stage_suite
source "$ROOT/scripts/qemu-smb-forward.sh"
trap 'qemu_smb_forward_stop; cleanup_transfer' EXIT
if [ "$MODE" = suite ] && { [[ ",$SUITE," == *,gui-apps,* ]] || [[ ",$SUITE," == *,network-shares,* ]]; }; then
    SMB_SELECTED=$(PYTHONPATH="$ROOT/scripts:$ROOT/scripts/metal" python3 - "$SUITE" "$ONLY" <<'PYSMB'
import sys
from metal.metal_root import smb_gui_selection
if smb_gui_selection('suite', sys.argv[1], sys.argv[2] or None) or 'network-shares' in sys.argv[1].split(','):
    print('yes')
PYSMB
)
    if [ -n "$SMB_SELECTED" ] && [ "${BREENIX_QEMU_SMB_GUARDED:-}" != 1 ]; then
        exec python3 "$ROOT/scripts/qemu-smb-restart.py" run --serial "$SERIAL_LOG" -- \
            "$ROOT/scripts/boot-interactive.sh" "${BOOT_ARGS[@]}" --no-build --serial-log "$SERIAL_LOG"
    fi
    qemu_smb_forward_start "$MODE" "$SUITE" "$ONLY"
    python3 "$ROOT/scripts/qemu-desktop-stage.py" "$WRITABLE" "$SUITE" "$ONLY" --forward-port "$SMB_FORWARD_PORT"
fi
# Standalone UI suites have an evidence receiver and route.
EVIDENCE_PID=
cleanup_evidence() {
    qemu_smb_forward_stop
    cleanup_transfer
    if [ -n "$EVIDENCE_PID" ]; then
        kill "$EVIDENCE_PID" 2>/dev/null || true
        wait "$EVIDENCE_PID" 2>/dev/null || true
        EVIDENCE_PID=
    fi
}
trap cleanup_evidence EXIT
if [ "$MODE" = suite ] && { [ "$SUITE" = ui-testing ] || [ "$SUITE" = gui-apps ]; }; then
    "$ROOT/scripts/write-boot-target.sh" "$WRITABLE" "$SUITE" "" "" "" "" "$ROOT_FS"
    EVIDENCE_DIR="$SERIAL_LOG.evidence"
    mkdir -p "$EVIDENCE_DIR"
    rm -f "$EVIDENCE_DIR/route.json"
    python3 "$ROOT/scripts/qemu-evidence.py" serve --dir "$EVIDENCE_DIR" --parent "$$" --suite "$SUITE" &
    EVIDENCE_PID=$!
    for ((attempt=0; attempt<100; attempt++)); do
        [ ! -f "$EVIDENCE_DIR/route.json" ] || break
        kill -0 "$EVIDENCE_PID" 2>/dev/null || { echo "evidence receiver exited before ready" >&2; exit 1; }
        sleep 0.1
    done
    [ -f "$EVIDENCE_DIR/route.json" ] || { echo "evidence receiver did not become ready" >&2; exit 1; }
    python3 "$ROOT/scripts/qemu-evidence.py" stage "$WRITABLE" "$EVIDENCE_DIR" --suite "$SUITE"
fi
# The users suite's external-client cases need the boot host's real OpenSSH.
NETDEV="user,id=net0"
[ -z "$TOOLCHAIN_SSH_PORT" ] || NETDEV+=",hostfwd=tcp:127.0.0.1:$TOOLCHAIN_SSH_PORT-:22"
[ -z "$TRANSFER_PORT" ] || NETDEV+=",hostfwd=tcp:127.0.0.1:$TRANSFER_PORT-:22"
[ -z "$COLLAB_HOST_PORT" ] || NETDEV+=",hostfwd=tcp:$COLLAB_HOST_BIND:$COLLAB_HOST_PORT-:7890"
USERS_SSH_STATE=
if [ "$MODE" = suite ] && [[ ",$SUITE," == *,users,* ]] && { [ -z "$ONLY" ] || [[ "$ONLY" == ssh || "$ONLY" == ssh/* ]]; }; then
    USERS_SSH_STATE="$SERIAL_LOG.users-hostssh-state.json"
    USERS_SSH_PORT=$(python3 "$ROOT/scripts/users-hostssh.py" stage --image "$WRITABLE" --state "$USERS_SSH_STATE")
    NETDEV+=",hostfwd=tcp:127.0.0.1:$USERS_SSH_PORT-:22"
fi
FIXTURE_ARGS=()
if [ -n "$SCRATCH_DISK" ]; then
    # Before the root, as below.
    FIXTURE_ARGS=(-device virtio-blk-device,drive=scratch -drive "if=none,id=scratch,format=raw,file=$SCRATCH_DISK")
fi
if [ "$MODE" = tests ]; then
    echo "==> Preparing the read-only ext2 fixture"
    FIXTURE="$(dirname "$SERIAL_LOG")/ext2-readonly.img"
    run_build bash "$ROOT/scripts/create-readonly-ext2-fixture.sh" "$DISK" "$FIXTURE"
    # The driver scans MMIO buses upward; QEMU allocates them downward.
    # Add /home first so the writable root is still device zero.
    FIXTURE_ARGS=(-device virtio-blk-device,drive=home -drive "if=none,id=home,format=raw,readonly=on,file=$FIXTURE")
fi
if [ "$GPU_GL" -eq 1 ]; then
    export BREENIX_HOST_RENDERER_JSON="$(dirname "$SERIAL_LOG")/host-renderer.json"
    rm -f "$BREENIX_HOST_RENDERER_JSON"
fi
if [ "$BREENFS_DIAGNOSTIC" -eq 1 ]; then
    BREENFS_TOOLS_TARGET="$ROOT/tools/breenfs/target"
    run_build cargo build --locked --release --manifest-path "$ROOT/tools/breenfs/Cargo.toml" \
        --target-dir "$BREENFS_TOOLS_TARGET" --bin breenfs-check --bin breenfs-extract
    source "$ROOT/scripts/lib/root-fs.sh"
    root_fs_prepare
    source "$ROOT/docker/qemu/lib/qemu-host-lock.sh"
    qemu_host_lock_acquire
    trap 'exit 143' TERM
    trap 'exit 129' HUP
    trap 'exit 130' INT
    export BREENIX_QUIET=1 BREENIX_QUIET_MAX_LOAD=8
    if [ "$CPUS" != 4 ]; then export BREENIX_VIGIL_CPUS="$CPUS"; fi
    QEMU_PROFILE_ARGS=(-M "virt,gic-version=3" -cpu "$CPU")
    QEMU_PROFILE=$(python3 "$ROOT/scripts/qemu-arm64.py" --print-profile "$QEMU" "${QEMU_PROFILE_ARGS[@]}")
    exec 3<&0
    python3 "$ROOT/scripts/qemu-power-cut.py" "${BREENFS_FAULT_ARGS[@]}" \
        --serial "$SERIAL_LOG" --disk "$WRITABLE" --tools-dir "$BREENFS_TOOLS_TARGET/release" \
        --gate-timeout "$GATE_TIMEOUT" --profile "$QEMU_PROFILE" -- \
        python3 "$ROOT/scripts/qemu-arm64.py" "$QEMU" -rtc base=utc "${QEMU_PROFILE_ARGS[@]}" \
        -m "$GUEST_MEMORY_MIB" -smp "$CPUS" -kernel "$KERNEL" -name "Test: filesystem suite with power cuts" "${DISPLAY_ARGS[@]}" -no-reboot \
        -fw_cfg name=opt/breenix/mode,string=suite -fw_cfg name=opt/breenix/suite,string=filesystem \
        -device virtio-gpu-device -device virtio-rng-device \
        -device virtio-net-device,netdev=net0 -netdev "$NETDEV" <&3 &
    WATCHER_PID=$!
    qemu_host_lock_track_pid "$WATCHER_PID"
    wait "$WATCHER_PID"
    exit
fi
BREENFS_CORRUPT_ARGS=()
BREENFS_READ_ARGS=()
if [ "$MODE" = suite ] && [[ ",$SUITE," == *,filesystem,* ]]; then
    FIXTURE_DIR="$(dirname "$SERIAL_LOG")"
    EXT2_FIXTURE_ARG=()
    [ "$ROOT_FS" != breenfs ] || EXT2_FIXTURE_ARG=(--ext2-fixture)
    run_build bash "$ROOT/scripts/breenfs-suite-fixtures.sh" "$WRITABLE" "$FIXTURE_DIR" \
        ${EXT2_FIXTURE_ARG[@]+"${EXT2_FIXTURE_ARG[@]}"}
    if [ "$ROOT_FS" = breenfs ]; then
        # A BreenFS root and its fixtures carry no ext2 mount, which
        # buffer-cache/write-through measures. As the R240 does at /srv
        # (scripts/metal/metal_disk.py EXT2_FIXTURE), the boot carries the
        # empty ext2 volume, here in the home slot (device 1, just before
        # root), which the kernel mounts at /home.
        FIXTURE_ARGS=(-device virtio-blk-device,drive=home
            -drive "if=none,id=home,format=raw,file=$FIXTURE_DIR/ext2-fixture.img")
    fi
    BREENFS_READ_IMAGE="$FIXTURE_DIR/breenfs-read.img"
    BREENFS_DATA_IMAGE="$FIXTURE_DIR/breenfs-corrupt-data.img"
    BREENFS_NODE_IMAGE="$FIXTURE_DIR/breenfs-corrupt-node.img"
    BREENFS_CORRUPT_ARGS=(-device virtio-blk-device,drive=breenfs-corrupt-data
        -drive "if=none,id=breenfs-corrupt-data,format=raw,file=$BREENFS_DATA_IMAGE"
        -device virtio-blk-device,drive=breenfs-corrupt-node
        -drive "if=none,id=breenfs-corrupt-node,format=raw,file=$BREENFS_NODE_IMAGE")
    # The read-only disk is discovered before the two corruption disks and scratch.
    BREENFS_READ_ARGS=(-device virtio-blk-device,drive=breenfs-read
        -drive "if=none,id=breenfs-read,format=raw,readonly=on,file=$BREENFS_READ_IMAGE")
fi
# End breenfs read fixture.
source "$ROOT/scripts/lib/root-fs.sh"
root_fs_prepare
root_fs_scratch
# shellcheck source=../docker/qemu/lib/qemu-host-lock.sh
source "$ROOT/docker/qemu/lib/qemu-host-lock.sh"
qemu_host_lock_acquire

# Records host conditions through the shared slot policy (docs/boot-path.md).
if [ "$MODE" = suite ]; then
    MANIFESTS=()
    IFS=',' read -r -a SUITE_IDS <<< "$SUITE"
    for id in "${SUITE_IDS[@]}"; do MANIFESTS+=("$ROOT/docs/suites/$id.json"); done
    host_slot_quiet "${MANIFESTS[@]}"
else
    host_slot_quiet
fi
# Vigil shows the boot while it runs and scores it when it ends (does nothing without Vigil).
# Selected runs are retained as watches, never full-suite evidence (U31).
QEMU_PROFILE_ARGS=(-M virt,gic-version=3 -cpu "$CPU")
QEMU_PROFILE=$(python3 "$ROOT/scripts/qemu-arm64.py" --print-profile "$QEMU" "${QEMU_PROFILE_ARGS[@]}")
# A watched run is a distinct profile in Vigil's run.json.
if [ "${PACE:-0}" -gt 0 ]; then QEMU_PROFILE="$QEMU_PROFILE-pace-${PACE}ms"; fi
VIGIL_ID=
# A boot with other than the default 4 processors is recorded with its count, so it never stands for main.
VIGIL_CPUS=
[ "$CPUS" = 4 ] || VIGIL_CPUS=$CPUS
# This is the effective display selection, including the desktop default, not
# whether --display happened to be spelled on the command line.
export BREENIX_VIGIL_DISPLAY=false
[ "$DISPLAY_MODE" != none ] && export BREENIX_VIGIL_DISPLAY=true
export BREENIX_VIGIL_ONLY_CASE="$ONLY"
VIGIL_ID=$(BREENIX_VIGIL_CPUS="$VIGIL_CPUS" "$ROOT/scripts/vigil-record.sh" start qemu "$MODE" "$SUITE" "$SERIAL_LOG" "" "$QEMU_PROFILE")
if [ -n "$VIGIL_ID" ] && [ "$SCREEN_PROOF" -eq 1 ]; then
    VIGIL_HOME=${VIGIL_TEST_HOME:-$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)')}
    python3 - "$VIGIL_HOME/Library/Application Support/Vigil/breenix/boots/$VIGIL_ID/run.json" "$QEMU_PROFILE" "$PACE" <<'PY'
import json
import sys
import tempfile
from pathlib import Path
record = Path(sys.argv[1])
data = json.loads(record.read_text())
data.update(profile=sys.argv[2], screenProof=True, intentPaceMS=int(sys.argv[3]))
with tempfile.NamedTemporaryFile(mode='w', dir=record.parent, delete=False) as output:
    json.dump(data, output, indent=2)
    output.write('\n')
    temporary = Path(output.name)
try:
    temporary.replace(record)
finally:
    temporary.unlink(missing_ok=True)
PY
fi
# Vigil currently discards --profile for non-beast platforms. Preserve the actual
# watch configuration on the same record, without registering a second boot.
if [ -n "$VIGIL_ID" ] && [ "${PACE:-0}" -gt 0 ] && [ "$SCREEN_PROOF" -eq 0 ]; then
    VIGIL_HOME=${VIGIL_TEST_HOME:-$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)')}
    python3 "$ROOT/scripts/showcase-pace.py" --suite "$SUITE" --pace "$PACE" \
        --cases "${ONLY:+1}" --gate-timeout "$GATE_TIMEOUT" --idle-exit "$IDLE_EXIT" \
        --record "$VIGIL_HOME/Library/Application Support/Vigil/breenix/boots/$VIGIL_ID/run.json" \
        --profile "$QEMU_PROFILE"
fi
# Vigil's BreenixScreen looks for qmp.sock in the registered boot's folder, which vigil-cli makes under the
# account's home as macOS reports it (VIGIL_TEST_HOME in Vigil's tests), not under $HOME.
# Vigil's capture takes socket paths of at most 103 bytes, counted in UTF-8 (macOS itself allows 104).
if [ "$QMP_REQUESTED" -eq 0 ] && [ -n "$VIGIL_ID" ]; then
    VIGIL_HOME=${VIGIL_TEST_HOME:-$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)')}
    VIGIL_BOOT_DIR="$VIGIL_HOME/Library/Application Support/Vigil/breenix/boots/$VIGIL_ID"
    VIGIL_QMP_SOCKET="$VIGIL_BOOT_DIR/qmp.sock"
    if [ ! -d "$VIGIL_BOOT_DIR" ]; then
        echo "==> Vigil QMP disabled: no boot folder at $VIGIL_BOOT_DIR"
    elif [ "$(printf '%s' "$VIGIL_QMP_SOCKET" | wc -c)" -le 103 ]; then
        QMP_SOCKET="$VIGIL_QMP_SOCKET"
    else
        echo "==> Vigil QMP disabled: socket path exceeds 103 bytes: $VIGIL_QMP_SOCKET"
    fi
fi
# Console, window-manager and shell boots take host input through a private QMP
# socket, including one-case runs that have no Vigil socket.
HOSTKEYS_SOCKET=
if [ "$MODE" = shell ] || { [ "$MODE" = suite ] && { [[ ",$SUITE," == *,console,* ]] || [[ ",$SUITE," == *,window-manager,* ]]; }; }; then
    HOSTKEYS_SOCKET="${TMPDIR:-/tmp}/breenix-hk-$$.sock"
    [ "$(printf '%s' "$HOSTKEYS_SOCKET" | wc -c)" -le 103 ] || HOSTKEYS_SOCKET="/tmp/breenix-hk-$$.sock"
fi
QMP_ARGS=()
if [ -n "$QMP_SOCKET" ]; then
    rm -f "$QMP_SOCKET"
    QMP_ARGS=(-qmp "unix:$QMP_SOCKET,server=on,wait=off")
fi
if [ -n "$HOSTKEYS_SOCKET" ]; then
    QMP_ARGS+=(-qmp "unix:$HOSTKEYS_SOCKET,server=on,wait=off")
fi
WINDOW_NAME="Test: ${MILESTONE:-$MODE${SUITE:+ $SUITE}${PROGRAM:+ $PROGRAM}${ONLY:+ $ONLY}}"
echo "==> Booting (serial: $SERIAL_LOG; Ctrl-A X quits)"
[ -z "$QMP_SOCKET" ] || echo "==> QMP: $QMP_SOCKET (scripts/qmp-screendump.py $(printf '%q' "$QMP_SOCKET") out.png)"
# Wait interruptibly and register the watcher so a signal to this script also
# stops and reaps its QEMU before the host lock is released.
trap 'exit 143' TERM
trap 'exit 129' HUP
trap 'exit 130' INT
exec 3<&0
set +e
HOSTKEYS_PID=
if [ -n "$HOSTKEYS_SOCKET" ]; then
    python3 "$ROOT/scripts/hostkeys.py" watch --serial "$SERIAL_LOG" --backend "qmp:$HOSTKEYS_SOCKET" \
        --log "$SERIAL_LOG.hostkeys" --parent "$$" > /dev/null 2>&1 &
    HOSTKEYS_PID=$!
fi
# Terminal profiles end in an intentional panic or fatal abort, not probe's
# program completion. Their stopped serials are judged by the profile check below.
WATCH_MODE=$MODE
if [ "$MODE" = program ] && [ -n "$TERMINAL_PROFILE" ]; then
    WATCH_MODE=default
fi
WATCH_READY_ARGS=()
if [[ "$MILESTONE" = toolchain/c-workload-on-box || "$MILESTONE" = toolchain/kernel-assembly ]] && [ "$GATE_TIMEOUT_EXPLICIT" -eq 0 ]; then
    SUITE_DEADLINES=$(python3 "$ROOT/scripts/suite-deadlines.py" --arch aarch64 "$SUITE")
    WATCH_READY_ARGS+=(--suite-deadlines "$SUITE_DEADLINES")
fi
[ "$UNTIL_DESKTOP_READY" -eq 0 ] || WATCH_READY_ARGS+=(--until-desktop-ready)
[ -z "$MILESTONE" ] || WATCH_READY_ARGS+=(--milestone "$MILESTONE" --commit "${COMMIT_IDENTITY%% *}")
if [ -n "$TOOLCHAIN_RECORD" ] && [ -z "$ONLY" ]; then
    WATCH_READY_ARGS+=(--toolchain-build "$TOOLCHAIN_RECORD")
    [ -n "$MILESTONE" ] || WATCH_READY_ARGS+=(--commit "${COMMIT_IDENTITY%% *}")
fi
python3 "$ROOT/scripts/watch-qemu.py" ${WATCH_READY_ARGS[@]+"${WATCH_READY_ARGS[@]}"} --serial "$SERIAL_LOG" --mode "$WATCH_MODE" \
    --suite "$SUITE" --case "$ONLY" --idle-exit "$IDLE_EXIT" --gate-timeout "$GATE_TIMEOUT" --disk "$WRITABLE" -- python3 "$ROOT/scripts/qemu-arm64.py" "$QEMU" \
    -rtc base=utc "${QEMU_PROFILE_ARGS[@]}" -m "$GUEST_MEMORY_MIB" -smp "$CPUS" \
    -kernel "$KERNEL" -name "${WINDOW_NAME//,/,,}" \
    "${DISPLAY_ARGS[@]}" -no-reboot \
    ${MODE_ARGS[@]+"${MODE_ARGS[@]}"} \
    ${MODE_ARGS_CAPTURE[@]+"${MODE_ARGS_CAPTURE[@]}"} \
    ${QMP_ARGS[@]+"${QMP_ARGS[@]}"} \
    ${GPU_ARGS[@]+"${GPU_ARGS[@]}"} \
    -device virtio-gpu-device \
    -device virtio-keyboard-device \
    -device virtio-tablet-device \
    ${BREENFS_SCRATCH_ARGS[@]+"${BREENFS_SCRATCH_ARGS[@]}"} \
    ${BREENFS_CORRUPT_ARGS[@]+"${BREENFS_CORRUPT_ARGS[@]}"} \
    ${BREENFS_READ_ARGS[@]+"${BREENFS_READ_ARGS[@]}"} \
    ${FIXTURE_ARGS[@]+"${FIXTURE_ARGS[@]}"} \
    ${CAPTURE_ARGS[@]+"${CAPTURE_ARGS[@]}"} \
    -device virtio-blk-device,drive=ext2 \
    -drive "$ROOT_DRIVE" \
    -device virtio-rng-device \
    -device virtio-net-device,netdev=net0 \
    -netdev "$NETDEV" \
    -chardev stdio,id=con,mux=on,signal=off,logfile="$SERIAL_LOG" \
    -serial chardev:con -mon chardev=con,mode=readline <&3 &
WATCHER_PID=$!
qemu_host_lock_track_pid "$WATCHER_PID"
TRANSFER_SSH_PID=
if [ -n "$TRANSFER_PORT" ]; then
    python3 "$ROOT/scripts/metal/transfer-hostssh" watch-qemu --run-dir "$TRANSFER_RUN_DIR" \
        --serial "$SERIAL_LOG" --parent "$WATCHER_PID" > "$TRANSFER_RUN_DIR/transfer-hostssh.log" 2>&1 &
    TRANSFER_SSH_PID=$!
    qemu_host_lock_track_pid "$TRANSFER_SSH_PID"
fi
TOOLCHAIN_SSH_PID=
if [ -n "$TOOLCHAIN_SSH_PORT" ]; then
    python3 "$ROOT/scripts/metal/transfer-hostssh" watch-qemu --toolchain --run-dir "$TOOLCHAIN_SSH_DIR" \
        --serial "$SERIAL_LOG" --parent "$WATCHER_PID" > "$(dirname "$SERIAL_LOG")/toolchain-hostssh.log" 2>&1 &
    TOOLCHAIN_SSH_PID=$!
    qemu_host_lock_track_pid "$TOOLCHAIN_SSH_PID"
fi
USERS_SSH_PID=
if [ -n "$USERS_SSH_STATE" ]; then
    python3 "$ROOT/scripts/users-hostssh.py" watch --state "$USERS_SSH_STATE" --serial "$SERIAL_LOG" \
        --parent "$WATCHER_PID" > "$(dirname "$SERIAL_LOG")/users-hostssh.log" 2>&1 &
    USERS_SSH_PID=$!
    qemu_host_lock_track_pid "$USERS_SSH_PID"
fi
wait "$WATCHER_PID"
code=$?
if [ -n "$TRANSFER_SSH_PID" ]; then
    wait "$TRANSFER_SSH_PID"
    ssh_code=$?
    [ "$code" -ne 0 ] || code=$ssh_code
fi
if [ -n "$TOOLCHAIN_SSH_PID" ]; then
    wait "$TOOLCHAIN_SSH_PID"
    ssh_code=$?
    [ "$code" -ne 0 ] || code=$ssh_code
    if [ -f "$TOOLCHAIN_SSH_DIR/toolchain-hostssh.json" ]; then
        cp "$TOOLCHAIN_SSH_DIR/toolchain-hostssh.json" "$(dirname "$SERIAL_LOG")/toolchain-hostssh.json"
    fi
fi
if [ -n "$USERS_SSH_PID" ]; then
    wait "$USERS_SSH_PID"
    ssh_code=$?
    [ "$code" -ne 0 ] || code=$ssh_code
fi
set -e
cleanup_evidence
[ -z "$HOSTKEYS_PID" ] || kill "$HOSTKEYS_PID" 2>/dev/null || true
[ -z "$HOSTKEYS_SOCKET" ] || rm -f "$HOSTKEYS_SOCKET"
echo
echo "==> VM stopped (exit $code)"
printf '\n==> Commit: %s\n' "$COMMIT_IDENTITY" >> "$SERIAL_LOG"
if [ -n "$TRANSFER_RUN_DIR" ]; then
    if [ "$SERIAL_LOG" != "$TRANSFER_RUN_DIR/serial.txt" ]; then
        cp "$SERIAL_LOG" "$TRANSFER_RUN_DIR/serial.txt"
    fi
    printf '%s\n' "$code" > "$TRANSFER_RUN_DIR/exit-status"
    touch "$TRANSFER_RUN_DIR/ended"
    if [ "$code" -eq 0 ] && ! python3 "$ROOT/scripts/metal/server-suite" --target qemu \
        --milestone server/transfer --run-dir "$TRANSFER_RUN_DIR" --sha "$TRANSFER_SHA"; then
        code=1
    fi
fi
if [ "$GPU_GL" -eq 1 ]; then
    [ -z "${SPICE_SOCKET:-}" ] || rm -f "$SPICE_SOCKET"
    if ! python3 "$ROOT/scripts/check-host-renderer.py" "$BREENIX_HOST_RENDERER_JSON" --serial "$SERIAL_LOG"; then
        [ "$code" -ne 0 ] || code=1
    fi
fi
# This special profile intentionally panics; judge its stopped serial as well.
if [ "$GPU_GL" -eq 1 ] && [ "$MODE" = program ] && [ "$TERMINAL_PROFILE" = panic ]; then
    if ! python3 "$ROOT/scripts/check-gpu-panic.py" "$SERIAL_LOG"; then
        [ "$code" -ne 0 ] || code=1
    fi
fi
if [ "$TERMINAL_PROFILE" = fault ]; then
    if ! python3 "$ROOT/scripts/check-gpu-fault-routing.py" "$SERIAL_LOG"; then
        [ "$code" -ne 0 ] || code=1
    fi
fi
if [ -n "$SCREEN_CAPTURE" ] && [ -n "$VIGIL_ID" ]; then
    python3 - "$VIGIL_HOME/Library/Application Support/Vigil/breenix/boots/$VIGIL_ID/run.json" "$SCREEN_CAPTURE" <<'PYCAP'
import json
import sys
from pathlib import Path
record = Path(sys.argv[1])
data = json.loads(record.read_text())
data['screenCapture'] = sys.argv[2]
import tempfile
with tempfile.NamedTemporaryFile(mode='w', dir=record.parent, delete=False) as output:
    json.dump(data, output, indent=2)
    output.write('\n')
    temporary = Path(output.name)
try:
    temporary.replace(record)
finally:
    temporary.unlink(missing_ok=True)
PYCAP
fi
host_slot_header "$SERIAL_LOG"
"$ROOT/scripts/vigil-record.sh" finish "$VIGIL_ID" "$code"

# Propagate the watcher status; suite, probe and tests include a UTC verdict.
exit "$code"
