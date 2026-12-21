#!/usr/bin/env python3
"""Run the checks of Breenix's userland import that need Wonderland's own tools/.

    scripts/wonderland-tree.py fetch            fetch the pinned Wonderland tree into the cache
    scripts/wonderland-tree.py path             print the tree's path (fails if it is not fetched)
    scripts/wonderland-tree.py list             name each check and the file it covers
    scripts/wonderland-tree.py run CHECK [ARG]  run one check in the tree

userland/ in Breenix is Wonderland's tree at the commit userland/WONDERLAND pins. Three of
its checks read tools/breplay or tools/bcapture, which live only in Wonderland since the
cut, so they cannot run in a Breenix checkout. Each runs here instead, in a Wonderland
worktree at that same commit, whose userland/ equals Breenix's (the import guard,
scripts/wonderland-import.py --check, holds them equal). Wonderland's scripts/check.py runs
none of the three.

The cache is BREENIX_WONDERLAND_CACHE, or breenix/wonderland under XDG_CACHE_HOME (by
default ~/.cache), and a cache inside this checkout is refused. `fetch` clones or fetches
Wonderland; `run` uses the tree `fetch` left (tzdata also downloads IANA's release) and
fails, naming `fetch`, when the tree is missing or not clean at the pinned commit.
"""
import dataclasses
import os
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
PIN = ROOT / "userland/WONDERLAND"
FETCH = "python3 scripts/wonderland-tree.py fetch"


@dataclasses.dataclass(frozen=True)
class Check:
    covers: str
    reads: str
    needs: str = ""
    # (package, test target, test name) when the check is one Cargo test, which
    # scripts/host-checks.py skips by exact name in Breenix and runs here as a host check.
    cargo_test: tuple[str, str, str] | None = None


CHECKS = {
    "battery-coverage": Check(
        covers="userland/battery/tests/batteries.rs coverage_table_is_current",
        reads="tools/breplay/options.tsv",
        cargo_test=("battery", "batteries", "coverage_table_is_current")),
    "disk-oracles": Check(
        covers="userland/disk_oracles.py",
        reads="tools/bcapture",
        needs="Docker, BCAPTURE_LINUX_IMAGE set to the image's sha256: ID, and an empty scratch "
              "directory as the argument"),
    "tzdata": Check(
        covers="userland/zic/check_tzdata.py",
        reads="tools/bcapture",
        needs="Docker, the image its suite's ORACLE names, and the network (IANA's tzdata release)"),
}


class Refused(Exception):
    pass


def pin(path=PIN):
    fields = dict(line.split(" ", 1) for line in path.read_text().splitlines() if line.strip())
    commit, repository = fields.get("commit", ""), fields.get("repository", "")
    if not re.fullmatch(r"[0-9a-f]{40}", commit) or not repository:
        raise Refused(f"{path.name}: expected a full commit and a repository")
    return commit, repository


def cache_dir(env=None, root=ROOT):
    env = os.environ if env is None else env
    if env.get("BREENIX_WONDERLAND_CACHE"):
        cache = Path(env["BREENIX_WONDERLAND_CACHE"])
    else:
        cache = Path(env.get("XDG_CACHE_HOME") or Path.home() / ".cache") / "breenix/wonderland"
    cache = cache.expanduser().resolve()
    if cache == root.resolve() or root.resolve() in cache.parents:
        raise Refused(f"the Wonderland cache {cache} is inside this checkout; choose one outside it")
    return cache


def git(*args, cwd=None, check=True):
    return subprocess.run(["git", *args], cwd=cwd, check=check, text=True,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE)


def tree_path(cache, commit):
    return cache / "trees" / commit


def verified_tree(cache, commit):
    """The worktree at commit, refused unless it is checked out there and clean."""
    tree = tree_path(cache, commit)
    if not (tree / ".git").exists():
        raise Refused(f"the Wonderland tree at {commit[:12]} is not in {cache}; fetch it with: {FETCH}")
    head = git("rev-parse", "HEAD", cwd=tree, check=False).stdout.strip()
    if head != commit:
        raise Refused(f"{tree} is at {head or 'no commit'}, not {commit}; remove it and run: {FETCH}")
    dirty = git("status", "--porcelain", cwd=tree).stdout
    if dirty:
        raise Refused(f"{tree} has changes, so it is not Wonderland at {commit[:12]}; "
                      f"remove it and run: {FETCH}\n{dirty}")
    return tree


def fetch(cache, commit, repository):
    mirror = cache / "repo.git"
    if not mirror.exists():
        mirror.parent.mkdir(parents=True, exist_ok=True)
        git("init", "--quiet", "--bare", str(mirror))
    present = lambda: git("cat-file", "-e", f"{commit}^{{commit}}", cwd=mirror, check=False).returncode == 0
    if not present():
        if git("fetch", "--quiet", "--no-tags", repository, commit, cwd=mirror, check=False).returncode:
            git("fetch", "--quiet", "--no-tags", repository, "+refs/heads/*:refs/heads/*", cwd=mirror)
    if not present():
        raise Refused(f"{repository} has no commit {commit}")
    tree = tree_path(cache, commit)
    if not tree.exists():
        git("worktree", "prune", cwd=mirror)
        git("worktree", "add", "--quiet", "--detach", str(tree), commit, cwd=mirror)
    return verified_tree(cache, commit)


def child_env():
    env = dict(os.environ)
    # The scripts read their binaries from the tree's own target directories.
    env.pop("CARGO_TARGET_DIR", None)
    env.setdefault("CARGO_BUILD_JOBS", "8")
    env.setdefault("RUST_TEST_THREADS", "8")
    return env


def run_cargo_test(tree, package, target, name):
    """Run one test in the tree and refuse a run that did not execute it."""
    argv = [sys.executable, str(tree / "scripts/host_safety.py"), "test", "-p", package,
            "--test", target, "--", "--exact", name]
    result = subprocess.run(argv, cwd=tree / "userland", env=child_env(), text=True,
                            stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    sys.stdout.write(result.stdout)
    if result.returncode:
        return result.returncode
    if not re.search(rf"^test {re.escape(name)} \.\.\. ok$", result.stdout, re.M):
        print(f"wonderland-tree: {package} {target} did not run {name}", file=sys.stderr)
        return 1
    return 0


def build(tree, packages, bcapture_profile):
    """The native userland binaries a script runs, and bcapture."""
    env = child_env()
    selection = [arg for package in packages for arg in ("-p", package)]
    userland = tree / "userland"
    # Native execution only for packages whose closure leaves libbreenix out.
    subprocess.run([sys.executable, str(tree / "scripts/host_safety.py"), "check",
                    "--manifest-path", str(userland / "Cargo.toml"), *selection],
                   cwd=userland, env=env, check=True)
    subprocess.run(["cargo", "build", "--locked", *selection], cwd=userland, env=env, check=True)
    release = ["--release"] if bcapture_profile == "release" else []
    subprocess.run(["cargo", "build", "--locked", *release], cwd=tree / "tools/bcapture", env=env, check=True)


def run(tree, name, args):
    check = CHECKS[name]
    if check.cargo_test:
        if args:
            raise Refused(f"{name} takes no arguments")
        return run_cargo_test(tree, *check.cargo_test)
    if name == "disk-oracles":
        if len(args) != 1:
            raise Refused("disk-oracles takes one argument, an empty scratch directory")
        if not os.environ.get("BCAPTURE_LINUX_IMAGE", "").startswith("sha256:"):
            raise Refused("disk-oracles needs BCAPTURE_LINUX_IMAGE set to the image's sha256: ID")
        build(tree, ["mkfs-fat", "mke2fs", "sfdisk"], "release")
        argv = [sys.executable, "userland/disk_oracles.py", str(Path(args[0]).resolve())]
    else:
        if args:
            raise Refused(f"{name} takes no arguments")
        build(tree, ["zic", "zdump"], "debug")
        (tree / "target").mkdir(exist_ok=True)
        argv = [sys.executable, "userland/zic/check_tzdata.py"]
    return subprocess.run(argv, cwd=tree, env=child_env()).returncode


def main(argv):
    if not argv or argv[0] not in ("fetch", "path", "list", "run"):
        sys.exit(__doc__)
    command, args = argv[0], argv[1:]
    if command == "list":
        commit, _ = pin()
        print(f"Wonderland-owned checks, run in Wonderland at {commit[:12]} by `run CHECK`:")
        for name, check in CHECKS.items():
            print(f"  {name}: {check.covers} (reads {check.reads})"
                  + (f"; needs {check.needs}" if check.needs else "")
                  + ("; scripts/host-checks.py runs it as wonderland:" + name if check.cargo_test else ""))
        return 0
    commit, repository = pin()
    cache = cache_dir()
    if command == "fetch":
        print(fetch(cache, commit, repository))
        return 0
    tree = verified_tree(cache, commit)
    if command == "path":
        print(tree)
        return 0
    if not args or args[0] not in CHECKS:
        raise Refused(f"run takes one of: {', '.join(CHECKS)}")
    return run(tree, args[0], args[1:])


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv[1:]))
    except Refused as error:
        sys.exit(f"wonderland-tree: {error}")
    except subprocess.CalledProcessError as error:
        detail = (error.stderr or "").strip() if isinstance(error.stderr, str) else ""
        sys.exit(f"wonderland-tree: {' '.join(map(str, error.cmd))} exited {error.returncode}"
                 + (f": {detail}" if detail else ""))
