"""Stage the retained and source-built inputs consumed by the port host checks."""

import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[2]
TARGET = ROOT / "userspace/programs/target"
RECORDS = ROOT / "toolchain/rust-host"
STAGES = ROOT / "target/host-checks/toolchain-port"
CACHE = Path.home() / "Library/Caches/breenix-e25"
INSTALLED = Path.home() / ".local/share/breenix/toolchain"
MAC = "aarch64-apple-darwin"
ARCHES = ("x86_64", "aarch64")


def read_json(path):
    return json.loads(path.read_text())


def pinned(path, sha256):
    with path.open("rb") as stream:
        if hashlib.file_digest(stream, "sha256").hexdigest() != sha256:
            raise ValueError(f"{path}: SHA-256 differs from the committed port record")
    return path


def required(path):
    if not path.exists():
        raise FileNotFoundError(f"missing port input: {path}")
    return path


def path_input(key, default):
    return Path(os.environ.get(key, default)).expanduser().resolve()


def run(*argv, cwd=ROOT, **env):
    subprocess.run(argv, cwd=cwd, env=dict(os.environ, **{k: str(v) for k, v in env.items()}),
                   check=True)


def userspace(arch, *options, **env):
    run(ROOT / "userspace/programs/build.sh", "--arch", arch, *options, **env)


def stage_fork():
    run("bash", ROOT / "scripts/rust-fork.sh", "sync", "--with-llvm")
    return {}


def stage_k6():
    env = {}
    for arch, suffix, name in (("x86_64", "fixture", "BREENIX_K6_FIXTURE"),
                               ("aarch64", "aarch64", "BREENIX_K6_AARCH64_FIXTURE")):
        fixture = path_input(name, CACHE / "k6" / suffix)
        run(sys.executable, ROOT / "scripts/rust-host/check-k6-fixture.py", "--arch", arch,
            **{name: fixture})
        env[name] = fixture
    return env


def stage_k5():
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
            f"BREENIX_K5_HOSTED_{suffix}": hosted / "hosted",
            f"BREENIX_K5_SYSROOT_{suffix}": Path(load_stage("k6")[k6]) / "sysroot",
            f"BREENIX_K5_LINK_LIBC_{suffix}": path_input(
                f"BREENIX_K5_LINK_LIBC_{suffix}",
                hosted / ("shared-libc" if arch == "aarch64" else "hosted/lib") / "libc.so"),
        })
        if arch == "aarch64":
            env["BREENIX_ARM_K5_TWIN"] = cache
        else:
            env["BREENIX_RUSTC_PORT_BUILDS"] = hosted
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
    k5 = load_stage("k5")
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
    for candidate in candidates:
        if all((candidate / arch / "record.json").is_file() for arch in ARCHES):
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
        userspace(arch, "--cxx-runtime", BREENIX_CXX_RUNTIME_BUILDS=builds)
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
        assemble(draft)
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
    for arch in ARCHES:
        suffix = arch.upper()
        record = read_json(RECORDS / "k7" / f"{arch}.json")
        for name, kind in (("CARGO", "bin/cargo"), ("STDLIB", "lib/rustlib")):
            key = f"BREENIX_K7_MAC_{name}_{suffix}"
            value = path_input(key, INSTALLED / f"k7-{arch}/mac" / kind)
            env[key] = pinned(value, record["mac_cargo_sha256"]) if name == "CARGO" else required(value)
    run("cargo", "build", "--locked", "--release", "-p", "bld", cwd=ROOT / "toolchain")
    return env


def stage_x1():
    env = {}
    for arch in ARCHES:
        suffix = arch.upper()
        base = INSTALLED / f"x1-{arch}"
        for key, name in ((f"BREENIX_X1_CARGO_MESSAGES_{suffix}", "cargo.jsonl"),
                          (f"BREENIX_X1_SYSROOT_{suffix}", "sysroot"),
                          (f"BREENIX_X1_BUILD_{suffix}", f"{arch}-breenix-hosted")):
            env[key] = required(path_input(key, base / name))
    for key, name in (("BREENIX_K7_CARGO_SOURCE", "cargo"), ("BREENIX_K7_CARGO_HOME", "cargo-home")):
        env[key] = required(path_input(key, CACHE / "k7" / name))
    kd = STAGES / "x1-kd"
    userspace("x86_64", "--kd-libc", BREENIX_KD_BUILD_DIR=kd)
    env["BREENIX_X1_LIBC_X86_64"] = kd / "libc.so"
    return env


def stage_x2(arch):
    key = "BREENIX_X2_STAGE" if arch == "x86_64" else "BREENIX_X2_AARCH64_STAGE"
    stage = path_input(key, INSTALLED / f"x2-{arch}/stage")
    suffix = "" if arch == "x86_64" else "-aarch64"
    record = read_json(RECORDS / f"x2{suffix}.json")
    for name, info in record["artifacts"].items():
        pinned(stage / ("bin" if name == "rustc" else "lib") / info["name"], info["sha256"])
    for name, digest in record.get("link_maps_sha256", {}).items():
        path = stage / "maps" / f"{name}.map"
        if path.is_file():
            pinned(path, digest)
    return {key: stage}


def load_stage(name):
    return read_json(STAGES / f"{name}.json")


def stage(name, assemble_k7):
    STAGES.mkdir(parents=True, exist_ok=True)
    manifest = STAGES / f"{name}.json"
    manifest.unlink(missing_ok=True)
    actions = {
        "fork": stage_fork, "k6": stage_k6, "k5": stage_k5, "kd": stage_kd,
        "images": stage_images, "cxx": stage_cxx, "llvm": stage_llvm,
        "k7": lambda: stage_k7(assemble_k7), "k7-twins": stage_k7_twins,
        "x1": stage_x1, "x2-x86_64": lambda: stage_x2("x86_64"),
        "x2-aarch64": lambda: stage_x2("aarch64"),
    }
    env = actions[name]()
    with tempfile.NamedTemporaryFile(mode="w", dir=STAGES, delete=False) as output:
        json.dump({key: str(value) for key, value in env.items()}, output)
    Path(output.name).replace(manifest)


def check(script, stage_names, *, unittest=False):
    env = dict(os.environ)
    missing = []
    for name in stage_names:
        try:
            env.update(load_stage(name))
        except FileNotFoundError:
            missing.append(name)
    if missing:
        print(f"{script}: staging did not complete for {', '.join(missing)}",
              file=sys.stderr, flush=True)
    prefix = [sys.executable]
    if unittest:
        prefix += ["-m", "unittest"]
    result = subprocess.call([*prefix, script], cwd=ROOT, env=env)
    return result or int(bool(missing))
