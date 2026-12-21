"""Compare independent zic and zdump pipelines on the entire pinned release.

Run from the repository root with the debug binaries built, under nice -n 15.
The generated suites and their ORACLE records stay under target.
"""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import tarfile
import tempfile
import urllib.request

RELEASE = "2025b"
DIGEST = "11810413345fc7805017e27ea9fa4885fd74cd61b2911711ad038f5d28d71474"
REGIONS = "northamerica europe asia africa australasia southamerica antarctica etcetera backward".split()
IMAGE = (Path(__file__).parent / "suite/golden/ORACLE").read_text().split()[1]


def capture(suite, binary, cases):
    (suite / "manifest.json").write_text(json.dumps(dict(
        format=1, program=binary, binary=binary, cases=cases)))
    subprocess.run(["tools/bcapture/target/debug/bcapture", "--linux", suite],
                   env=dict(os.environ, BCAPTURE_LINUX_IMAGE=IMAGE), check=True)
    for case in cases:
        stem = suite / "golden" / case["id"]
        if stem.with_suffix(".status").read_bytes() != b"0\n":
            raise ValueError(stem.with_suffix(".err").read_bytes())


def compile_zones(work):
    archive = work / "data.tar.gz"
    url = f"https://data.iana.org/time-zones/releases/tzdata{RELEASE}.tar.gz"
    urllib.request.urlretrieve(url, archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != DIGEST:
        raise ValueError("unexpected tzdata digest")
    with tarfile.open(archive) as data:
        for region in REGIONS:
            (work / region).write_bytes(data.extractfile(region).read())
    suite = work / "compiler"
    (suite / "fixtures").mkdir(parents=True)
    script = Path(__file__).with_name("reference.sh")
    entries = [dict(kind="file", path=p.name, hex=p.read_bytes().hex())
               for p in [script, *(work / region for region in REGIONS)]]
    (suite / "fixtures/data.json").write_text(json.dumps(dict(entries=entries)))
    capture(suite, "bash", [dict(id="zic", source="gnu", fixture="data",
                                 argv=[script.name, *REGIONS])])
    with tarfile.open(suite / "golden/zic.out") as data:
        return {str(Path(p.name)): data.extractfile(p).read() for p in data if p.isfile()}


def capture_dumps(files, suite, size, modes):
    names = sorted(files)
    cases = []
    for subdir in ("golden", "inputs", "fixtures"):
        (suite / subdir).mkdir(parents=True)
    for i in range(0, len(names), size):
        group = names[i:i + size]
        parents = {str(p) for name in group for p in Path(name).parents if p != Path(".")}
        entries = [dict(kind="directory", path=p) for p in sorted(parents)]
        entries.extend(dict(kind="file", path=name, hex=files[name].hex()) for name in group)
        fixture = f"zones-{size}-{i}"
        (suite / "fixtures" / f"{fixture}.json").write_text(json.dumps(dict(entries=entries)))
        for mode, years in modes:
            key = f"{fixture}-{years[:4] if years else 'history'}"
            argv = [mode, "-c", years, *group] if years else [mode, *group]
            cases.append(dict(id=key, source="gnu", fixture=fixture,
                              env={"TZDIR": "."}, argv=argv))
            (suite / "inputs" / f"{key}.in").touch()
    capture(suite, "zdump", cases)
    return cases


def compare(zones, suite, cases):
    errors = []
    for case in cases:
        key = case["id"]
        result = subprocess.run([Path("userland/target/debug/zdump").resolve(), *case["argv"]],
                                cwd=zones, env=dict(os.environ, TZDIR=".", LC_ALL="C.UTF-8"),
                                capture_output=True)
        for ext, actual in [("out", result.stdout), ("err", result.stderr),
                            ("status", f"{result.returncode}\n".encode())]:
            golden = (suite / "golden" / f"{key}.{ext}").read_bytes()
            if actual != golden or (ext == "status" and result.returncode):
                (suite / f"{key}.{ext}").write_bytes(actual)
                errors.append(f"{key}.{ext}")
    if errors:
        raise ValueError(f"zdump mismatches in {suite}: {errors}")


if __name__ == "__main__":
    Path("target").mkdir(exist_ok=True)
    root = Path(tempfile.mkdtemp(prefix="tzdata-", dir="target"))
    print(root, flush=True)
    reference = compile_zones(root)
    if len(reference) != 597 or not {"America/New_York", "Europe/London", "Australia/Sydney"} <= reference.keys():
        raise ValueError("unexpected reference zone inventory")
    zones = root / "zones"
    subprocess.run(["userland/target/debug/zic", "-d", zones,
                    *(root / region for region in REGIONS)], check=True)
    ours = {str(p.relative_to(zones)): p.read_bytes() for p in zones.rglob("*") if p.is_file()}
    if ours.keys() != reference.keys():
        raise ValueError(f"zone inventory differs: {ours.keys() ^ reference.keys()}")
    # Three verbose histories fit under bcapture's 1 MiB output limit.
    history = capture_dumps(reference, root / "history", 3, [("-v", None)])
    compare(zones, root / "history", history)
    # Also cross-read our files with the reference reader in both shorter formats.
    windows = capture_dumps(ours, root / "windows", 40, [("-V", "2024,2025"), ("-i", "2049,2051")])
    compare(zones, root / "windows", windows)
    print(f"{len(ours)} zones read identically in {len(history) + len(windows)} comparisons")
