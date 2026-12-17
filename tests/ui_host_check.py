"""Run named checks from the shared UI host crate with warnings denied."""
from functools import cache
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
MANIFEST = "tools/ui-host-tests/Cargo.toml"
PROTECTED = sys.platform == "darwin" or sys.platform.startswith("freebsd")


@cache
def fixture_platform():
    # These rustc probes link rlibs from the UI crate outside Cargo's runner.
    sys.path.insert(0, str(ROOT / "scripts"))
    from host_safety import linux_image
    return linux_image()


def fixture_command(path):
    if not PROTECTED:
        return [path]
    image, _ = fixture_platform()
    return [sys.executable, ROOT / "scripts/host_safety.py", "linux", image, path]


def run(*targets, test_args=()):
    command = [sys.executable, "scripts/host_safety.py", "test", "--release", "--manifest-path", MANIFEST]
    for target in targets:
        command.extend(("--test", target))
    command.extend(test_args)
    command.extend(sys.argv[1:])
    if sys.platform == "darwin":
        command = ["taskpolicy", "-b", *command]
    flags = (os.environ.get("RUSTFLAGS", "") + " -Dwarnings").strip()
    return subprocess.run(command, cwd=ROOT, env=dict(os.environ, RUSTFLAGS=flags)).returncode


@cache
def _library_artifacts():
    """Build the host fixture's dependencies and record the Cargo-selected files."""
    command = ["cargo", "test", "--release", "--manifest-path", MANIFEST,
               "--test", "ui_messages", "--no-run", "--message-format=json"]
    if PROTECTED:
        _, target = fixture_platform()
        command.extend(["--target", target, "--config", f'target.{target}.linker="rust-lld"'])
    if sys.platform == "darwin":
        command = ["taskpolicy", "-b", *command]
    flags = (os.environ.get("RUSTFLAGS", "") + " -Dwarnings").strip()
    result = subprocess.run(command, cwd=ROOT, env=dict(os.environ, RUSTFLAGS=flags),
                            capture_output=True, text=True)
    libraries = {}
    diagnostics = []
    for line in result.stdout.splitlines():
        try:
            message = json.loads(line)
        except ValueError:
            diagnostics.append(line)
            continue
        if message.get("reason") == "compiler-message":
            diagnostics.append(message["message"]["rendered"] or message["message"]["message"])
        elif message.get("reason") == "compiler-artifact":
            target = message["target"]["name"]
            for filename in message["filenames"]:
                if filename.endswith(".rlib"):
                    libraries.setdefault(target, set()).add(Path(filename))
    if result.returncode != 0:
        raise RuntimeError("UI host dependency build failed:\n" + result.stderr + "\n".join(diagnostics))
    return libraries


def rustc_dependencies(*names):
    """Return explicit --extern and search arguments for a fixture's libraries."""
    libraries = _library_artifacts()
    paths = []
    for name in names:
        candidates = libraries.get(name, set())
        if len(candidates) != 1:
            raise RuntimeError(f"expected one staged UI host rlib for {name}, found {sorted(candidates)}")
        paths.append(next(iter(candidates)))

    arguments = []
    if PROTECTED:
        _, target = fixture_platform()
        arguments.extend(["--target", target, "-Clinker=rust-lld"])
    for directory in sorted({path.parent for path in paths}):
        arguments.extend(("-L", f"dependency={directory}"))
    for name, path in zip(names, paths, strict=True):
        arguments.extend(("--extern", f"{name}={path}"))
    return arguments
