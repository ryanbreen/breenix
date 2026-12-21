#!/usr/bin/env python3
"""Guard native replay and Cargo tests. Run from the checkout that owns the artifacts."""

import filecmp
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
SCRIPT = Path(__file__).resolve()
MUSL = {"arm64": "aarch64-unknown-linux-musl", "amd64": "x86_64-unknown-linux-musl"}


def native_target():
    target = subprocess.check_output(["rustc", "--print", "host-tuple"], text=True).strip()
    if not target.endswith(("-apple-darwin", "-freebsd")):
        raise ValueError(f"unexpected native target {target}")
    return target


def linked(target, selection, *, tests=False):
    # Cargo resolves renamed dependencies, target selectors, and feature edges.
    # Include the root itself and match the first column by package name.
    tree = subprocess.check_output([
        "cargo", "tree", "--offline", "--target", target, "--color", "never",
        "--prefix", "none", "--format", "{p}", "-e", "normal,dev" if tests else "normal",
        *selection,
    ])
    names = set()
    for line in tree.splitlines():
        if line.strip():
            name, version, *_ = line.split()
            if not version.startswith(b"v"):
                raise ValueError("invalid Cargo dependency tree")
            names.add(name)
    if not names:
        raise ValueError("empty Cargo dependency tree")
    return b"libbreenix" in names


def check_core():
    # Include the dispatcher and support packages as roots as well. A member
    # path need not match its package name.
    workspace = ROOT / "userland"
    selection = ["--manifest-path", str(workspace / "Cargo.toml")]
    for line in (workspace / "core.tsv").read_text().splitlines():
        if line and not line.startswith("#"):
            manifest = tomllib.loads((workspace / line / "Cargo.toml").read_text())
            selection.extend(["-p", manifest["package"]["name"]])
    for target in ("aarch64-apple-darwin", "x86_64-unknown-freebsd", *MUSL.values(),
                   "aarch64-unknown-linux-gnu", "x86_64-unknown-linux-gnu"):
        if linked(target, selection, tests=True):
            raise ValueError(f"refusing portable core on {target}: closure includes libbreenix")


# The replay probes, by the name breplay stages them under: the package's manifest. Breenix
# keeps a copy of this file, and its copy loses the marked line at the cut, when
# tools/breplay moves to Wonderland (scripts/wonderland-import.py --cut).
PROBES = {}
PROBES["probe"] = ROOT / "tools/breplay/Cargo.toml"  # wonderland: cut


def replay(package, staged, original):
    target = native_target()
    probe = package in PROBES
    manifest = PROBES[package] if probe else ROOT / "userland/Cargo.toml"
    selection = ["--manifest-path", str(manifest), "-p", "breplay" if probe else package]
    if linked(target, selection, tests=probe):
        raise ValueError(f"refusing {package} on {target}: closure includes libbreenix")

    # A prebuilt input may be stale or renamed. Compare
    # the private copy with the executable Cargo selects for this exact build.
    action = ["test", "--no-run", "--test", "replay"] if probe else ["build", "--bin", package]
    profile = ["--release"] if "release" in Path(original).parts else []
    platform = ["--target", target] if target in Path(original).parts else []
    output = subprocess.check_output([
        "cargo", *action, "--offline", "--locked", "-j", "8", "--message-format=json-render-diagnostics",
        *selection, *profile, *platform,
    ], cwd=ROOT)
    artifacts = [msg["executable"] for msg in map(json.loads, output.splitlines())
                 if msg["reason"] == "compiler-artifact" and msg.get("executable")
                 and msg["target"]["name"] == ("replay" if probe else package)]
    if len(artifacts) != 1 or not filecmp.cmp(staged, artifacts[0], shallow=False):
        raise ValueError(f"refusing {package}: executable does not match the checked Cargo artifact")


def linux_image():
    pin = os.environ.get("BCAPTURE_LINUX_IMAGE")
    image, arch = subprocess.check_output([
        "docker", "image", "inspect", "--format", "{{.Id}} {{.Architecture}}",
        pin or "breenix-bcapture-linux",
    ], text=True).split()
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image) or (pin is not None and pin != image):
        raise ValueError("expected the immutable bcapture Linux image ID")
    return image, MUSL[arch]


def linux_runner(image, binary, *args):
    # Keep the absolute paths compiled into CARGO_BIN_EXE_* and fixture paths.
    # Cargo supplies the package directory as cwd, including for doctests.
    if not re.fullmatch(r"sha256:[0-9a-f]{64}", image):
        raise ValueError("unresolved image")
    cwd = Path.cwd()
    exe = Path(binary).absolute()
    mounts = []
    if not exe.is_relative_to(ROOT):
        mounts = ["--volume", f"{exe}:/fixture:ro"]
        exe = Path("/fixture")
    command = [
        "docker", "run", "--rm", "--pull=never", "--network=none", "--read-only",
        "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user=65534:65534",
        "--tmpfs=/tmp:exec,mode=1777", "--env=BREENIX_PREMERGE",
        "--env=BREENIX_UI_WIDGETS", "--env=BREENIX_LOOK",
        "--env=RUST_TEST_THREADS=8", "--env=RAYON_NUM_THREADS=8",
        "--volume", f"{ROOT}:{ROOT}:ro", "--workdir", str(cwd), *mounts,
        image, "/usr/bin/nice", "-n", "15", "/bin/sh", str(SCRIPT.with_suffix(".sh")),
        str(exe), *args,
    ]
    os.execvp(command[0], command)


def root_test(target, build, harness):
    # Root integration tests share dev-dependencies. Ask rustc which ones
    # this target actually used, including #[path] modules and transitive
    # crates. Only execute the exact artifact whose dep-info we inspected.
    env = os.environ.copy()
    if "CARGO_ENCODED_RUSTFLAGS" in env:
        env["CARGO_ENCODED_RUSTFLAGS"] += "\x1f-Zbinary-dep-depinfo"
    else:
        env["RUSTFLAGS"] = env.get("RUSTFLAGS", "") + " -Zbinary-dep-depinfo"
    output = subprocess.check_output([
        "cargo", "test", "--target", target, "--no-run", "--message-format=json-render-diagnostics",
        *build,
    ], env=env)
    artifacts = [Path(msg["executable"]) for msg in map(json.loads, output.splitlines())
                 if msg["reason"] == "compiler-artifact" and msg.get("executable")
                 and msg["target"]["kind"] == ["test"] and msg["profile"]["test"]]
    if len(artifacts) != 1:
        raise ValueError("expected one root test artifact")
    exe = artifacts[0]
    dependencies = exe.with_suffix(".d").read_bytes()
    if b"/libstd-" not in dependencies or os.fsencode(exe) + b":" not in dependencies:
        raise ValueError("missing binary dependencies for root test")
    if b"libbreenix" not in dependencies:
        # Direct execution bypasses Cargo's runtime setup for the root package.
        os.environ["CARGO_MANIFEST_DIR"] = str(ROOT)
        os.environ["CARGO_PKG_NAME"] = "breenix"
        os.execv(exe, [str(exe), *harness[1:]])


def cargo(action, args):
    if sys.platform != "darwin" and not sys.platform.startswith("freebsd"):
        os.execvp("cargo", ["cargo", action, *args])

    split = args.index("--") if "--" in args else len(args)
    build, harness = args[:split], args[split:]
    selection = []
    dev = action == "test"
    flags = iter(build)
    for arg in flags:
        if arg == "--example" or arg.startswith("--example="):
            dev = True
            if arg == "--example":
                next(flags)
        elif arg in ("--test", "--bin", "-j", "--jobs"):
            next(flags)
        elif arg in ("-p", "--package", "--manifest-path", "--features", "-F"):
            selection.extend([arg, next(flags)])
        elif arg.startswith("-") and arg not in (
                "--offline", "--release", "--quiet", "--bins", "--lib", "--tests", "--no-fail-fast"):
            selection.append(arg)
    target = native_target()
    unsafe = linked(target, selection, tests=dev)
    if (unsafe and action == "test" and selection == ["-p", "breenix"]
            and build[:3] == ["-p", "breenix", "--test"] and len(build) == 4
            and not linked(target, selection)):
        root_test(target, build, harness)
    # top's terminal dependencies are available only on Linux and Breenix.
    if not unsafe and selection != ["-p", "top"]:
        os.execvp("cargo", ["cargo", action, "--target", target, *args])

    image, target = linux_image()
    if "--quiet" not in args:
        print(f"host safety: {target} in {image}", flush=True)
    runner = json.dumps([sys.executable, str(SCRIPT), "linux", image])
    temp = ROOT / "target/host-checks/rustdoc"
    temp.mkdir(parents=True, exist_ok=True)
    os.environ["TMPDIR"] = str(temp)
    os.environ[f"CARGO_TARGET_{target.upper().replace('-', '_')}_LINKER"] = "rust-lld"
    # The stored-frame test normally runs this generator with Cargo. The
    # offline image has no checkout toolchain, so stage the same binary here.
    if "tools/ui-host-tests/Cargo.toml" in selection and ("--test" not in build or "ui_stored_frames" in build):
        generator = ROOT / "tools/gfx-refgen"
        subprocess.run(["cargo", "build", "--offline", "--release", "--target", target,
                        "--bin", "ui-widgets", "--target-dir", str(generator / "target")],
                       cwd=generator, check=True)
        os.environ["BREENIX_UI_WIDGETS"] = str(generator / "target" / target / "release/ui-widgets")
    common = ["--target", target, "--config", f"target.{target}.runner={runner}", *build]
    if action == "test":
        subprocess.run(["cargo", "test", "--no-run", *common], check=True)
        if "--no-fail-fast" not in common:
            common.insert(0, "--no-fail-fast")
    # Let Cargo drive the compiled tests and rustdoc through the same runner.
    # This preserves harness=false targets, test filters, and doctests.
    os.execvp("cargo", ["cargo", action, *common, *harness])


def main(action, *args):
    if action == "check-core":
        check_core()
    elif action == "check":
        target = native_target()
        if linked(target, args):
            raise ValueError(f"refusing native execution on {target}: closure includes libbreenix")
    elif action == "linux":
        linux_runner(*args)
    elif action == "replay":
        replay(*args)
    elif action in ("test", "run"):
        cargo(action, list(args))
    else:
        raise ValueError("expected check, check-core, test, run, replay, or linux")


if __name__ == "__main__":
    try:
        main(*sys.argv[1:])
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"host safety: {error}")
