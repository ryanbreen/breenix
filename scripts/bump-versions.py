#!/usr/bin/env python3
"""Raise the patch version of every userland command that changed since a commit.

    scripts/bump-versions.py [BASE] [TARGET]

BASE is the commit a box last installed, and TARGET defaults to HEAD. A command
changed if a file of its own package changed between the two commits, or a file
of a package it is built from. The tool edits each changed command's manifest
and userland/Cargo.lock, writes userland/VERSIONS-BASE, and prints one
tab-separated row per command. It commits nothing.

Without BASE, the run starts at the target in VERSIONS-BASE. See
docs/userland-versions.md.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tomllib


ROOT = Path(__file__).resolve().parents[1]
RECORD = "userland/VERSIONS-BASE"
WORKSPACE = "userland/Cargo.toml"
# Files a program embeds from a package that it is not built from.
EMBEDDED = {
    "userland/btest": {"userland/setfont/fonts/breen-8x12.psf",
                       "userland/setfont/fonts/breen-8x16.psf"},
}
# A missing Git object or Rust toolchain is an error here, not a download.
ENV = {**os.environ, "GIT_NO_LAZY_FETCH": "1", "RUSTUP_AUTO_INSTALL": "0"}
VERSION = re.compile(r'(?m)(^\[package\]\n(?:(?!\[).*\n)*?version = ")([^"\n]*)(")')


def git(*args):
    return subprocess.run(["git", *args], cwd=ROOT, env=ENV, check=True,
                          stdout=subprocess.PIPE).stdout


def commit(name):
    return git("rev-parse", "--verify", "--end-of-options", f"{name}^{{commit}}").decode().strip()


def is_ancestor(old, new):
    status = subprocess.run(["git", "merge-base", "--is-ancestor", old, new],
                            cwd=ROOT, env=ENV).returncode
    if status > 1:
        sys.exit(status)
    return status == 0


def cargo(*args):
    return subprocess.run(["cargo", *args, "--offline"], cwd=ROOT / "userland", env=ENV,
                          check=True, stdout=subprocess.PIPE).stdout


def recorded_target():
    path = ROOT / RECORD
    if not path.exists():
        return None
    for line in path.read_text().splitlines():
        if line.startswith("target "):
            return commit(line.removeprefix("target "))
    sys.exit(f"{RECORD} has no target line")


def starting_commit(base, target):
    """Return the commit to compare with target, or None if it is covered."""
    done = recorded_target()
    if done is None:
        return base or sys.exit(f"no BASE given, and {RECORD} does not exist")
    if is_ancestor(target, done):
        return None
    if not is_ancestor(done, target):
        sys.exit(f"{RECORD} names {done}, which is not in the history of {target}")
    if base is None or is_ancestor(base, done):
        return done
    if is_ancestor(done, base):
        print(f"note: versions were last raised for {done}. Commands that changed between it and "
              f"{base} keep their versions. Omit BASE to include them.", file=sys.stderr)
    return base


def manifest_at(revision, path):
    """Return the file's text, or None if the commit has no such path."""
    if not git("ls-tree", "-z", revision, "--", path):
        return None
    return git("show", f"{revision}:{path}").decode()


def only_version_differs(old, new):
    return None not in (old, new) and VERSION.sub(r"\1\3", old) == VERSION.sub(r"\1\3", new)


def raised_before(start, target, path):
    """An earlier run's own edit is not a reason to raise a version again."""
    old, new = manifest_at(start, path), manifest_at(target, path)
    if not only_version_differs(old, new):
        return False
    old, new = VERSION.search(old), VERSION.search(new)
    return bool(old and new) and new[2] == raised(old[2], path)


def changed_paths(start, target, manifests):
    names = git("diff", "--name-only", "--no-renames", "-z", start, target).decode(
        errors="surrogateescape").split("\0")[:-1]
    return [name for name in names
            if not (name in manifests and raised_before(start, target, name))]


def inheritors(start, target, directories):
    """Return the packages that inherit a dependency the workspace changed."""
    old, new = (tomllib.loads(manifest_at(revision, WORKSPACE) or "")
                .get("workspace", {}).get("dependencies", {}) for revision in (start, target))
    changed = {name for name in old.keys() | new.keys() if old.get(name) != new.get(name)}
    found = set()
    for directory in directories:
        if not directory.startswith("userland/"):
            continue
        manifest = tomllib.loads((ROOT / directory / "Cargo.toml").read_text())
        for table in (manifest, *manifest.get("target", {}).values()):
            for kind in ("dependencies", "build-dependencies"):
                if any(name in changed and isinstance(entry, dict) and entry.get("workspace")
                       for name, entry in table.get(kind, {}).items()):
                    found.add(directory)
    return found


def require_target_manifests(target, directories):
    """The dependency graph comes from the checkout, so it must match target's."""
    for name in git("diff", "--name-only", "-z", target, "--", "*Cargo.toml").decode().split("\0")[:-1]:
        path = ROOT / name
        here = path.read_text() if path.exists() else None
        if str(Path(name).parent) in directories and not only_version_differs(
                manifest_at(target, name), here):
            sys.exit(f"{name} differs from {target}. Check that commit out first.")


def packages():
    """Return each path package's name, directory, build closure, and command flag."""
    data = json.loads(cargo("metadata", "--format-version=1"))
    edges = {node["id"]: [dep["pkg"] for dep in node["deps"]
                          if any(kind["kind"] != "dev" for kind in dep["dep_kinds"])]
             for node in data["resolve"]["nodes"]}
    members = set(data["workspace_members"])
    directories = {
        package["id"]: str(Path(package["manifest_path"]).resolve().parent.relative_to(ROOT))
        for package in data["packages"] if package["source"] is None}
    found = []
    for package in data["packages"]:
        if package["id"] not in directories:
            continue
        closure, queue = set(), [package["id"]]
        while queue:
            current = queue.pop()
            if current not in closure:
                closure.add(current)
                queue.extend(edges[current])
        # The bu- crates are libraries, some with a private probe program.
        command = (package["id"] in members and not package["name"].startswith("bu-")
                   and any("bin" in target["kind"] for target in package["targets"]))
        found.append((package["name"], directories[package["id"]],
                      {directories[i] for i in closure if i in directories}, command))
    return found


def owner(path, directories):
    """Return the innermost package directory that holds path."""
    return next((str(parent) for parent in Path(path).parents if str(parent) in directories), None)


def raised(version, path):
    if not re.fullmatch(r"\d+\.\d+\.\d+", version):
        sys.exit(f"{path}: version {version!r} is not MAJOR.MINOR.PATCH")
    major, minor, patch = version.split(".")
    return f"{major}.{minor}.{int(patch) + 1}"


def bump(base, target):
    start = starting_commit(base, target)
    if start is None:
        return []
    found = packages()
    directories = {directory for _, directory, _, _ in found}
    require_target_manifests(target, directories | {str(Path(WORKSPACE).parent)})
    # The tool raises only the versions of commands.
    manifests = {f"{directory}/Cargo.toml" for _, directory, _, command in found if command}
    changes = {}
    for path in changed_paths(start, target, manifests):
        parts = {owner(path, directories),
                 *(part for part, files in EMBEDDED.items() if path in files)}
        if path == WORKSPACE:
            parts = inheritors(start, target, directories)
        for part in parts:
            changes.setdefault(part, []).append(path)

    rows, edits = [], []
    for name, directory, closure, command in sorted(found):
        paths = sorted({path for part in closure for path in changes.get(part, [])})
        if not command or not paths:
            continue
        manifest = f"{directory}/Cargo.toml"
        # Count from the committed version, so an interrupted run can repeat.
        old = VERSION.search(manifest_at(target, manifest))
        text = (ROOT / manifest).read_text()
        here = VERSION.search(text)
        if not old or not here:
            sys.exit(f"{manifest}: no package version")
        new = raised(old[2], manifest)
        if here[2] not in (old[2], new):
            sys.exit(f"{manifest} is at {here[2]}, not {old[2]} as in {target}")
        edits.append((ROOT / manifest, VERSION.sub(rf"\g<1>{new}\3", text, count=1)))
        rows.append((name, old[2], new, paths))
    if not rows:
        return rows
    for path, text in edits:
        path.write_text(text)
    cargo("update", "--workspace", "--quiet")
    (ROOT / RECORD).write_text(
        "# The commits scripts/bump-versions.py last compared. The next run starts at target.\n"
        f"base {start}\ntarget {target}\n")
    return rows


def main():
    parser = argparse.ArgumentParser(
        description="Raise the patch version of every userland command that changed.")
    parser.add_argument("base", nargs="?",
                        help=f"commit last installed (default: the target in {RECORD})")
    parser.add_argument("target", nargs="?", default="HEAD", help="default: HEAD")
    args = parser.parse_args()
    rows = bump(commit(args.base) if args.base else None, commit(args.target))
    if not rows:
        print("No command needs a new version.")
        return
    print("package", "old", "new", "changed paths", sep="\t")
    for name, old, new, paths in rows:
        print(name, old, new, shlex.join(paths), sep="\t")


if __name__ == "__main__":
    try:
        main()
    except subprocess.CalledProcessError as error:
        sys.exit(f"{shlex.join(map(str, error.cmd))}: exit {error.returncode}")
