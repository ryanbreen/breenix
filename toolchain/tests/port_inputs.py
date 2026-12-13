"""Stage the retained and source-built inputs consumed by the port host checks."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tarfile
import tempfile

ROOT = Path(__file__).resolve().parents[2]
TARGET = ROOT / "userspace/programs/target"
RECORDS = ROOT / "toolchain/rust-host"
STAGES = ROOT / "target/host-checks/toolchain-port"
SETUP = "nice -n 15 python3 toolchain/tests/host-check.py stage-python-tests"
CACHE = Path.home() / "Library/Caches/breenix-e25"
INSTALLED = Path.home() / ".local/share/breenix/toolchain"
PINNED_INPUTS = Path.home() / ".local/share/breenix/pinned-inputs"
MAC = "aarch64-apple-darwin"
ARCHES = ("x86_64", "aarch64")


def read_json(path):
    return json.loads(path.read_text())


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def pinned(path, sha256):
    if digest(required(path)) != sha256:
        raise ValueError(f"{path}: SHA-256 differs from the committed port record")
    return path


def required(path):
    if not path.exists():
        raise FileNotFoundError(f"missing port input: {path}")
    return path


def path_input(key, default):
    return Path(os.environ.get(key, default)).expanduser().resolve()


def cache_input(name):
    return CACHE / "host-checks" / name


def pinned_build_inputs():
    receipts = sorted(RECORDS.glob("k5/*-rebuild.json")) + sorted(RECORDS.glob("x2-*-rebuild.json"))
    for path in receipts:
        record = read_json(path)
        name = path.stem.removesuffix("-rebuild")
        directory = Path(f"k5-{name}" if path.parent.name == "k5" else name)
        if "seed_capture" in record:
            for relative, sha256 in record["inputs_sha256"].items():
                if relative.startswith("seed/"):
                    yield directory / relative, sha256
        release = record.get("hosted_release", {})
        for filename, key in (("rust.profdata", "profile_sha256"), ("llvm.profdata", "llvm_profile_sha256")):
            if key in release:
                yield directory / filename, release[key]
    x1 = read_json(RECORDS / "k7/python-inputs.json")["x1"]
    for arch in ARCHES:
        k7 = read_json(RECORDS / "k7" / f"{arch}.json")
        yield Path("k7") / arch / "bin/cargo", k7["cargo_sha256"]
        yield Path("k7") / arch / "maps/cargo.map", k7["map_sha256"]
        directory = Path(f"x1-{arch}")
        yield directory / "cargo.jsonl", x1[arch]["cargo_messages"]
        for relative, sha256 in x1[arch]["zlib_rs"].items():
            yield directory / f"{arch}-breenix-hosted" / relative, sha256


def store_input(sha256, source=None):
    """Return the store's copy of an input, publishing source first if it is absent.

    The store is flat: one regular file per input, named by its SHA-256. A
    directory input is stored as one archive (store_tree).
    """
    stored = PINNED_INPUTS / sha256
    if stored.is_symlink():
        raise ValueError(f"{stored}: the backup store requires a file copy")
    if source is not None and not stored.exists():
        PINNED_INPUTS.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=PINNED_INPUTS) as directory:
            draft = Path(directory) / sha256
            shutil.copy2(source, draft)
            pinned(draft, sha256).replace(stored)
    return pinned(stored, sha256)


def archive_tree(tree, archive):
    """Write tree as a ustar archive with sorted names and no owners or times."""
    with tarfile.open(archive, "w", format=tarfile.USTAR_FORMAT) as tar:
        for path in sorted(tree.rglob("*"), key=lambda path: path.relative_to(tree).as_posix()):
            info = tarfile.TarInfo(path.relative_to(tree).as_posix())
            if path.is_dir():
                info.type, info.mode = tarfile.DIRTYPE, 0o755
                tar.addfile(info)
            elif path.is_file():
                info.size = path.stat().st_size
                info.mode = 0o755 if os.access(path, os.X_OK) else 0o644
                with path.open("rb") as stream:
                    tar.addfile(info, stream)
            else:
                raise ValueError(f"{path}: a stored tree holds only directories and files")


def store_tree(tree):
    with tempfile.TemporaryDirectory(dir=tree.parent) as directory:
        archive = Path(directory) / "tree.tar"
        archive_tree(tree, archive)
        sha256 = digest(archive)
        store_input(sha256, archive)
    return sha256


def extract_input(sha256, destination):
    """Extract the stored archive once into destination, which names its digest."""
    if not destination.is_dir():
        archive = store_input(sha256)
        destination.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
            draft = Path(directory) / "tree"
            with tarfile.open(archive) as tar:
                tar.extractall(draft, filter="data")
            draft.replace(destination)
    return destination


def repin_command(name):
    return f"nice -n 15 python3 toolchain/tests/host-check.py repin-host-fixture {name}"


def host_fixture_record():
    return read_json(RECORDS / "host-fixtures.json")


def require_pin(name, field, sha256):
    """Fail unless sha256 is the committed pin, naming the command that re-pins it."""
    pin = host_fixture_record()[name][field]
    if sha256 != pin:
        raise ValueError(f"{name} {field} is {sha256}, but toolchain/rust-host/host-fixtures.json "
                         f"pins {pin}. Re-pin with: {repin_command(name)}")
    return pin


def host_fixture_pins():
    for name, record in host_fixture_record().items():
        for field in ("sha256", "archive_sha256"):
            if field in record:
                yield name, record[field]


def stage_pinned_build_inputs():
    destination = STAGES / "pinned-build-inputs"
    errors = []
    for relative, sha256 in pinned_build_inputs():
        try:
            retain(store_input(sha256), destination / relative)
        except (OSError, ValueError) as error:
            errors.append(f"{relative}: {error}")
    if errors:
        raise ValueError("\n".join(errors))
    return {}


def output(*argv):
    return subprocess.check_output(argv, cwd=ROOT, text=True).strip()


def retain(source, destination):
    source = required(source).resolve()
    if source != destination.resolve():
        destination.parent.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
            link = Path(directory) / destination.name
            link.symlink_to(source)
            link.replace(destination)
    return destination


def run(*argv, cwd=ROOT, **env):
    subprocess.run(argv, cwd=cwd, env=dict(os.environ, **{k: str(v) for k, v in env.items()}),
                   check=True)


def userspace(arch, *options, **env):
    run(ROOT / "userspace/programs/build.sh", "--arch", arch, *options, **env)


def stage_fork():
    run("bash", ROOT / "scripts/rust-fork.sh", "sync", "--with-llvm")
    return {}


def stage_python():
    venv = STAGES / "python"
    python = venv / "bin/python3"
    if not python.is_file():
        run(sys.executable, "-m", "venv", venv)
    run(python, "-m", "pip", "install", "--disable-pip-version-check", "-r",
        ROOT / "toolchain/tests/python-host-requirements.txt")
    return {}


def stage_k6():
    from host_fixtures import retain_k6

    env = {}
    for arch, suffix, name in (("x86_64", "fixture", "BREENIX_K6_FIXTURE"),
                               ("aarch64", "aarch64", "BREENIX_K6_AARCH64_FIXTURE")):
        fixture = path_input(name, CACHE / "k6" / suffix)
        fixture = retain_k6(arch, fixture, STAGES / "k6" / arch)
        run(sys.executable, ROOT / "scripts/rust-host/check-k6-fixture.py", "--arch", arch,
            **{name: fixture})
        env[name] = fixture
    return env


def stage_k5_compilers():
    env = {}
    for arch, twin, installed, k6 in (
        ("x86_64", "k5/twin", "k5-x86_64", "BREENIX_K6_FIXTURE"),
        ("aarch64", "ak5", "k5-aarch64-pgo", "BREENIX_K6_AARCH64_FIXTURE"),
    ):
        suffix = arch.upper()
        record = read_json(RECORDS / "k5" / f"{arch}.json")
        cache = path_input(f"BREENIX_K5_TWIN_{suffix}", CACHE / twin)
        hosted = path_input(f"BREENIX_K5_BUILD_{suffix}", INSTALLED / installed)
        compiler = pinned(cache / "build" / MAC / "stage1/bin/rustc", record["mac_rustc_sha256"])
        userspace(arch, "--rustc", BREENIX_RUSTC_PORT_BUILDS=hosted)
        env.update({
            f"BREENIX_K5_MAC_RUSTC_{suffix}": compiler,
            f"BREENIX_K5_SYSROOT_{suffix}": Path(load_stage("k6")[k6]) / "sysroot",
        })
        if arch == "aarch64":
            env["BREENIX_ARM_K5_TWIN"] = cache
            libc = path_input("BREENIX_K5_LINK_LIBC_AARCH64", hosted / "shared-libc/libc.so")
            env["BREENIX_K5_LINK_LIBC_AARCH64"] = pinned(libc, record["hosted_link"]["libc_sha256"])
    return env


def stage_k5():
    env = {}
    for arch in ARCHES:
        key = f"BREENIX_K5_HOSTED_{arch.upper()}"
        destination = STAGES / f"k5-{arch}"
        stage = path_input(key, cache_input(destination.name))
        rebuild = read_json(RECORDS / "k5" / f"{arch}-rebuild.json")
        for relative, sha256 in rebuilt_files(rebuild).items():
            pinned(stage / relative, sha256)
        env[key] = retain(stage, destination)
    return env


def stage_kd():
    record = read_json(RECORDS / "hosted-libc-x86_64.json")
    libc = path_input("BREENIX_KD_LIBC_INPUT", INSTALLED / "k5-x86_64/shared-libc/libc.so")
    pinned(libc, record["sha256"])
    kd = TARGET / "kd"
    userspace("x86_64", "--kd-loader", BREENIX_KD_BUILD_DIR=kd)
    # Publish the same two-file receipt as the hosted branch of metal-build.
    with tempfile.TemporaryDirectory(dir=kd) as directory:
        draft = Path(directory)
        shutil.copyfile(libc, draft / "libc.so")
        pinned(draft / "libc.so", record["sha256"])
        with (kd / "ld-breenix.so").open("rb") as loader:
            receipt = {"ld-breenix.so": hashlib.file_digest(loader, "sha256").hexdigest(),
                       "libc.so": record["sha256"]}
        (draft / "build.json").write_text(json.dumps(receipt))
        for name in ("libc.so", "build.json"):
            (draft / name).replace(kd / name)
    userspace("aarch64", "--dynamic")
    return {}


def stage_images():
    for arch in ARCHES:
        userspace(arch, "--rust-link")
        userspace(arch, "--cargo-suite")
        userspace(arch, "--hosted-bin", "suite-rustc", "--features", "rustc")
    userspace("x86_64", "--hosted-bin", "suite-d1", "--features", "d1")
    userspace("aarch64", "--hosted-bin", "suite-self-host", "--features", "self-host")
    k5 = load_stage("k5-compilers")
    return {"BREENIX_ARM_K5_TWIN": k5["BREENIX_ARM_K5_TWIN"],
            "BREENIX_HOSTED_LIBC": k5["BREENIX_K5_LINK_LIBC_AARCH64"],
            **load_stage("k6")}


def runtime_builds():
    key = "BREENIX_CXX_RUNTIME_BUILDS"
    configured = os.environ.get(key)
    if configured:
        return path_input(key, configured)
    default = ROOT / "build/cxx-runtime"
    candidates = [default, *sorted((CACHE / "k4").glob("u2-runtime.*"))]
    pins = {arch: read_json(RECORDS / "k3" / f"{arch}.json")["archives"] for arch in ARCHES}
    for candidate in candidates:
        try:
            for arch, archives in pins.items():
                required(candidate / arch / "record.json")
                for name, entry in archives.items():
                    pinned(candidate / arch / "build/lib" / name, entry["sha256"])
        except (OSError, ValueError):
            continue
        return candidate
    return default


def stage_cxx():
    builds = runtime_builds()
    for arch in ARCHES:
        directory = builds / arch
        receipt = directory / "record.json"
        if not receipt.is_file() and builds == ROOT / "build/cxx-runtime":
            run(sys.executable, ROOT / "scripts/rust-host/cxx_runtime.py", arch,
                "--scratch", directory, "--record", receipt)
        record = read_json(RECORDS / "k3" / f"{arch}.json")
        for name, entry in record["archives"].items():
            pinned(directory / "build/lib" / name, entry["sha256"])
        userspace(arch, "--cxx-runtime", BREENIX_CXX_RUNTIME_BUILDS=builds,
                  BREENIX_CXX_RUNTIME_STAGE_LIBS="1")
    return {"BREENIX_CXX_RUNTIME_BUILDS": builds, "BREENIX_CXX_RUNTIME_ROOT": TARGET / "cxx-runtime"}


def stage_llvm():
    cxx = load_stage("cxx")
    default = ROOT / "build/llvm-port"
    if not all((default / arch / "record.json").exists() for arch in ARCHES) and (CACHE / "k4").is_dir():
        default = CACHE / "k4"
    builds = path_input("BREENIX_LLVM_PORT_BUILDS", default)
    for arch in ARCHES:
        directory = builds / arch
        receipt = directory / "record.json"
        if not receipt.exists() and builds == ROOT / "build/llvm-port":
            recipe = [sys.executable, ROOT / "scripts/rust-host/llvm_port.py", arch, "--scratch", directory]
            run(*recipe, BREENIX_CXX_RUNTIME_BUILDS=cxx["BREENIX_CXX_RUNTIME_BUILDS"])
            run(*recipe, "--compile")
        record = read_json(RECORDS / "k4" / f"{arch}.json")
        for name, digest in (record["archives"] | record["objects"]).items():
            pinned(directory / "build" / name, digest)
        userspace(arch, "--llvm", BREENIX_LLVM_PORT_BUILDS=builds, **cxx)
    return {"BREENIX_LLVM_PORT_BUILDS": builds}


def stage_k7(assemble):
    destination = STAGES / "k7"
    with tempfile.TemporaryDirectory(dir=STAGES) as directory:
        draft = Path(directory)
        assemble(draft, default=cache_input("k7-stage"))
        for arch, suffix in (("x86_64", Path()), ("aarch64", Path("aarch64"))):
            record = read_json(RECORDS / "k7" / f"{arch}.json")
            for name, key in (("bin/cargo", "cargo_sha256"), ("lib/libc.so", "libc_sha256"),
                              ("maps/cargo.map", "map_sha256")):
                pinned(draft / suffix / name, record[key])
        for source in draft.rglob("*"):
            if source.is_symlink():
                target = destination / source.relative_to(draft)
                target.parent.mkdir(parents=True, exist_ok=True)
                source.replace(target)
    return {"BREENIX_K7_STAGE": destination}


def stage_k7_twins():
    env = {}
    pins = read_json(RECORDS / "k7/python-inputs.json")
    for arch in ARCHES:
        suffix = arch.upper()
        record = read_json(RECORDS / "k7" / f"{arch}.json")
        base = STAGES / "k7-mac" / arch
        cache = cache_input(f"k7-mac/{arch}")
        cargo_key = f"BREENIX_K7_MAC_CARGO_{suffix}"
        cargo = pinned(path_input(cargo_key, cache / "bin/cargo"), record["mac_cargo_sha256"])
        env[cargo_key] = retain(cargo, base / "bin/cargo")
        std_key = f"BREENIX_K7_MAC_STDLIB_{suffix}"
        relative = Path("lib/rustlib") / record["mac_target"] / "lib"
        rustlib = base / relative
        deps = required(path_input(std_key, cache / relative))
        std_pins = pins["mac_stdlib"][record["mac_target"]]
        library_files = {path.name for path in deps.iterdir()
                         if path.suffix in (".rlib", ".rmeta", ".dylib")}
        if library_files != std_pins.keys():
            raise ValueError(f"{deps}: Mac stdlib file set differs from the committed port record")
        for name, sha256 in std_pins.items():
            retain(pinned(deps / name, sha256), rustlib / name)
        env[std_key] = rustlib
    run("cargo", "build", "--locked", "--release", "-p", "bld", cwd=ROOT / "toolchain")
    return env


def stage_x1():
    env = {}
    pins = read_json(RECORDS / "k7/python-inputs.json")["x1"]
    cargo_key = "BREENIX_K7_CARGO_SOURCE"
    cargo = path_input(cargo_key, cache_input("x1-cargo/cargo"))
    required(cargo / ".git")
    commit = output("git", "-C", cargo, "rev-parse", "--verify", "HEAD")
    expected = {read_json(RECORDS / "k7" / f"{arch}.json")["cargo_commit"] for arch in ARCHES}
    if expected != {commit}:
        raise ValueError(f"{cargo}: Cargo checkout at {commit} differs from the pinned commit(s) "
                         f"{', '.join(sorted(expected))}")
    k6 = load_stage("k6")
    for arch in ARCHES:
        suffix = arch.upper()
        base = STAGES / f"x1-{arch}"
        cache = cache_input(base.name)
        target = f"{arch}-breenix-hosted"
        messages_key = f"BREENIX_X1_CARGO_MESSAGES_{suffix}"
        messages = pinned(path_input(messages_key, cache / "cargo.jsonl"), pins[arch]["cargo_messages"])
        build_key = f"BREENIX_X1_BUILD_{suffix}"
        build = path_input(build_key, cache / target)
        sysroot_key = f"BREENIX_X1_SYSROOT_{suffix}"
        fixture = k6["BREENIX_K6_FIXTURE" if arch == "x86_64" else "BREENIX_K6_AARCH64_FIXTURE"]
        sysroot = path_input(sysroot_key, Path(fixture) / "sysroot")
        for relative, sha256 in pins[arch]["zlib_rs"].items():
            pinned(build / relative, sha256)
        env[messages_key] = retain(messages, base / "cargo.jsonl")
        env[build_key] = retain(build, base / target)
        env[sysroot_key] = retain(sysroot, base / "sysroot")
    destination = STAGES / "x1-cargo"
    env[cargo_key] = retain(cargo, destination / "cargo")
    home_key = "BREENIX_K7_CARGO_HOME"
    env[home_key] = retain(path_input(home_key, cache_input("x1-cargo/cargo-home")),
                           destination / "cargo-home")
    kd = STAGES / "x1-kd"
    userspace("x86_64", "--kd-libc", BREENIX_KD_BUILD_DIR=kd)
    env["BREENIX_X1_LIBC_X86_64"] = kd / "libc.so"
    return env


def rebuilt_files(rebuild):
    first, second = rebuild["builds_sha256"].values()
    driver = rebuild["driver"]
    expected = {"bin/rustc", "lib/libc.so", f"lib/{driver}",
                "maps/rustc.map", f"maps/{driver}.map"}
    if first != second or set(first) != expected:
        raise ValueError("the two rebuild receipts must agree on all five files")
    return first


def x2_files(arch):
    historical = "x2.json" if arch == "x86_64" else "x2-aarch64.json"
    record = read_json(RECORDS / historical)
    rebuild = read_json(RECORDS / f"x2-{arch}-rebuild.json")
    files = rebuilt_files(rebuild)
    if files["lib/libc.so"] != record["artifacts"]["libc"]["sha256"]:
        raise ValueError("the X2 rebuild must retain the pinned libc")
    return files


def x2_key(arch):
    return "BREENIX_X2_STAGE" if arch == "x86_64" else "BREENIX_X2_AARCH64_STAGE"


def stage_x2(arch):
    key = x2_key(arch)
    destination = STAGES / f"x2-{arch}"
    stage = path_input(key, cache_input(destination.name))
    for relative, sha256 in x2_files(arch).items():
        pinned(stage / relative, sha256)
    return {key: retain(stage, destination)}


def stage_e6(build_dir):
    snapshot = Path(output(ROOT / "scripts/rust-fork.sh", "e6-library")).parent
    sysroots = build_dir / "e6"
    runtimes = build_dir / "e6-runtime"
    for arch in ARCHES:
        sysroot, runtime = sysroots / arch, runtimes / arch
        for destination, script, args in (
            (sysroot, "stage-e6-sysroot.py", ("--arch", arch)),
            (runtime, "stage-e6-runtime.py", ("--sysroot", sysroot)),
        ):
            if not destination.is_dir():
                run(sys.executable, ROOT / "scripts" / script, *args,
                    "--fork-snapshot", snapshot, "--output", destination)
    return {"BREENIX_E6_SYSROOT": sysroots, "BREENIX_E6_RUNTIME": runtimes}


def stage_bundles(build_dir, llvm_tools, build_libc):
    clang, lld = llvm_tools()
    env = {}
    for key, tool in (("BREENIX_TOOLCHAIN_CLANG", clang), ("BREENIX_TOOLCHAIN_LLD", lld)):
        env[key] = tool
        env[f"{key}_SHA256"] = digest(tool)
    library = Path(output(ROOT / "scripts/rust-fork.sh", "e6-library"))
    record = read_json(library.parent / ".rust-fork-snapshot.json")
    metadata = record["commit"] + "-" + record["overlay"][:16]
    programs = ROOT / "userspace/programs"
    for arch in ARCHES:
        target = f"{arch}-breenix"
        c_target = f"{target}-c" if arch == "x86_64" else target
        build_env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS="-Dwarnings")
        archive = build_libc(target, build_env)
        c_archive = archive if target == c_target else build_libc(c_target, build_env)
        flags = ("-L", f"native={archive.parent}", "-C", f"link-arg=-T{programs / 'linker.ld'}",
                 "-C", "link-arg=--allow-multiple-definition", "-C", "default-linker-libraries=no",
                 "-C", f"metadata=breenix_std_{metadata}", "-Dwarnings")
        run("cargo", "build", "--release", "--target", ROOT / f"{target}.json",
            "--bin", "suite-toolchain", cwd=programs, __CARGO_TESTS_ONLY_SRC_ROOT=library,
            CARGO_ENCODED_RUSTFLAGS="\x1f".join(flags))
        bins = programs / "aarch64" if arch == "aarch64" else programs
        bins.mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=bins) as directory:
            draft = Path(directory) / "suite-toolchain.elf"
            shutil.copy2(TARGET / target / "release/suite-toolchain", draft)
            draft.replace(bins / draft.name)
        run(ROOT / "userspace/libc-suite/build.sh", "--arch", arch)
        bundle = build_dir / f"toolchain-{arch}"
        if not bundle.is_dir():
            run(ROOT / "scripts/build-toolchain.sh", "--arch", arch,
                "--output", bundle, "--libc", c_archive, **env)
        if read_json(bundle / "build.json")["commit"] != build_dir.name:
            raise ValueError(f"{bundle}: bundle was built from a different commit")
        env["TOOLCHAIN_X86_BUNDLE" if arch == "x86_64" else "TOOLCHAIN_ARM_BUNDLE"] = bundle
    return env


def stage_link_probes():
    kd = STAGES / "link-probe-kd"
    userspace("x86_64", "--kd-libc", BREENIX_KD_BUILD_DIR=kd)
    for arch in ARCHES:
        userspace(arch, "--hosted-bin", "hosted_link_probe", "--features", "hosted-link-probe")
    return {"BREENIX_KD_BUILD_DIR": required(kd / "libc-pic.a").parent,
            "BREENIX_HOST_CHECK_LINK_PROBES": "1"}


def stage_busybox(build_libc):
    arch = "aarch64"
    build_libc(f"{arch}-breenix", dict(os.environ, CARGO_ENCODED_RUSTFLAGS="-Dwarnings"))
    run(ROOT / "scripts/build-libc-busybox.sh", "--arch", arch)
    required(ROOT / "userspace/programs" / arch / "libc-busybox.elf")
    return {}


def stage_selfhost(build_dir):
    from host_fixtures import stage_selfhost_fixture

    k6 = load_stage("k6")
    fixtures = {}
    for arch, key in (("x86_64", "BREENIX_K6_FIXTURE"), ("aarch64", "BREENIX_K6_AARCH64_FIXTURE")):
        fixture = stage_selfhost_fixture(arch, RECORDS / "selfhost" / f"{arch}-mac.json", k6[key],
                                         build_dir / "selfhost-fixtures" / arch)
        fixtures[f"BREENIX_SELFHOST_FIXTURE_{arch.upper()}"] = fixture
    arch = "x86_64"
    work = build_dir / "selfhost"
    if retained := os.environ.get("BREENIX_SELFHOST_WORK"):
        retain(Path(retained), work)
    elif not work.exists():
        with tempfile.TemporaryDirectory(dir=build_dir) as directory:
            draft = Path(directory) / "selfhost"
            draft.mkdir()
            runner = Path(directory) / "selfhost-mac"
            run("rustc", "--edition=2021", "-Dwarnings",
                ROOT / "scripts/rust-host/selfhost-mac.rs", "-o", runner)
            run(runner, arch, ROOT, fixtures["BREENIX_SELFHOST_FIXTURE_X86_64"], draft,
                BREENIX_MAC_RUSTC=load_stage("k5-compilers")["BREENIX_K5_MAC_RUSTC_X86_64"],
                BREENIX_MAC_CARGO=load_stage("k7-twins")["BREENIX_K7_MAC_CARGO_X86_64"])
            draft.replace(work)
    receipt = RECORDS / "selfhost" / f"{arch}-mac.json"
    return {"BREENIX_SELFHOST_RECEIPT": receipt, "BREENIX_SELFHOST_WORK": work,
            "BREENIX_SELFHOST_ARCH": arch,
            "BREENIX_SELFHOST_OUTPUTS": " ".join(read_json(receipt)["outputs"]), **fixtures}


def head():
    return output("git", "rev-parse", "HEAD")


def load_stage(name):
    manifest = STAGES / f"{name}.json"
    try:
        record = read_json(manifest)
    except FileNotFoundError:
        raise ValueError(f"missing {name} inputs. Run {SETUP}") from None
    if record.get("head") != head():
        raise ValueError(f"{name} inputs were staged for another commit. Run {SETUP}")
    return record["env"]


def publish_stage(name, action, commit):
    manifest = STAGES / f"{name}.json"
    manifest.unlink(missing_ok=True)
    env = action()
    with tempfile.NamedTemporaryFile(mode="w", dir=STAGES, delete=False) as output_file:
        json.dump({"head": commit, "env": {key: str(value) for key, value in env.items()}}, output_file)
    Path(output_file.name).replace(manifest)


def stage_all(assemble_k7, llvm_tools, build_libc, stages=()):
    from host_fixtures import stage_interop, stage_linker_parity, stage_reference_clang

    commit = head()
    build_dir = STAGES / "builds" / commit
    build_dir.mkdir(parents=True, exist_ok=True)
    os.environ.update(CARGO_BUILD_JOBS="8", RUST_TEST_THREADS="8", RAYON_NUM_THREADS="8",
                      CMAKE_BUILD_PARALLEL_LEVEL="8", MAKEFLAGS="-j8")
    actions = {
        "python": stage_python,
        "pinned-build-inputs": stage_pinned_build_inputs,
        "fork": stage_fork, "k6": stage_k6, "k5-compilers": stage_k5_compilers,
        "k5": stage_k5, "kd": stage_kd,
        "cxx": stage_cxx, "llvm": stage_llvm, "images": stage_images,
        "k7": lambda: stage_k7(assemble_k7), "k7-twins": stage_k7_twins,
        "x1": stage_x1, "x2-x86_64": lambda: stage_x2("x86_64"),
        "x2-aarch64": lambda: stage_x2("aarch64"),
        "e6": lambda: stage_e6(build_dir),
        "bundles": lambda: stage_bundles(build_dir, llvm_tools, build_libc),
        "busybox": lambda: stage_busybox(build_libc),
        "link-probes": stage_link_probes,
        "selfhost": lambda: stage_selfhost(build_dir),
        "reference-clang": stage_reference_clang,
        "rust-interop": lambda: stage_interop(build_dir),
        "linker-parity": lambda: stage_linker_parity(build_dir, load_stage("reference-clang"), load_stage("k6")),
    }
    if unknown := set(stages) - actions.keys():
        raise ValueError(f"unknown stages: {', '.join(sorted(unknown))}")
    if stages:
        actions = {name: actions[name] for name in stages}
    failures = 0
    for name, action in actions.items():
        print(f"Staging {name}", flush=True)
        try:
            publish_stage(name, action, commit)
            if name in ("x2-x86_64", "x2-aarch64"):
                verify_stage(name)
        except (OSError, ValueError, subprocess.CalledProcessError) as error:
            print(f"{name}: {error}", file=sys.stderr, flush=True)
            failures += 1
    print(f"Staging finished with {failures} failed stages out of {len(actions)}", flush=True)
    return int(bool(failures))


def verify_stage(name):
    env = load_stage(name)
    if name == "python":
        try:
            run(STAGES / "python/bin/python3", "-c", "import elftools, PIL, pytest, unicorn")
        except (OSError, subprocess.CalledProcessError) as error:
            raise ValueError(f"Python dependencies are missing. Run {SETUP}") from error
    elif name == "fork":
        try:
            run("bash", ROOT / "scripts/rust-fork.sh", "verify")
        except subprocess.CalledProcessError as error:
            raise ValueError(f"Rust fork verification failed. Run {SETUP}") from error
    elif name in ("x2-x86_64", "x2-aarch64"):
        arch = name.removeprefix("x2-")
        stage = Path(env[x2_key(arch)])
        for relative in x2_files(arch):
            path = stage / relative
            if not path.is_file():
                raise ValueError(f"missing {path}. Run {SETUP}")


def check(script, stage_names, *, mode=""):
    env = dict(os.environ)
    staging_failed = False
    for name in stage_names:
        try:
            env.update(load_stage(name))
        except ValueError as error:
            if script != "tests/rustc_port_test.py":
                raise
            print(error, file=sys.stderr, flush=True)
            staging_failed = True
    prefix = [sys.executable]
    if mode == "--unittest":
        prefix += ["-m", "unittest"]
    if mode == "--driver":
        prefix.append(str(ROOT / "toolchain/tests/host-check.py"))
    result = subprocess.call([*prefix, script], cwd=ROOT, env=env)
    return 1 if result == 77 else result or int(staging_failed)
