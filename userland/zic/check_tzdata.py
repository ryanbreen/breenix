"""Cross-read freshly compiled TZif files with bcapture and Wonderland.

Run from the repository root with the debug binaries built, under nice -n 15.
No database files or generated fixtures are kept in the source tree.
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
REGIONS = "northamerica europe asia africa australasia southamerica antarctica etcetera".split()


def compile_zones(work):
    archive = work / "data.tar.gz"
    url = f"https://data.iana.org/time-zones/releases/tzdata{RELEASE}.tar.gz"
    urllib.request.urlretrieve(url, archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != DIGEST:
        raise ValueError("unexpected tzdata digest")
    with tarfile.open(archive) as data:
        for region in REGIONS:
            (work / region).write_bytes(data.extractfile(region).read())
    zones = work / "zones"
    subprocess.run(["userland/target/debug/zic", "-d", zones,
                    *(work / region for region in REGIONS)], check=True)
    return zones


def compare(zones, suite):
    names = sorted(str(p.relative_to(zones)) for p in zones.rglob("*") if p.is_file())
    if not {"America/New_York", "Europe/London", "Australia/Sydney"} <= set(names):
        raise ValueError("missing regional zones")
    cases = []
    for subdir in ("golden", "inputs", "fixtures"):
        (suite / subdir).mkdir(parents=True)
    for i in range(0, len(names), 40):
        group = names[i:i + 40]
        parents = {str(p) for name in group for p in Path(name).parents if p != Path(".")}
        entries = [dict(kind="directory", path=p) for p in sorted(parents)]
        entries.extend(dict(kind="file", path=name, hex=(zones / name).read_bytes().hex())
                       for name in group)
        fixture = f"zones-{i}"
        (suite / "fixtures" / f"{fixture}.json").write_text(json.dumps(dict(entries=entries)))
        for mode, years in [("-V", "2024,2025"), ("-i", "2049,2051")]:
            key = f"{fixture}-{years[:4]}"
            cases.append(dict(id=key, source="gnu", fixture=fixture, env={"TZDIR": "."},
                              argv=[mode, "-c", years, *group]))
            (suite / "inputs" / f"{key}.in").touch()
    (suite / "manifest.json").write_text(json.dumps(dict(
        format=1, program="zdump", binary="zdump", cases=cases)))
    subprocess.run(["tools/bcapture/target/debug/bcapture", "--linux", suite], check=True)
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
        raise ValueError(f"zdump mismatches: {errors}")
    print(f"{len(names)} zones read identically in {len(cases)} comparisons")


if __name__ == "__main__":
    Path("target").mkdir(exist_ok=True)
    with tempfile.TemporaryDirectory(dir="target") as directory:
        root = Path(directory)
        compare(compile_zones(root), root / "suite")
