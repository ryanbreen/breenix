#!/usr/bin/env python3
"""Select the integration batteries a change can affect (ruling DEV-585).

Usage: selector.py [--base REF] [PATH...]

Prints the names of the batteries to run, one per line, for the changed
repository paths given as operands, or for `git diff --name-only REF...HEAD`
with --base. The mapping:

  userland/batteries/NAME/...        that battery
  userland/battery/...               every battery (the runner)
  userland/fixtured/..., userland/crates/bu-fixture/...
                                     every battery with a fixture
  a file in a userland package       every battery whose header names a
                                     command whose package depends on it
                                     (Cargo metadata dependency closure);
                                     psh is the step shell, so a change it
                                     depends on selects every battery
  anything else                      nothing
"""
import json
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
BATTERIES = ROOT / "userland/batteries"


def headers(directory=BATTERIES):
    """Each battery's header commands and whether it uses the fixture server."""
    found = {}
    for script in sorted(directory.glob("*/battery.sh")):
        lines = script.read_text(encoding="utf-8").splitlines()
        start = lines.index("# commands:")
        end = lines.index("# end", start)
        commands = {line[4:] for line in lines[start + 1:end]}
        fixture = any(line.startswith("# fixture: ") for line in lines[:start])
        found[script.parent.name] = (commands, fixture)
    return found


def metadata():
    """`cargo metadata` for the userland workspace, without network access."""
    output = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--offline",
         "--manifest-path", str(ROOT / "userland/Cargo.toml")],
        check=True, capture_output=True, text=True).stdout
    return json.loads(output)


def packages(meta):
    """Workspace packages: name -> (repository-relative directory, dependency names)."""
    members = set(meta["workspace_members"])
    out = {}
    for package in meta["packages"]:
        if package["id"] not in members:
            continue
        directory = Path(package["manifest_path"]).parent.resolve().relative_to(ROOT).as_posix()
        deps = {d["name"] for d in package["dependencies"] if d.get("path") and d.get("kind") != "dev"}
        out[package["name"]] = (directory, deps)
    return out


def owner(path, workspace):
    """The workspace package whose directory holds PATH, the deepest one."""
    best = None
    for name, (directory, _) in workspace.items():
        if path == directory or path.startswith(directory + "/"):
            if best is None or len(directory) > len(workspace[best][0]):
                best = name
    return best


def dependents(name, workspace):
    """NAME and every workspace package that depends on it, directly or not."""
    found, pending = {name}, [name]
    while pending:
        current = pending.pop()
        for other, (_, deps) in workspace.items():
            if current in deps and other not in found:
                found.add(other)
                pending.append(other)
    return found


def select(paths, workspace, batteries):
    chosen = set()
    with_fixture = {name for name, (_, fixture) in batteries.items() if fixture}
    for path in paths:
        parts = path.split("/")
        if parts[:2] == ["userland", "batteries"] and len(parts) > 3 and parts[2] in batteries:
            chosen.add(parts[2])
            continue
        package = owner(path, workspace) if parts[0] == "userland" else None
        if package is None:
            continue
        if package == "battery":
            chosen |= set(batteries)
            continue
        affected = dependents(package, workspace)
        if affected & {"fixtured", "bu-fixture"}:
            chosen |= with_fixture
        if "psh" in affected:
            chosen |= set(batteries)
        chosen |= {name for name, (commands, _) in batteries.items() if commands & affected}
    return sorted(chosen)


def main(argv):
    args = argv[1:]
    if args[:1] == ["--base"]:
        if len(args) < 2:
            print("usage: selector.py [--base REF] [PATH...]", file=sys.stderr)
            return 2
        diff = subprocess.run(["git", "-C", str(ROOT), "diff", "--name-only", f"{args[1]}...HEAD"],
                              check=True, capture_output=True, text=True).stdout
        args = diff.split() + args[2:]
    for name in select(args, packages(metadata()), headers()):
        print(name)
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
