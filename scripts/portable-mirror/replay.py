#!/usr/bin/env python3
"""Run command suites from this checkout through Breenix's breplay.

    python3 support/replay.py [--linux] [COMMAND ...]

With no command, run each command in core.tsv. The commands run as links to
bu. Linux hosts use a container, and --linux selects it on macOS as well.
The first run fetches and builds breplay from the Breenix commit in
support/BREENIX-COMMIT. BREENIX_REPOSITORY names another place to fetch it
from, and BCAPTURE_LINUX_IMAGE an existing container image ID.
"""

import argparse
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tomllib


ROOT = Path(__file__).resolve().parents[1]
# breplay's macOS guard rebuilds the command from its own tree, so that tree's
# userland becomes a link to this checkout once breplay is built.
BREENIX = ROOT / "target/breenix"
USERLAND = BREENIX / "userland"
RECORDS = ROOT / "target/replay"
URL = "https://github.com/ryanbreen/breenix"
# Cargo looks up each .gitignore above a package, including those not checked out.
NEEDED = [".gitignore", "/userland/", "/libs/", "/tools/breplay/", "/tools/bcapture/linux.Dockerfile",
          "/scripts/host_safety.py", "/scripts/host_safety.sh"]


def run(*args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def build(manifest, package, target):
    # breplay's macOS guard asks Cargo for the same artifact, so use the environment.
    output = ROOT / "target"
    os.environ["CARGO_TARGET_DIR"] = str(output)
    flags = ["--target", target] if target else []
    run("cargo", "build", "--release", "--locked", "--offline",
        "--manifest-path", manifest, "-p", package, *flags, cwd=ROOT)
    return output / (target or "") / "release" / package


def runner(target):
    commit = (ROOT / "support/BREENIX-COMMIT").read_text().strip()
    ready = BREENIX / f"ready-{target or 'native'}"
    breplay = ROOT / "target" / (target or "") / "release/breplay"
    if not breplay.is_file() or not ready.exists() or ready.read_text() != commit:
        shutil.rmtree(BREENIX, ignore_errors=True)
        BREENIX.mkdir(parents=True)
        # Fetch the needed paths alone. Checkout reads their blobs from the remote.
        run("git", "init", "-q", cwd=BREENIX)
        run("git", "remote", "add", "origin", os.environ.get("BREENIX_REPOSITORY", URL), cwd=BREENIX)
        run("git", "sparse-checkout", "set", "--no-cone", *NEEDED, cwd=BREENIX)
        run("git", "fetch", "-q", "--depth=1", "--filter=blob:none", "origin", commit, cwd=BREENIX)
        run("git", "checkout", "-q", "--detach", commit, cwd=BREENIX)
        build(BREENIX / "tools/breplay/Cargo.toml", "breplay", target)
        USERLAND.rename(BREENIX / "userland-upstream")
        USERLAND.symlink_to(ROOT)
        ready.write_text(commit)
    return breplay


def image():
    if pinned := os.environ.get("BCAPTURE_LINUX_IMAGE"):
        return pinned
    with (BREENIX / "tools/bcapture/linux.Dockerfile").open() as file:
        return subprocess.check_output(["docker", "build", "-q", "-"], stdin=file, text=True).strip()


def docker(image, breplay, bu):
    command = ["docker", "run", "--rm", "--pull=never", "--network=none", "--read-only",
               "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user=65534:65534",
               "--tmpfs=/tmp:exec,mode=1777", "--volume", f"{breplay}:/breplay:ro",
               "--volume", f"{bu}:/bu:ro", "--volume", f"{ROOT}:/wonderland:ro",
               image, "/usr/bin/nice", "-n", "15", "/breplay", "--package", "bu", "/bu"]
    return lambda name: [*command, f"/wonderland/{name}/suite", "/tmp/work"]


def check(name, result):
    """Return the record, or None for a suite that did not account for its cases."""
    try:
        expected = []
        for case in json.loads((ROOT / name / "suite/manifest.json").read_bytes())["cases"]:
            # breplay numbers the cases that a fuzz row expands to.
            count = case["fuzz"]["count"] if "fuzz" in case else None
            expected += [case["id"]] if count is None else [f"{case['id']}-{i}" for i in range(count)]
        record = json.loads(result.stdout)
        cases = [case["status"] for case in record["cases"]]
        counts = [cases.count(status) for status in ("pass", "fail", "unsupported")]
        # Exit 1 reports a failed or unsupported case. A refused file name is
        # unsupported with exit 0. Any other exit is a setup or process error.
        if (expected and [case["id"] for case in record["cases"]] == expected
                and sum(counts) == len(cases)
                and counts == [record[key] for key in ("passed", "failed", "unsupported")]
                and (result.returncode == 0 and not counts[1]
                     or result.returncode == 1 and counts[0] < len(cases))):
            return record
    except (OSError, ValueError, KeyError, TypeError):
        pass
    print(f"{name}: no complete record (breplay exit {result.returncode})")
    return None


def main():
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--linux", action="store_true", help="use the Linux container")
    parser.add_argument("commands", nargs="*", metavar="COMMAND")
    args = parser.parse_args()
    core = [line for line in (ROOT / "core.tsv").read_text().splitlines()
            if line and not line.startswith("#") and "/" not in line]
    if unknown := set(args.commands) - set(core):
        parser.error(f"not in core.tsv: {', '.join(sorted(unknown))}")

    # breplay's tree carries its own toolchain file. Use this checkout's pin.
    pin = tomllib.loads((ROOT / "rust-toolchain.toml").read_text())
    os.environ["RUSTUP_TOOLCHAIN"] = pin["toolchain"]["channel"]
    if args.linux or sys.platform == "linux":
        machine = subprocess.check_output(
            ["docker", "version", "--format", "{{.Server.Arch}}"], text=True).strip()
        target = {"amd64": "x86_64", "arm64": "aarch64"}[machine] + "-unknown-linux-musl"
        os.environ[f"CARGO_TARGET_{target.upper().replace('-', '_')}_LINKER"] = "rust-lld"
        breplay = runner(target)
        bu = build(USERLAND / "Cargo.toml", "bu", target)
        command = docker(image(), breplay, bu)
    else:
        breplay = runner(None)
        bu = build(USERLAND / "Cargo.toml", "bu", None)
        def command(name):
            return [breplay, "--package", "bu", bu, ROOT / name / "suite", RECORDS / "work"]

    shutil.rmtree(RECORDS, ignore_errors=True)
    RECORDS.mkdir(parents=True)
    totals = dict.fromkeys(("passed", "failed", "unsupported"), 0)
    bad = []
    for name in args.commands or core:
        # One at a time: Linux counts the case process limit per user.
        result = subprocess.run(command(name), cwd=ROOT, stdout=subprocess.PIPE)
        (RECORDS / f"{name}.json").write_bytes(result.stdout)
        record = check(name, result)
        if record is None or record["failed"]:
            bad.append(name)
        if record:
            for key in totals:
                totals[key] += record[key]
            for case in record["cases"]:
                if case["status"] != "pass":
                    print(f"{name} {case['id']}: {case['status']}: {case['detail']}")
    print(" ".join(f"{count} {key}" for key, count in totals.items()))
    if bad:
        sys.exit(f"failed suites: {' '.join(bad)}")


if __name__ == "__main__":
    main()
