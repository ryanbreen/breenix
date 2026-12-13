#!/usr/bin/env python3
"""Supply host binaries and staged inputs to toolchain fixtures."""
import contextlib
import fcntl
import json
import os
from pathlib import Path
import platform
import shutil
import stat
import subprocess
import sys
import tempfile
import tomllib

ROOT = Path(__file__).resolve().parents[2]
TOOLCHAIN = ROOT / "toolchain"
BIN = TOOLCHAIN / "target/debug"
LIBC = ROOT / "libs/libbreenix-libc"
# userspace/programs/build.sh's per-checkout lock (scripts/build-lock.py).
USERSPACE_BUILD_LOCK = ROOT / "target/userspace-build.lock"
PINNED_CLANG = ("BREENIX_TOOLCHAIN_CLANG", "BREENIX_TOOLCHAIN_CLANG_SHA256")
PINNED_LINKER = ("BREENIX_TOOLCHAIN_LLD", "BREENIX_TOOLCHAIN_LLD_SHA256")


def skip(reason):
    print(f"SKIP: {reason}", file=sys.stderr)
    raise SystemExit(77)


def existing(*paths):
    missing = [str(p) for p in paths if not Path(p).exists()]
    if missing:
        skip("missing " + ", ".join(missing))


def require_files(*paths):
    missing = [str(path) for path in paths if not Path(path).exists()]
    if missing:
        raise FileNotFoundError("missing fixture inputs: " + ", ".join(missing))


def stage_cargo_port(destination, *, default=None):
    """Assemble the two K7 link sets, including the maps checked against their pins."""
    stage = os.environ.get("BREENIX_K7_STAGE", default)
    toolchain = Path.home() / ".local/share/breenix/toolchain"
    legacy = Path.home() / "Library/Caches/breenix-e25/k7/stage1"
    parts = {}
    for arch, suffix in (("x86_64", Path()), ("aarch64", Path("aarch64"))):
        if stage or (legacy / "bin/cargo").is_file():
            source = Path(stage or legacy) / suffix
        else:
            source = toolchain / f"k7-{arch}/stage" / suffix
        for name in ("bin/cargo", "lib/libc.so", "maps/cargo.map"):
            artifact = source / name
            if arch == "aarch64" and name == "lib/libc.so" and not artifact.is_file() and not stage:
                # K5 and K7 pin the same ARM64 shared libc.
                artifact = toolchain / "k5-aarch64-pgo/shared-libc/libc.so"
            if name == "maps/cargo.map" and (override := os.environ.get(f"BREENIX_K7_MAP_{arch.upper()}")):
                artifact = Path(override)
            parts[suffix / name] = artifact
    missing = [str(path) for path in parts.values() if not path.is_file()]
    if missing:
        raise FileNotFoundError("K7 staging needs the pinned files: " + ", ".join(missing))
    for name, source in parts.items():
        link = destination / name
        link.parent.mkdir(parents=True, exist_ok=True)
        link.symlink_to(source.resolve())


def pins(*names):
    missing = [name for name in names if not os.environ.get(name)]
    if missing:
        skip("missing " + ", ".join(missing))


def tool(name):
    path = shutil.which(name)
    if not path:
        skip(f"missing {name} on PATH")
    return Path(path).absolute()


def llvm_tools():
    clang = Path(os.environ.get("LLVM_CLANG", "/opt/homebrew/opt/llvm/bin/clang"))
    if not clang.is_file():
        clang = tool("clang")
    lld = shutil.which("ld.lld")
    if lld is None:
        host = next(line.split(": ", 1)[1] for line in subprocess.check_output(
            ["rustc", "-vV"], text=True).splitlines() if line.startswith("host: "))
        sysroot = Path(subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip())
        lld = sysroot / f"lib/rustlib/{host}/bin/gcc-ld/ld.lld"
        existing(lld)
    return clang.absolute(), Path(lld).absolute()


def cargo_bins():
    subprocess.run(["cargo", "build", "--locked", "--workspace", "--bins"], cwd=TOOLCHAIN,
                   check=True)


@contextlib.contextmanager
def userspace_build_lock():
    """Hold build.sh's lock, as scripts/build-lock.py takes it, unless this process inherits it."""
    # build-lock.py exports the path as its caller spelled it, which may run through a
    # symlink or another letter case to this checkout; a second flock on the same file
    # would wait on ourselves. Compare the files (device and inode), not the spellings,
    # as scripts/build-toolchain.sh does with `test -ef`.
    inherited = os.environ.get("BREENIX_USERSPACE_BUILD_LOCK")
    try:
        held = bool(inherited) and os.path.samefile(inherited, USERSPACE_BUILD_LOCK)
    except OSError:
        held = False
    if held:
        yield
        return
    USERSPACE_BUILD_LOCK.parent.mkdir(parents=True, exist_ok=True)
    fd = os.open(USERSPACE_BUILD_LOCK, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_nlink != 1:
            sys.exit(f"build-lock: unsafe lock file {USERSPACE_BUILD_LOCK}")
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        except BlockingIOError:
            print(f"build-lock: waiting for another build holding {USERSPACE_BUILD_LOCK}",
                  file=sys.stderr, flush=True)
            fcntl.flock(fd, fcntl.LOCK_EX)
        yield
    finally:
        os.close(fd)


def build_libc(target, env=None, target_dir=LIBC / "target"):
    archive = target_dir / target / "release/libc.a"
    command = ["cargo", "build", "--release", "--locked", "--target", ROOT / f"{target}.json",
               "--target-dir", target_dir]
    if target_dir != LIBC / "target":
        subprocess.run(command, cwd=LIBC, env=env, check=True)
        return archive
    # The checkout's own archive is the one boot-interactive.sh hands
    # build-toolchain.sh, which copies it under build.sh's lock. Cargo
    # republishes it uncleaned, fresh or not (userspace/programs/build.sh), so build and clean it under
    # that lock, and with the tools build.sh cleans it with (breenix-cc's directory;
    # LLVM_CLANG may be a Clang with no llvm-ar beside it).
    arch = "aarch64" if target.startswith("aarch64") else "x86_64"
    tools = Path(subprocess.check_output(
        [ROOT / "scripts/breenix-cc", "--arch", arch, "--tool-dir"], text=True).strip())
    with userspace_build_lock():
        subprocess.run(command, cwd=LIBC, env=env, check=True)
        subprocess.run([sys.executable, ROOT / "scripts/libc-clean-archive.py",
                        "--archive", archive, "--tool-dir", tools], cwd=ROOT, check=True)
    return archive


def arm64_test_programs(programs):
    """Build the two std ELFs embedded by the ARM64 kernel's boot-test registry."""
    library = Path(os.environ.get("BREENIX_RUST_FORK_LIBRARY", ROOT / "rust-fork/library")).resolve()
    existing(library / "std/Cargo.toml")
    subprocess.run(["bash", ROOT / "scripts/rust-fork.sh", "verify"], cwd=ROOT, check=True)
    archive = build_libc("aarch64-breenix", target_dir=ROOT / "target/host-checks/arm64-test-libc")
    clang, _ = llvm_tools()
    subprocess.run([sys.executable, ROOT / "scripts/libc-clean-archive.py",
                    "--archive", archive, "--tool-dir", clang.parent], cwd=ROOT, check=True)
    pin = tomllib.loads((ROOT / "rust-fork.toml").read_text())["commit"]
    env = dict(os.environ)
    env.pop("CARGO_ENCODED_RUSTFLAGS", None)
    env["__CARGO_TESTS_ONLY_SRC_ROOT"] = str(library)
    env["BREENIX_LIBC_ARCHIVE"] = str(archive)
    env["RUSTFLAGS"] = (f"-L native={archive.parent} -C link-arg=-T{programs / 'linker.ld'} "
                        f"-C link-arg=--allow-multiple-definition -C default-linker-libraries=no "
                        f"-C metadata=breenix_std_{pin} -Dwarnings")
    out = programs / "target"
    names = ("simple_exit", "hello_time")
    subprocess.run(["cargo", "build", "--release", "--target", ROOT / "aarch64-breenix.json",
                    "--target-dir", out, *(arg for name in names for arg in ("--bin", name))],
                   cwd=programs, env=env, check=True)
    staged = programs / "aarch64"
    staged.mkdir(exist_ok=True)
    for name in names:
        scratch = staged / f".{name}.{os.getpid()}.elf"
        shutil.copyfile(out / "aarch64-breenix/release" / name, scratch)
        scratch.replace(staged / f"{name}.elf")


def e6_runtime_env():
    library = Path(os.environ.get("BREENIX_RUST_FORK_LIBRARY", ROOT / "rust-fork/library"))
    existing(library / "core/Cargo.toml")
    snapshot = subprocess.check_output(
        ["bash", ROOT / "scripts/rust-fork.sh", "e6-library"], cwd=ROOT, text=True,
    ).strip()
    pin = tomllib.loads((ROOT / "rust-fork.toml").read_text())["commit"]
    return dict(os.environ, __CARGO_TESTS_ONLY_SRC_ROOT=snapshot,
                CARGO_ENCODED_RUSTFLAGS=f"-C\x1fmetadata=breenix_std_{pin}")


def build_brt(target, env):
    # Match the bundle producer. Only ARM64 uses brt's compiler-runtime exports.
    exports = ["--features", "exports"] if target == "aarch64-breenix" else []
    subprocess.run(["cargo", "build", "--locked", "--release", "-p", "brt", "--lib", *exports,
                    "--target", ROOT / f"{target}.json", "-Z", "build-std=core",
                    "--target-dir", TOOLCHAIN / "target"], cwd=TOOLCHAIN, env=env, check=True)
    return TOOLCHAIN / "target" / target / "release/libbrt.a"


def x86_python():
    if platform.machine() == "x86_64":
        return [sys.executable]
    if platform.system() != "Darwin":
        skip("requires x86-64 process execution for the ELF ABI fixture")
    command = ["/usr/bin/arch", "-x86_64", "/usr/bin/python3"]
    if subprocess.run([*command, "-c", "import platform; assert platform.machine() == 'x86_64'"],
                      capture_output=True).returncode:
        skip("missing Rosetta x86-64 Python for the ELF ABI fixture")
    return command


LINUX_HOST_CHECK = ("~/.claude/tools/deploy-lock.sh run breenix-bench-sitting -- "
                    "scripts/bench-qemu-arm64.sh linux-host-check")


def staged_linux_dev():
    from port_inputs import STAGES, head

    receipt = STAGES / "linux-dev.json"
    stage = f"Stage it with the bench rig (userland/bbench/RIG.md, Linux host check): {LINUX_HOST_CHECK}"
    if not receipt.is_file():
        raise FileNotFoundError(f"missing {receipt}. {stage}")
    record = json.loads(receipt.read_text())
    pin = json.loads((ROOT / "userland/bbench/linux-arm64.json").read_text())
    if (record["head"], record["system"], record["image_sha256"], record["status"]) != (
            head(), "Linux/aarch64", pin["sha256"], 0):
        raise ValueError(f"the Linux host check receipt differs from this commit or the pinned guest. {stage}")
    cases = (TOOLCHAIN / "corpus/cases").read_text().splitlines()
    lines = record["stdout"].splitlines()
    if (sorted(line for line in lines if line.startswith("linux_dev::")) !=
            sorted(f"linux_dev::{case} PASS" for case in cases)
            or lines.count(f"linux_dev: {len(cases)}/{len(cases)} passed") != 1):
        raise ValueError(f"the Linux host check receipt does not contain the full passing corpus. {stage}")
    print(record["stdout"], end="")
    return 0


def run(script):
    programs = ROOT / "userspace/programs"
    target = programs / "target"
    prefix = [sys.executable]
    if script == "arm64-test-programs":
        arm64_test_programs(programs)
        return 0
    if script == "loader":
        for arch in ("x86_64", "aarch64"):
            subprocess.run(["bash", programs / "build.sh", "--arch", arch, "--kd-loader"],
                           cwd=ROOT, check=True)
        _, lld = llvm_tools()
        env = dict(os.environ)
        env.setdefault("BREENIX_TOOLCHAIN_LLD", str(lld))
        return subprocess.call(["cargo", "test", "--locked", "--manifest-path", "libs/ld-breenix/Cargo.toml",
                                "--", "--show-output"], cwd=ROOT, env=env)

    if script.startswith("cargo:"):
        name = script.removeprefix("cargo:")
        cargo_bins()
        test_args = ["--show-output"]
        if name == "bcc":
            env = e6_runtime_env()
            build_libc("x86_64-breenix-c", env)
            build_libc("aarch64-breenix", env)
            build_brt("x86_64-breenix", env)
            build_brt("aarch64-breenix", env)
        if name == "bmake" and all(os.environ.get(pin) for pin in PINNED_CLANG):
            build_libc("x86_64-breenix-c")
            build_libc("aarch64-breenix")
            from host_fixtures import stage_busybox_reference

            stage_busybox_reference(llvm_tools()[0].parent)
            test_args.extend(["--test-threads", "1"])
        return subprocess.call(["cargo", "test", "--locked", "-p", name, "--", *test_args], cwd=TOOLCHAIN)

    match script:
        case "tests/cargo_port_test.py":
            with tempfile.TemporaryDirectory(prefix="host-check-k7-") as directory:
                stage_cargo_port(Path(directory))
                return subprocess.call([*prefix, script], cwd=ROOT,
                                       env=dict(os.environ, BREENIX_K7_STAGE=directory))
        case "tests/cxx_runtime_probe_test.py":
            from port_inputs import STAGES, load_stage

            if (STAGES / "cxx.json").is_file():
                os.environ.update(load_stage("cxx"))
            else:
                for arch in ("x86_64", "aarch64"):
                    subprocess.run([programs / "build.sh", "--arch", arch, "--cxx-runtime"],
                                   cwd=ROOT, check=True)
            subprocess.run([programs / "build.sh", "--arch", "aarch64", "--hosted-bin",
                            "suite-cxx-runtime", "--features", "cxx-runtime"], cwd=ROOT, check=True)
            if not (ROOT / "target/ext2-aarch64.img").is_file():
                subprocess.run([programs / "build.sh", "--arch", "aarch64"], cwd=ROOT, check=True)
                subprocess.run([ROOT / "scripts/create_ext2_disk.sh", "--arch", "aarch64"],
                               cwd=ROOT, check=True)
            args = []
        case "tests/rust_host_probe_test.py":
            # Build the seed and its sequence ELFs together for the byte comparison.
            subprocess.run([programs / "build.sh", "--arch", "aarch64"], cwd=ROOT, check=True)
            for arch in ("aarch64", "x86_64"):
                subprocess.run([programs / "build.sh", "--arch", arch, "--rust-host"],
                               cwd=ROOT, check=True)
            subprocess.run([ROOT / "scripts/create_ext2_disk.sh", "--arch", "aarch64"],
                           cwd=ROOT, check=True)
            args = []
        case "toolchain/tests/bar/run.py":
            clang, _ = llvm_tools()
            cargo_bins()
            args = ["--clang", clang, "--bar", BIN / "bar"]
        case "toolchain/tests/bas/run.py":
            cargo_bins()
            args = ["--bas", BIN / "bas", "--elfcheck", BIN / "elfcheck"]
        case "toolchain/tests/elfcheck/run.py":
            clang, lld = llvm_tools()
            cargo_bins()
            args = ["--clang", clang, "--lld", lld, "--elfcheck", BIN / "elfcheck"]
        case "toolchain/tests/bcc/records.py" | "toolchain/tests/bcc/varargs.py" | "toolchain/tests/bcc/x87.py":
            prefix = x86_python()
            if not script.endswith("records.py"):
                pins(*PINNED_CLANG)
            cargo_bins()
            args = [BIN / name for name in ("bcc", "bas", "bld")]
        case "toolchain/tests/bcc/interop.py":
            prefix = x86_python()
            probe = Path(os.environ.get("BREENIX_TOOLCHAIN_INTEROP_RUST", target / "x86_64-breenix/release/rust-interop.o"))
            existing(probe)
            cargo_bins()
            args = ["--bcc", BIN / "bcc", "--bas", BIN / "bas", "--bld", BIN / "bld",
                    "--rust", probe, "--libc", build_libc("x86_64-breenix-c")]
        case "toolchain/tests/bcc/linux_dev.py":
            if platform.system() != "Linux" or platform.machine() not in ("x86_64", "aarch64"):
                return staged_linux_dev()
            arch = platform.machine()
            if configured := os.environ.get("BREENIX_TOOLCHAIN_LINUX_RUNTIME"):
                runtime = Path(configured)
                require_files(runtime)
            else:
                runtime_target = ROOT / "target/toolchain-linux" / arch
                subprocess.run(["cargo", "build", "--locked", "--offline", "--release",
                                "--manifest-path", TOOLCHAIN / "rt/linux-test/Cargo.toml",
                                "--target-dir", runtime_target], cwd=ROOT, check=True)
                runtime = runtime_target / "release/liblinux_test.a"
            cargo_bins()
            args = ["--arch", arch, "--runtime", runtime, "--corpus",
                    "--bcc", BIN / "bcc", "--bas", BIN / "bas", "--bld", BIN / "bld"]
        case "toolchain/tests/bcc/c17_corpus.py":
            pins(*PINNED_CLANG)
            args = []
        case "toolchain/tests/bmake/project_host.py":
            cargo_bins()
            args = ["--bin-dir", BIN, "--libc", build_libc("x86_64-breenix-c")]
        case "toolchain/tests/libc-suite/run.py":
            env = e6_runtime_env()
            configured_brt = os.environ.get("BREENIX_TOOLCHAIN_BRT")
            brt = Path(configured_brt) if configured_brt else build_brt("x86_64-breenix", env)
            existing(brt)
            cargo_bins()
            args = ["--tools", BIN, "--libc", build_libc("x86_64-breenix-c", env),
                    "--brt", brt, "--arm-libc", build_libc("aarch64-breenix", env),
                    "--arm-brt", build_brt("aarch64-breenix", env), "--llvm-nm", tool("llvm-nm")]
        case "tests/toolchain_sysroot_test.py":
            clang, lld = llvm_tools()
            args = ["--clang", clang, "--lld", lld, "--ar", tool("llvm-ar")]
        case "tests/libc_host_test.py":
            retained = os.environ.get("BREENIX_KD_BUILD_DIR")
            # The source-built archive must not overwrite the pinned shared
            # libc and its receipt staged for the Cargo image checks.
            kd = Path(retained) if retained else ROOT / "target/host-checks/kd-libc-x86_64"
            if not retained:
                subprocess.run([programs / "build.sh", "--arch", "x86_64", "--kd-libc"],
                               cwd=ROOT, check=True, env=dict(os.environ, BREENIX_KD_BUILD_DIR=str(kd)))
            archive = kd / "libc-pic.a"
            require_files(archive)
            args = [archive]
        case "tests/toolchain_bundle_test.py" | "tests/bld_allocation_budget.py":
            bundle = Path(os.environ.get("TOOLCHAIN_X86_BUNDLE", ROOT / "target/toolchain-x86_64"))
            archive = bundle / "root/opt/breenix-dev/25.2/lib/libc.a"
            require_files(archive)
            args = [bundle]
            if script.endswith("bld_allocation_budget.py"):
                objects = bundle / "root/usr/share/breenix/toolchain/objs"
                require_files(objects)
                args = [objects, archive]
        case "tests/toolchain_inventory_test.py":
            cargo_bins()
            args = []
        case "tests/toolchain_cc_corpus_test.py":
            missing = [name for name in (*PINNED_CLANG, *PINNED_LINKER) if not os.environ.get(name)]
            if missing:
                raise ValueError("missing reference tool pins: " + ", ".join(missing))
            arch = os.environ.get("BREENIX_TOOLCHAIN_TEST_ARCH", "x86_64")
            bins = programs / ("aarch64" if arch == "aarch64" else "")
            require_files(bins / "suite-toolchain.elf")
            args = []
        case "tests/toolchain_suite_linker_test.py":
            bundle = os.environ.setdefault("TOOLCHAIN_ARM_BUNDLE", str(ROOT / "target/toolchain-aarch64"))
            require_files(Path(bundle) / "root")
            cargo_bins()
            os.environ.setdefault("TOOLCHAIN_HOST_TOOLS", str(BIN))
            args = []
        case "tests/e6_abi_test.py" | "tests/e6_runtime_test.py":
            default = "target/e6" if script.endswith("abi_test.py") else "target/e6-runtime"
            staged = Path(os.environ.get("BREENIX_E6_SYSROOT" if script.endswith("abi_test.py")
                                         else "BREENIX_E6_RUNTIME", ROOT / default))
            require_files(*(staged / arch for arch in ("aarch64", "x86_64")))
            args = [staged]
        case "tests/rust_host_libc_abi_test.py":
            for arch in ("x86_64", "aarch64"):
                deps = target / f"hosted/{arch}-breenix-hosted/release/deps"
                if not list(deps.glob("liblibc-*.rlib")):
                    skip(f"missing {deps}/liblibc-*.rlib")
            for arch in ("x86_64", "aarch64"):
                deps = target / f"hosted/{arch}-breenix-hosted/release/deps"
                subprocess.run([*prefix, script, arch, deps], cwd=ROOT, check=True)
            return 0
        case "tests/rust_host_link_test.py":
            for arch in ("x86_64", "aarch64"):
                subprocess.run([*prefix, script, "hosted_targets", "--arch", arch], cwd=ROOT, check=True)
                if not os.environ.get("BREENIX_HOST_CHECK_LINK_PROBES"):
                    subprocess.run([programs / "build.sh", "--arch", arch, "--hosted-bin", "hosted_link_probe",
                                    "--features", "hosted-link-probe"], cwd=ROOT, check=True)
                subprocess.run([*prefix, script, "hosted_link_layout", "--arch", arch], cwd=ROOT, check=True)
            return 0
        case _:
            raise ValueError(f"no toolchain host driver for {script}")
    return subprocess.call([*prefix, script, *args], cwd=ROOT)


if __name__ == "__main__":
    if sys.argv[1] in ("stage-python-tests", "port-verify", "port-check", "repin-host-fixture"):
        import port_inputs

        try:
            if sys.argv[1] == "repin-host-fixture":
                import host_fixtures

                build_dir = port_inputs.STAGES / "builds" / port_inputs.head()
                repin = {
                    "reference-clang": host_fixtures.repin_reference_clang,
                    "rust-interop": lambda: host_fixtures.repin_interop(build_dir),
                    "linker-parity": lambda: host_fixtures.repin_linker_parity(
                        build_dir, port_inputs.load_stage("reference-clang"), port_inputs.load_stage("k6")),
                }
                if len(sys.argv) != 3 or sys.argv[2] not in repin:
                    sys.exit(f"usage: host-check.py repin-host-fixture {{{','.join(repin)}}}")
                host_fixtures.write_pin(sys.argv[2], repin[sys.argv[2]]())
            elif sys.argv[1] == "stage-python-tests":
                sys.exit(port_inputs.stage_all(stage_cargo_port, llvm_tools, build_libc, sys.argv[2:]))
            elif sys.argv[1] == "port-verify":
                port_inputs.verify_stage(sys.argv[2])
            else:
                mode = sys.argv[-1] if sys.argv[-1] in ("--unittest", "--driver") else ""
                stages = sys.argv[3:-1] if mode else sys.argv[3:]
                sys.exit(port_inputs.check(sys.argv[2], stages, mode=mode))
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            sys.exit(f"toolchain port inputs: {error}")
    else:
        try:
            sys.exit(run(sys.argv[1]))
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            sys.exit(f"toolchain host check: {error}")
