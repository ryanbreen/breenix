"""Build and retain the inputs for the host compiler and linker fixtures.

The reference Clang, rust-interop.o and the linker parity corpus are pinned by
SHA-256 in toolchain/rust-host/host-fixtures.json. Staging fails on any other
digest and names the command that re-pins it.
"""

from contextlib import contextmanager
import fcntl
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

from port_inputs import (CACHE, RECORDS, ROOT, STAGES, archive_tree, digest, extract_input,
                         host_fixture_record, output, pinned, read_json, repin_command, require_pin,
                         retain, run, store_input, store_tree)

BASELINE_LINKER = "f06b3116d3795814e73bc25ceb639d1ecb32aa7d"
CLANG_OPTIONS = (
    "-DCMAKE_BUILD_TYPE=Release", "-DCMAKE_CXX_FLAGS_RELEASE=-O1 -DNDEBUG",
    "-DCMAKE_C_FLAGS_RELEASE=-O1 -DNDEBUG", "-DLLVM_ENABLE_PROJECTS=clang",
    "-DLLVM_TARGETS_TO_BUILD=AArch64;X86", "-DLLVM_INCLUDE_TESTS=OFF",
    "-DCLANG_INCLUDE_TESTS=OFF", "-DLLVM_INCLUDE_BENCHMARKS=OFF",
    "-DLLVM_INCLUDE_EXAMPLES=OFF", "-DLLVM_ENABLE_ZSTD=OFF",
    "-DCMAKE_OSX_DEPLOYMENT_TARGET=14.0",
)


@contextmanager
def build_lock(path):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("a") as lock:
        fcntl.flock(lock, fcntl.LOCK_EX)
        yield


def first_line(*argv):
    return output(*argv).splitlines()[0]


def staged_tree(sha256):
    return extract_input(sha256, STAGES / "inputs" / sha256)


def pin_tree(name, tree):
    """Archive a built tree, require the committed pin, and store the archive."""
    with tempfile.TemporaryDirectory(dir=tree.parent) as directory:
        archive = Path(directory) / "tree.tar"
        archive_tree(tree, archive)
        sha256 = require_pin(name, "archive_sha256", digest(archive))
        store_input(sha256, archive)
    return sha256


def write_pin(name, value):
    record = host_fixture_record()
    record[name] = value
    path = RECORDS / "host-fixtures.json"
    with tempfile.NamedTemporaryFile(mode="w", dir=path.parent, delete=False) as draft:
        draft.write(json.dumps(record, indent=2) + "\n")
    Path(draft.name).replace(path)
    print(f"{name}: pinned {json.dumps(value)}", flush=True)


def clang_recipe():
    """Everything that can change the reference Clang's bytes, without host paths."""
    fork = ROOT / "rust-fork"
    project = fork / "src/llvm-project"
    rust_pin = tomllib.loads((ROOT / "rust-fork.toml").read_text())["commit"]
    llvm_pin = output("git", "-C", fork, "ls-tree", rust_pin, "src/llvm-project").split()[2]
    if output("git", "-C", project, "rev-parse", "HEAD") != llvm_pin:
        raise ValueError("reference Clang source differs from the pinned LLVM checkout")
    if output("git", "-C", project, "status", "--porcelain"):
        raise ValueError("reference Clang requires a clean LLVM checkout")
    if platform.system() != "Darwin":
        raise ValueError("the reference Clang recipe records the macOS host compiler and SDK")
    host = {}
    for name in ("clang", "clang++"):
        # Keep the driver name: clang++ links the C++ runtime that clang omits.
        path = Path(output("xcrun", "--find", name))
        host[name] = (path, {"version": first_line(path, "--version"), "sha256": digest(path.resolve())})
    recipe = {
        "llvm": llvm_pin, "system": platform.system(), "machine": platform.machine(),
        "options": list(CLANG_OPTIONS),
        "cc": host["clang"][1], "cxx": host["clang++"][1],
        "sdk": {"version": output("xcrun", "--sdk", "macosx", "--show-sdk-version"),
                "build": output("xcrun", "--sdk", "macosx", "--show-sdk-build-version")},
        "cmake": first_line("cmake", "--version"), "ninja": first_line("ninja", "--version"),
    }
    return recipe, project, host["clang"][0], host["clang++"][0]


@contextmanager
def built_reference_clang():
    """Build Clang at fixed paths with source paths mapped out of the binary."""
    _, project, cc, cxx = clang_recipe()
    root = CACHE / "reference-clang-build"
    with build_lock(root.with_suffix(".lock")):
        shutil.rmtree(root, ignore_errors=True)
        build, install = root / "build", root / "install"
        prefix_maps = f"-ffile-prefix-map={project}=/llvm-project -ffile-prefix-map={build}=/llvm-build"
        sdk = output("xcrun", "--sdk", "macosx", "--show-sdk-path")
        try:
            run("cmake", "-S", project / "llvm", "-B", build, "-G", "Ninja", *CLANG_OPTIONS,
                f"-DCMAKE_C_COMPILER={cc}", f"-DCMAKE_CXX_COMPILER={cxx}", f"-DCMAKE_OSX_SYSROOT={sdk}",
                f"-DCMAKE_C_FLAGS={prefix_maps}", f"-DCMAKE_CXX_FLAGS={prefix_maps}")
            run("cmake", "--build", build, "--parallel", "8", "--target", "clang", "clang-resource-headers")
            (install / "bin").mkdir(parents=True)
            shutil.copy2(build / "bin/clang", install / "bin/clang")
            shutil.copytree(build / "lib/clang", install / "lib/clang")
            yield install
        finally:
            shutil.rmtree(root, ignore_errors=True)


def stage_reference_clang():
    record = host_fixture_record()["reference-clang"]
    archive = record["archive_sha256"]
    try:
        store_input(archive)
    except FileNotFoundError:
        recipe = clang_recipe()[0]
        if changed := sorted(key for key in recipe.keys() | record["recipe"].keys()
                             if recipe.get(key) != record["recipe"].get(key)):
            raise ValueError(
                f"the input store has no reference Clang archive {archive}, and this host's "
                f"build recipe differs from the pinned one in {', '.join(changed)}. "
                f"Re-pin with: {repin_command('reference-clang')}")
        with built_reference_clang() as install:
            pin_tree("reference-clang", install)
    clang = pinned(staged_tree(archive) / "bin/clang", record["clang_sha256"])
    return {"BREENIX_TOOLCHAIN_CLANG": clang, "BREENIX_TOOLCHAIN_CLANG_SHA256": record["clang_sha256"]}


def repin_reference_clang():
    recipe = clang_recipe()[0]
    with built_reference_clang() as install:
        clang = digest(install / "bin/clang")
        archive = store_tree(install)
    return {"recipe": recipe, "archive_sha256": archive, "clang_sha256": clang}


@contextmanager
def built_interop(build_dir):
    target = ROOT / "x86_64-breenix-c.json"
    manifest = ROOT / "toolchain/corpus/interop/rust/Cargo.toml"
    build_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=build_dir) as directory:
        target_dir = Path(directory)
        run("cargo", "rustc", "--release", "--manifest-path", manifest,
            "--target", target, "--target-dir", target_dir, "-Z", "build-std=core", "--",
            "--emit=obj", CARGO_ENCODED_RUSTFLAGS=f"-Dwarnings\x1f--remap-path-prefix={ROOT}=/breenix-src")
        obj, = (target_dir / target.stem / "release/deps").glob("interop-*.o")
        yield obj


def stage_interop(build_dir):
    with built_interop(build_dir) as obj:
        sha256 = require_pin("rust-interop", "sha256", digest(obj))
        probe = retain(store_input(sha256, obj), build_dir / "rust-interop.o")
    return {"BREENIX_TOOLCHAIN_INTEROP_RUST": probe}


def repin_interop(build_dir):
    with built_interop(build_dir) as obj:
        sha256 = digest(obj)
        store_input(sha256, obj)
    return {"sha256": sha256}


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
    stored = {name: store_input(sha256, fixture / name) for name, sha256 in pins.items()}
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
            path = draft / relative
            if not path.is_file():
                try:
                    stored = store_input(sha256)
                except FileNotFoundError:
                    source = next((path for path in candidates if path.is_file() and digest(path) == sha256), None)
                    if source is None:
                        raise FileNotFoundError(
                            f"missing Mac self-host input for {arch}: {relative} ({sha256})") from None
                    stored = store_input(sha256, source)
                path.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(stored, path)
            else:
                pinned(path, sha256)
            if path.stat().st_size != record["size"]:
                raise ValueError(f"{relative}: byte count differs from the Mac self-host receipt")
        if draft != destination:
            draft.replace(destination)
    return destination


@contextmanager
def built_linker_parity(build_dir, reference_env, k6):
    """Build the f06b3116 linker and the corpus objects it links, as real files."""
    sys.path.insert(0, str(ROOT / "scripts"))
    tools = importlib.import_module("toolchain-build-tools")
    corpus = ROOT / "toolchain/corpus"
    build_dir.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=build_dir) as directory:
        scratch = Path(directory)
        source = scratch / "baseline-source"
        source.mkdir()
        archive = scratch / "baseline.tar"
        run("git", "archive", "--output", archive, BASELINE_LINKER, "toolchain")
        with tarfile.open(archive) as tar:
            tar.extractall(source, filter="data")
        tree = scratch / "fixture"
        run("cargo", "build", "--offline", "--locked", "--release", "-p", "bld", "-p", "bar",
            "--target-dir", scratch / "baseline-target", cwd=source / "toolchain",
            CARGO_ENCODED_RUSTFLAGS=f"-Dwarnings\x1f--remap-path-prefix={scratch}=/breenix-src")
        (tree / "baseline/release").mkdir(parents=True)
        for name in ("bld", "bar"):
            shutil.copy2(scratch / "baseline-target/release" / name, tree / "baseline/release" / name)
        clang, _ = tools.reference.pinned_tool(Path(reference_env["BREENIX_TOOLCHAIN_CLANG"]),
                                              reference_env["BREENIX_TOOLCHAIN_CLANG_SHA256"], scratch)
        for arch, key in (("x86_64", "BREENIX_K6_FIXTURE"), ("aarch64", "BREENIX_K6_AARCH64_FIXTURE")):
            dest = tree / arch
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
            shutil.copy2(Path(k6[key]) / "lib/tools/libc.a", dest / "libc.a")
        yield tree


def stage_linker_parity(build_dir, reference_env, k6):
    require_pin("linker-parity", "reference_clang_sha256", reference_env["BREENIX_TOOLCHAIN_CLANG_SHA256"])
    with built_linker_parity(build_dir, reference_env, k6) as tree:
        sha256 = pin_tree("linker-parity", tree)
    return {"BREENIX_BLD_PARITY_ROOT": staged_tree(sha256)}


def repin_linker_parity(build_dir, reference_env, k6):
    with built_linker_parity(build_dir, reference_env, k6) as tree:
        sha256 = store_tree(tree)
    return {"archive_sha256": sha256, "reference_clang_sha256": reference_env["BREENIX_TOOLCHAIN_CLANG_SHA256"]}
