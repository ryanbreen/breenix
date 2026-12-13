"""Build and retain the inputs for the host compiler and linker fixtures."""

from contextlib import contextmanager
import fcntl
import hashlib
import importlib
import json
import os
from pathlib import Path
import platform
import shutil
import sys
import tarfile
import tempfile
import tomllib

from port_inputs import CACHE, PINNED_INPUTS, ROOT, digest, output, pinned, read_json, retain, run

BASELINE_LINKER = "f06b3116d3795814e73bc25ceb639d1ecb32aa7d"
CLANG_OPTIONS = (
    "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_CXX_FLAGS_RELEASE=-O1 -DNDEBUG",
    "-DCMAKE_C_FLAGS_RELEASE=-O1 -DNDEBUG", "-DLLVM_ENABLE_PROJECTS=clang",
    "-DLLVM_TARGETS_TO_BUILD=AArch64;X86", "-DLLVM_INCLUDE_TESTS=OFF",
    "-DCLANG_INCLUDE_TESTS=OFF", "-DLLVM_INCLUDE_BENCHMARKS=OFF",
    "-DLLVM_INCLUDE_EXAMPLES=OFF", "-DLLVM_ENABLE_ZSTD=OFF",
)


def store_file(source, sha256):
    """Publish a real copy under its digest, keeping the staged file's name."""
    destination = PINNED_INPUTS / sha256
    if destination.is_symlink():
        raise ValueError(f"{destination}: expected a file in the input store")
    if not destination.is_file():
        PINNED_INPUTS.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=PINNED_INPUTS) as directory:
            draft = Path(directory) / sha256
            shutil.copy2(source, draft)
            pinned(draft, sha256).replace(destination)
    return pinned(destination, sha256)


@contextmanager
def build_lock(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield


def stage_reference_clang():
    fork = ROOT / "rust-fork"
    project = fork / "src/llvm-project"
    rust_pin = tomllib.loads((ROOT / "rust-fork.toml").read_text())["commit"]
    llvm_pin = output("git", "-C", fork, "ls-tree", rust_pin, "src/llvm-project").split()[2]
    if output("git", "-C", project, "rev-parse", "HEAD") != llvm_pin:
        raise ValueError("reference Clang source differs from the pinned LLVM checkout")
    if output("git", "-C", project, "status", "--porcelain"):
        raise ValueError("reference Clang requires a clean LLVM checkout")
    recipe = [llvm_pin, platform.system(), platform.machine(), *CLANG_OPTIONS]
    key = hashlib.sha256(json.dumps(recipe).encode()).hexdigest()
    cache = PINNED_INPUTS / "host-reference-clang" / key
    with build_lock(cache.with_suffix(".lock")):
        if not cache.is_dir():
            with tempfile.TemporaryDirectory(dir=cache.parent) as directory:
                scratch = Path(directory)
                build = scratch / "build"
                run("cmake", "-S", project / "llvm", "-B", build, "-G", "Ninja", *CLANG_OPTIONS)
                run("cmake", "--build", build, "--parallel", "8", "--target", "clang", "clang-resource-headers")
                install = scratch / "install"
                (install / "bin").mkdir(parents=True)
                clang = install / "bin/clang"
                shutil.copy2(build / "bin/clang", clang)
                shutil.copytree(build / "lib/clang", install / "lib/clang")
                (install / "receipt.json").write_text(json.dumps({"recipe": recipe, "sha256": digest(clang)}))
                install.replace(cache)
        receipt = read_json(cache / "receipt.json")
        if receipt["recipe"] != recipe:
            raise ValueError("reference Clang receipt differs from its build recipe")
        clang = pinned(cache / "bin/clang", receipt["sha256"])
    return {"BREENIX_TOOLCHAIN_CLANG": clang, "BREENIX_TOOLCHAIN_CLANG_SHA256": receipt["sha256"]}


def stage_interop(build_dir):
    target = ROOT / "x86_64-breenix-c.json"
    manifest = ROOT / "toolchain/corpus/interop/rust/Cargo.toml"
    with tempfile.TemporaryDirectory(dir=build_dir) as directory:
        target_dir = Path(directory)
        run("cargo", "rustc", "--release", "--manifest-path", manifest,
            "--target", target, "--target-dir", target_dir, "-Z", "build-std=core", "--",
            "--emit=obj", CARGO_ENCODED_RUSTFLAGS=f"-Dwarnings\x1f--remap-path-prefix={ROOT}=/breenix-src")
        obj, = (target_dir / target.stem / "release/deps").glob("interop-*.o")
        probe = retain(store_file(obj, digest(obj)), build_dir / "rust-interop.o")
    return {"BREENIX_TOOLCHAIN_INTEROP_RUST": probe}


def stage_busybox_reference(llvm_bin):
    clang = pinned(Path(os.environ["BREENIX_TOOLCHAIN_CLANG"]), os.environ["BREENIX_TOOLCHAIN_CLANG_SHA256"])
    tools = ROOT / "target/libc-busybox-reference/tools"
    retain(clang, tools / "clang")
    for name in ("ar", "nm", "strip", "objcopy", "objdump"):
        entry = f"llvm-{name}"
        retain(llvm_bin / entry, tools / entry)
    sdk = output("xcrun", "--sdk", "macosx", "--show-sdk-path")
    run(ROOT / "scripts/build-libc-busybox.sh", "--arch", "x86_64", "--workload-reference",
        BREENIX_CC_CLANG=tools / "clang", SDKROOT=sdk)


def retain_k6(arch, fixture, destination):
    sys.path.insert(0, str(ROOT / "scripts/rust-host"))
    checker = importlib.import_module("check-k6-fixture")
    pins, links = checker.fixture_records(arch)
    stored = {name: store_file(fixture / name, sha256) for name, sha256 in pins.items()}
    if fixture.is_dir():
        # The caller verifies the retained layout against the K6 receipt.
        return fixture
    destination.parent.mkdir(parents=True, exist_ok=True)
    if not destination.is_dir():
        with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
            draft = Path(directory) / "fixture"
            for name, source in stored.items():
                path = draft / name
                path.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(source, path)
            for name, link in links.items():
                (draft / "links" / name / "argv.json").write_text(json.dumps(link["argv"]))
            draft.replace(destination)
    return destination


def stage_selfhost_fixture(arch, receipt, k6, destination):
    """The Mac receipt uses E6 tool inputs and K6 hosted inputs in one sysroot."""
    captures = Path.home() / "Library/Caches/breenix-devbox/toolchain-e6/toolchain"
    roots = [Path(k6), CACHE / "e6" / arch, *sorted(captures.glob(f"{arch}-*"))]
    if configured := os.environ.get(f"BREENIX_SELFHOST_INPUTS_{arch.upper()}"):
        roots.insert(0, Path(configured))
    destination.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=destination.parent) as directory:
        draft = destination if destination.is_dir() else Path(directory) / "fixture"
        for relative, record in read_json(receipt)["inputs"].items():
            if not relative.startswith(("sysroot/", "targets/", "lib/")):
                continue
            sha256 = record["sha256"]
            candidates = [root / relative for root in roots]
            if relative.startswith("lib/tools/"):
                candidates.extend(root / "lib" / Path(relative).name for root in roots)
            if relative.startswith("targets/"):
                candidates.append(ROOT / Path(relative).name)
            stored = PINNED_INPUTS / sha256
            path = draft / relative
            if not path.is_file():
                source = stored if stored.is_file() else next(
                    (path for path in candidates if path.is_file() and digest(path) == sha256), None)
                if source is None:
                    raise FileNotFoundError(f"missing Mac self-host input for {arch}: {relative} ({sha256})")
                path.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(store_file(source, sha256), path)
            else:
                pinned(path, sha256)
            if path.stat().st_size != record["size"]:
                raise ValueError(f"{relative}: byte count differs from the Mac self-host receipt")
        if draft != destination:
            draft.replace(destination)
    return destination


def stage_linker_parity(build_dir, reference_env, k6):
    sys.path.insert(0, str(ROOT / "scripts"))
    tools = importlib.import_module("toolchain-build-tools")
    corpus = ROOT / "toolchain/corpus"
    fixture = build_dir / "linker-parity"
    if not fixture.is_dir():
        with tempfile.TemporaryDirectory(dir=build_dir) as directory:
            scratch = Path(directory)
            source = scratch / "baseline-source"
            source.mkdir()
            archive = scratch / "baseline.tar"
            run("git", "archive", "--output", archive, BASELINE_LINKER, "toolchain")
            with tarfile.open(archive) as tar:
                tar.extractall(source, filter="data")
            staged = scratch / "fixture"
            run("cargo", "build", "--offline", "--locked", "--release", "-p", "bld", "-p", "bar",
                "--target-dir", staged / "baseline", cwd=source / "toolchain",
                CARGO_ENCODED_RUSTFLAGS=f"-Dwarnings\x1f--remap-path-prefix={source}=/breenix-src")
            clang, _ = tools.reference.pinned_tool(Path(reference_env["BREENIX_TOOLCHAIN_CLANG"]),
                                                  reference_env["BREENIX_TOOLCHAIN_CLANG_SHA256"], scratch)
            for arch, key in (("x86_64", "BREENIX_K6_FIXTURE"), ("aarch64", "BREENIX_K6_AARCH64_FIXTURE")):
                dest = staged / arch
                objects = dest / "objs"
                objects.mkdir(parents=True)
                sources = [corpus / f"{name}.c" for name in (corpus / "cases").read_text().splitlines()]
                for name in tools.LINKER_SOURCES:
                    category = "linker-aarch64" if arch == "aarch64" and name.endswith(".s") else "linker"
                    sources.append(corpus / category / name)
                for source in sources:
                    obj = objects / (source.stem + ".o")
                    if source.suffix == ".c":
                        compiled, _, _ = tools.reference.compile_c(arch, clang, source, (source.parent,), scratch)
                        compiled.rename(obj)
                    else:
                        tools.reference.run([*clang, "--no-default-config", f"--target={arch}-unknown-none-elf",
                                             "-Werror", "-x", "assembler", "-c", source, "-o", obj], scratch)
                retain(Path(k6[key]) / "lib/tools/libc.a", dest / "libc.a")
                for obj in objects.iterdir():
                    stored = store_file(obj, digest(obj))
                    retain(stored, obj)
            for name in ("bld", "bar"):
                tool = staged / "baseline/release" / name
                retain(store_file(tool, digest(tool)), tool)
            staged.replace(fixture)
    return {"BREENIX_BLD_PARITY_ROOT": fixture}
