#!/usr/bin/env python3
"""Create or sync a local Breenix Wonderland mirror from committed HEAD.

Run from the root of a trusted, full Breenix checkout with Python 3.11+,
Git (including subtree), and Cargo. For example, run

    nice -n 15 python3 scripts/portable-mirror.py target/breenix-wonderland

Repeat with the same destination after upstream changes. The mirror's main
branch contains the portable files. Its split parents retain the complete
userland history, including guest packages and their original license terms.
Apply contributions upstream before syncing. Publication is a separate step.

With --tag, also tag the result as the release named in userland/CORE-RELEASE.
"""

import argparse
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
from tempfile import TemporaryDirectory
import tomllib


STUB = "support/no-breenix"
LICENSES = {"LICENSE-MIT", "LICENSE-APACHE", "NOTICE"}
# Files that exist only in the mirror: README.md and replay.py.
FILES = Path(__file__).resolve().with_suffix("")
# What the mirror's suite runner is built from.
RUNNER = ("userland", "libs", "tools/breplay", "tools/bcapture", "scripts/host_safety.py")
# Breenix has no hosted CI, so its tree holds no workflow file.
CI = """name: Build and replay
on:
  push:
    branches: [main]
  pull_request:
permissions:
  contents: read
jobs:
  replay:
    name: ${{ matrix.name }}
    strategy:
      fail-fast: false
      matrix:
        include:
          - name: macOS ARM64
            runner: macos-26
            target: aarch64-apple-darwin
          - name: Linux x86-64
            runner: ubuntu-24.04
            target: x86_64-unknown-linux-musl
          - name: Linux ARM64
            runner: ubuntu-24.04-arm
            target: aarch64-unknown-linux-musl
    runs-on: ${{ matrix.runner }}
    timeout-minutes: 90
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1 # v7.0.1
        with:
          persist-credentials: false
      # Both commands read the pinned nightly from rust-toolchain.toml.
      - run: rustup toolchain install
      - run: rustup target add ${{ matrix.target }}
      - run: cargo build --workspace --release --locked --offline
      - run: python3 support/replay.py
"""


def git(repo, *args):
    return subprocess.check_output(["git", *args], cwd=repo).decode().strip()


def fetch(repo, source, commit):
    # Import objects by local path without configuring a remote or copying tags.
    git(repo, "fetch", "--quiet", "--no-tags", "--no-write-fetch-head", str(source), commit)


def sections(text):
    """Split the workspace's table-oriented manifests, keeping Cargo values intact."""
    return re.split(r"(?m)(?=^\[)", text)


def workspace(manifest, members):
    original = tomllib.loads(manifest)["workspace"]
    resolver = json.dumps(original["resolver"])
    paths = ",\n".join(f"    {json.dumps(path)}" for path in members)
    result = f"""[workspace]
resolver = {resolver}
members = [
{paths},
]
exclude = ["{STUB}"]

[workspace.dependencies]
libbreenix = {{ path = "{STUB}" }}

"""
    # Retain inherited package fields, lint settings, and host build profiles.
    # Guest build profiles and their per-package overrides have no mirror target.
    for section in sections(manifest):
        if section.startswith(("[workspace.package]", "[workspace.lints.", "[profile.dev]",
                               "[profile.release]", "[profile.release.package.")):
            if not section.startswith("[profile.release.package.libbreenix]"):
                result += re.sub(r"(?m)^#.*\n?", "", section).rstrip() + "\n\n"
    return result.rstrip() + "\n"


def dispatcher(root):
    # Cargo resolves inactive target paths too. Only the dispatcher names
    # guest commands directly. Leave the core's libbreenix edges in place.
    directory = root / "crates/bu"
    manifest = directory / "Cargo.toml"
    guest = """[target.'cfg(target_os = "breenix")'.dependencies]"""
    manifest.write_text("".join(part for part in sections(manifest.read_text())
                                if not part.startswith(guest)))
    generator = directory / "generate.py"
    if generator.exists():
        subprocess.run([sys.executable, generator], cwd=root, check=True)


def support(root):
    stub = root / STUB
    (stub / "src").mkdir(parents=True)
    (stub / "Cargo.toml").write_text("""[package]
name = "libbreenix"
version = "0.0.0"
edition = "2021"
publish = false

[lints.rust]
unexpected_cfgs = { level = "warn", check-cfg = ['cfg(target_os, values("breenix"))'] }
""")
    (stub / "src/lib.rs").write_text("""#![no_std]
#![forbid(unsafe_code)]
#[cfg(target_os = "breenix")]
compile_error!("Build for Breenix from the full Breenix tree.");
""")


def project(root, split, source, commit):
    manifest = git(root, "show", f"{split}:Cargo.toml")
    # Cargo also makes path dependencies implicit members.
    # Inspect the split itself, including packages omitted from workspace.members.
    files = git(root, "ls-tree", "-r", "--name-only", split).splitlines()
    packages = {path.removesuffix("/Cargo.toml") for path in files if path.endswith("/Cargo.toml")}
    members = [line for line in git(root, "show", f"{split}:core.tsv").splitlines()
               if line and not line.startswith("#")]
    core = set(members)
    if not core or len(core) != len(members) or not core <= packages:
        raise ValueError("expected distinct workspace member paths in core.tsv")

    # Start with an empty index so a retired package cannot survive a sync.
    # Exclusions also cover nested non-core packages inside a core command.
    names = {path.partition("/")[0] for path in files}
    extra = names & (LICENSES | {"data"})
    if extra & LICENSES and not LICENSES <= extra:
        raise ValueError("incomplete license files")
    excluded = [f":(exclude,literal){path}" for path in packages - core
                if any(parent.as_posix() in core for parent in Path(path).parents)]
    git(root, "restore", "--source", split, "--staged", "--worktree", "--",
        "core.tsv", *members, *sorted(extra), *excluded)
    (root / "Cargo.toml").write_text(workspace(manifest, members))
    if "crates/bu" in core:
        dispatcher(root)
    support(root)
    if LICENSES <= extra:
        license_text = "Licensed under MIT OR Apache-2.0. See LICENSE-MIT, LICENSE-APACHE, and NOTICE."
        (root / "LICENSE").write_text(license_text + "\n")
    else:
        license_text = "Preview only. The upstream license files are pending."
        print(license_text, file=sys.stderr)
    readme = (FILES / "README.md").read_text()
    (root / "README.md").write_text(f"{readme}\n{license_text}\n")
    workflows = root / ".github/workflows"
    workflows.mkdir(parents=True)
    (workflows / "ci.yml").write_text(CI)
    shutil.copy(FILES / "replay.py", root / "support")
    # The suite runner stays in Breenix. Pin the latest commit that changed it,
    # so an unrelated upstream commit does not alter the mirror.
    runner = git(source, "log", "-1", "--format=%H", commit, "--", *RUNNER)
    (root / "support/BREENIX-COMMIT").write_text(runner + "\n")
    # Match the upstream compiler without installing kernel targets or tools.
    if git(source, "ls-tree", commit, "rust-toolchain.toml"):
        pin = tomllib.loads(git(source, "show", f"{commit}:rust-toolchain.toml"))
        channel = json.dumps(pin["toolchain"]["channel"])
        (root / "rust-toolchain.toml").write_text(
            f'[toolchain]\nchannel = {channel}\nprofile = "minimal"\n')
    (root / ".gitignore").write_text("/target/\n")
    subprocess.run(["cargo", "generate-lockfile", "--offline"], cwd=root, check=True)
    metadata = json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version=1", "--offline", "--locked"], cwd=root))
    expected = {root / member / "Cargo.toml" for member in core | {STUB}}
    for package in metadata["packages"]:
        if package["source"] or Path(package["manifest_path"]) not in expected:
            raise ValueError(f"dependency outside portable core: {package['name']}")
    git(root, "add", "--force", ".")


def previous(dest):
    if not dest.exists() or not any(dest.iterdir()):
        return None
    if not (dest / ".git").is_dir() or git(dest, "branch", "--show-current") != "main":
        raise ValueError("destination must be empty or a mirror on main")
    if git(dest, "status", "--porcelain", "--untracked-files=normal"):
        raise ValueError("mirror contains local changes or untracked files")
    if not git(dest, "log", "-1", "--format=%s").startswith("Sync Breenix Wonderland from "):
        raise ValueError("mirror has independent commits")
    return git(dest, "rev-parse", "HEAD")


def sync(source, dest):
    old = previous(dest)
    if git(source, "rev-parse", "--is-shallow-repository") != "false":
        raise ValueError("full source history required")
    commit = git(source, "rev-parse", "HEAD")
    split = git(source, "subtree", "split", "--quiet", "--prefix=userland", commit)
    if git(source, "rev-parse", f"{split}^{{tree}}") != git(source, "rev-parse", f"{commit}:userland"):
        raise ValueError("split tree differs from userland")
    # This script and its files supply mirror content, so they come from the commit too.
    script = Path(__file__).resolve()
    for file in (script, FILES / "README.md", FILES / "replay.py"):
        path = file.relative_to(script.parents[1]).as_posix()
        if file.read_bytes() != subprocess.check_output(["git", "show", f"{commit}:{path}"], cwd=source):
            raise ValueError(f"{path} differs from {commit}")
    dest.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=dest.parent) as tmp:
        root = Path(tmp) / "mirror"
        git(tmp, "init", "-q", "-b", "main", str(root))
        if old:
            fetch(root, dest, old)
        fetch(root, source, split)
        if old:
            last = git(root, "rev-parse", f"{old}^@").splitlines()[-1]
            git(root, "merge-base", "--is-ancestor", last, split)
        project(root, split, source, commit)
        tree = git(root, "write-tree")
        if old and last == split and git(root, "rev-parse", f"{old}^{{tree}}") == tree:
            return old

        # Resolve the merge by construction. The previous main is the first
        # parent on updates, and the unmodified split is the last parent.
        parents = ["-p", old] if old else []
        message = f"Sync Breenix Wonderland from {commit}"
        head = git(root, "commit-tree", tree, *parents, "-p", split, "-m", message)
        git(root, "update-ref", "refs/heads/main", head)
        if previous(dest) != old:
            raise ValueError("destination changed during sync")
        if old:
            fetch(dest, root, head)
            git(dest, "merge", "--ff-only", "--no-overwrite-ignore", "--quiet", head)
        else:
            root.rename(dest)
        return head


def tag(source, dest, head):
    commit = git(source, "rev-parse", "HEAD")
    lines = git(source, "show", f"{commit}:userland/CORE-RELEASE").splitlines()
    versions = [line for line in lines if line and not line.startswith("#")]
    if len(versions) != 1 or not re.fullmatch(r"\d+\.\d+\.\d+", versions[0]):
        raise ValueError("expected one MAJOR.MINOR.PATCH line in userland/CORE-RELEASE")
    name = f"v{versions[0]}"
    if git(dest, "tag", "--list", name):
        if git(dest, "rev-parse", f"{name}^{{commit}}") != head:
            raise ValueError(f"{name} already names another commit. Update userland/CORE-RELEASE")
    else:
        git(dest, "tag", "-a", name, head, "-m",
            f"Breenix Wonderland {versions[0]}\n\nFrom Breenix commit {commit}")
    return name


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("destination", type=Path, help="local mirror directory")
    parser.add_argument("--tag", action="store_true", help="tag the release in userland/CORE-RELEASE")
    args = parser.parse_args()
    os.environ["GIT_ALLOW_PROTOCOL"] = "file"
    try:
        destination = args.destination.resolve()
        head = sync(Path.cwd(), destination)
        print(head)
        if args.tag:
            print(tag(Path.cwd(), destination, head))
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        parser.exit(1, f"portable-mirror: {error}\n")


if __name__ == "__main__":
    main()
