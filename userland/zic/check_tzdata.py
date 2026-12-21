"""Compare independent zic and zdump pipelines on the entire pinned release.

Run from the repository root with the debug binaries built, under nice -n 15.
The generated suites and their ORACLE records stay under target.
"""
import hashlib
import json
import os
from pathlib import Path
import struct
import subprocess
import tarfile
import tempfile
import urllib.request

RELEASE = "2025b"
DIGEST = "11810413345fc7805017e27ea9fa4885fd74cd61b2911711ad038f5d28d71474"
REGIONS = "northamerica europe asia africa australasia southamerica antarctica etcetera backward".split()
IMAGE = (Path(__file__).parent / "suite/golden/ORACLE").read_text().split()[1]


def check_slim(suite):
    case = next(c for c in json.loads((suite / "manifest.json").read_text())["cases"]
                if c["id"] == "slim")
    fixture = suite / "fixtures" / (case["fixture"] + ".json")
    leaps, = json.loads(fixture.read_text())["entries"]
    with tempfile.TemporaryDirectory(dir="target") as work:
        (Path(work) / leaps["path"]).write_text(leaps["text"])
        subprocess.run([Path("userland/target/debug/zic").resolve(), *case["argv"]],
                       cwd=work, input=(suite / "inputs/slim.in").read_bytes(), check=True)
        data = (Path(work) / "out/West").read_bytes()

    # The slim file's second header describes its 64-bit block (RFC 8536).
    header = data.index(b"TZif", 4)
    counts = struct.unpack_from(">6I", data, header + 20)
    if counts != (0, 0, 2, 1, 2, 8):
        raise ValueError(f"West: unexpected TZif counts {counts}")
    block = header + 44
    transition = struct.unpack_from(">qBiBBiBB8s", data, block)
    if transition != (1173596400, 1, -18000, 0, 4, -14400, 1, 0, b"WDT\0WST\0"):
        raise ValueError("West: expected the March 2007 transition to WDT")
    records = block + 9 + 2 * 6 + 8  # Transition, two local types, and names.
    if struct.unpack_from(">qiqi", data, records) != (1435708800, 1, 1483228801, 2):
        raise ValueError("West: unexpected leap times or corrections")
    if data[records + 24:] != b"\nWST5WDT,M3.2.0,M11.1.0\n":
        raise ValueError("West: unexpected recurring footer")


def capture(suite, binary, cases):
    (suite / "manifest.json").write_text(json.dumps(dict(
        format=1, program=binary, binary=binary, cases=cases)))
    subprocess.run(["tools/bcapture/target/debug/bcapture", "--linux", suite],
                   env=dict(os.environ, BCAPTURE_LINUX_IMAGE=IMAGE), check=True)
    for case in cases:
        stem = suite / "golden" / case["id"]
        if stem.with_suffix(".status").read_bytes() != b"0\n":
            raise ValueError(stem.with_suffix(".err").read_bytes())


def prepare(work):
    archive = work / "data.tar.gz"
    url = f"https://data.iana.org/time-zones/releases/tzdata{RELEASE}.tar.gz"
    urllib.request.urlretrieve(url, archive)
    if hashlib.sha256(archive.read_bytes()).hexdigest() != DIGEST:
        raise ValueError("unexpected tzdata digest")
    with tarfile.open(archive) as data:
        for region in [*REGIONS, "leapseconds"]:
            (work / region).write_bytes(data.extractfile(region).read())


def compile_zones(root, work, flags, regions=REGIONS):
    suite = work / "compiler"
    (suite / "fixtures").mkdir(parents=True)
    script = Path(__file__).with_name("reference.sh")
    entries = [dict(kind="file", path=p.name, hex=p.read_bytes().hex())
               for p in [script, *(root / region for region in regions), root / "leapseconds"]]
    (suite / "fixtures/data.json").write_text(json.dumps(dict(entries=entries)))
    capture(suite, "bash", [dict(id="zic", source="gnu", fixture="data",
                                 argv=[script.name, *flags, *regions])])
    with tarfile.open(suite / "golden/zic.out") as data:
        return {str(Path(p.name)): data.extractfile(p).read() for p in data if p.isfile()}


def check_late_leaps(root):
    def times(data):
        header = data.index(b"TZif", 4)
        count, = struct.unpack_from(">I", data, header + 32)
        return struct.unpack_from(f">{count}q", data, header + 44)

    # Exercise both the 32-bit cutoff and a leap beyond the usual expansion.
    source = Path(__file__).with_name("suite") / "inputs/slim.in"
    flags = ["-b", "fat", "-L", "leapseconds"]
    for date in ("2037 Dec 31", "2042 Jun 30"):
        work = root / ("late-" + date[:4])
        work.mkdir()
        (work / "zone").write_bytes(source.read_bytes())
        (work / "leapseconds").write_text(
            f"Leap 2015 Jun 30 23:59:60 + S\nLeap {date} 23:59:60 + S\n")
        expected = times(compile_zones(work, work, flags, ["zone"])["West"])
        subprocess.run([Path("userland/target/debug/zic").resolve(), "-d", "out", *flags, "zone"],
                       cwd=work, check=True)
        actual = times((work / "out/West").read_bytes())
        if not expected or actual != expected:
            raise ValueError(f"{date}: got {len(actual)} transitions ending {actual[-1:]}, "
                             f"expected {len(expected)} ending {expected[-1:]}")
        print(f"{date}: {len(actual)} explicit transitions matched", flush=True)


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


def compare(zones, suite, cases, expected):
    errors = []
    lines = 0
    for case in cases:
        key = case["id"]
        result = subprocess.run([Path("userland/target/debug/zdump").resolve(), *case["argv"]],
                                cwd=zones, env=dict(os.environ, TZDIR=".", LC_ALL="C.UTF-8"),
                                capture_output=True)
        for ext, actual in [("out", result.stdout), ("err", result.stderr),
                            ("status", f"{result.returncode}\n".encode())]:
            filename = f"{key}.{ext}"
            golden = (expected / "golden" / filename).read_bytes()
            if ext == "out":
                lines += golden.count(b"\n")
            if (suite / "golden" / filename).read_bytes() != golden:
                errors.append(f"reference reader: {filename}")
            if actual != golden or (ext == "status" and result.returncode):
                (suite / filename).write_bytes(actual)
                errors.append(f"local reader: {filename}")
    if errors:
        raise ValueError(f"zdump mismatches in {suite}: {errors}")
    return lines


def check(root, style, leaps):
    work = root / (style + ("-leaps" if leaps else ""))
    flags = ["-b", style]
    if leaps:
        flags.extend(["-L", "leapseconds"])
    reference = compile_zones(root, work, flags)
    if len(reference) != 597 or not {"America/New_York", "Europe/London", "Australia/Sydney"} <= reference.keys():
        raise ValueError("unexpected reference zone inventory")
    ref = work / "reference"
    for name, data in reference.items():
        path = ref / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    zones = work / "zones"
    subprocess.run([Path("userland/target/debug/zic").resolve(), "-d", zones.resolve(),
                    *flags, *REGIONS], cwd=root, check=True)
    ours = {str(p.relative_to(zones)): p.read_bytes() for p in zones.rglob("*") if p.is_file()}
    if ours.keys() != reference.keys():
        raise ValueError(f"zone inventory differs: {ours.keys() ^ reference.keys()}")
    # Both readers can fall back to the last explicit type, masking a missing footer.
    for name, data in reference.items():
        tail = data.rsplit(b"\n", 2)[-2]
        actual = ours[name].rsplit(b"\n", 2)[-2]
        if actual != tail:
            raise ValueError(f"{name}: unexpected footer {actual!r}, reference {tail!r}")

    # Three verbose histories fit under bcapture's 1 MiB output limit.
    expected = work / "history"
    for files, directory, suite in [(reference, ref, expected), (ours, zones, work / "cross")]:
        cases = capture_dumps(files, suite, 3, [("-v", None)])
        lines = compare(directory, suite, cases, expected)
        print(f"{suite}: both readers, {len(files)} zones, {len(cases)} groups, {lines} lines", flush=True)
    if style == "slim":
        suite = work / "windows"
        windows = capture_dumps(ours, suite, 40, [("-V", "2024,2025"), ("-i", "2049,2051")])
        compare(zones, suite, windows, suite)
        print(f"{suite}: {len(windows)} short comparisons", flush=True)


if __name__ == "__main__":
    Path("target").mkdir(exist_ok=True)
    check_slim(Path(__file__).with_name("suite"))
    root = Path(tempfile.mkdtemp(prefix="tzdata-", dir="target"))
    print(root, flush=True)
    check_late_leaps(root)
    prepare(root)
    for style in ("slim", "fat"):
        for leaps in (False, True):
            check(root, style, leaps)
