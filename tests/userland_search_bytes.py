"""Capture with --capture PATH_TO_BCAPTURE or compare PATH_TO_BIN_DIR on Linux."""
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).with_name("search-bytes")
# Docker argv and the suite JSON are Unicode. Use bcapture's Debian xargs
# as a NUL transport to exec the oracle in its private, byte-safe tmpfs.
DRIVER = r"""name=$1
shift
printf '%s\n' "$name" > "$name"
printf '%s\n' "$name" > data
printf '%s\0' "$name" > roots
exec "$@"
"""


def cases():
    for byte, tag in [(b"\xff", "ff"), (b"\xe9", "e9")]:
        name = b"caf" + byte
        for cmd in ("grep", "egrep", "fgrep", "find", "xargs"):
            if cmd == "find":
                rows = [[b"data", b"-printf", name + b":%f\\n"], [name],
                        [b"-files0-from", b"roots", b"-print0"]]
            elif cmd == "xargs":
                rows = [[b"-a", b"data", b"echo", name], [b"-a", name],
                        [b"-a", b"data", b"-t", b"echo"]]
            else:
                pat = name if cmd == "fgrep" else name + b"$"
                rows = [[b"-a", pat, b"data"], [b"-aH", b"caf", name],
                        [b"-a", b"caf", b"data"]]
            for kind, args in zip(("arg", "file", "input"), rows):
                yield f"{cmd}-{kind}-{tag}", name, cmd, args
    for n in (2, 3):
        name = "é".encode() + b"\xff"
        yield f"find-width-{n}", name, "find", [name, b"-name", b"?" * n]


def capture(tool):
    with tempfile.TemporaryDirectory() as tmp:
        d = Path(tmp)
        (d / "inputs").mkdir()
        (d / "fixtures").mkdir()
        (d / "fixtures/raw.json").write_text(json.dumps({"entries": [
            {"kind": "file", "path": "run", "text": DRIVER}]}))
        rows = []
        for key, name, cmd, args in cases():
            rows.append(dict(id=key, source="gnu", fixture="raw", argv=["-0", "sh", "run"]))
            (d / "inputs" / (key + ".in")).write_bytes(
                b"\0".join([name, cmd.encode(), *args]) + b"\0")
        (d / "manifest.json").write_text(json.dumps(dict(
            format=1, program="xargs", binary="xargs", cases=rows)))
        subprocess.run([tool, "--debian", d], check=True)
        golden = d / "golden"
        results = {}
        for row in rows:
            key = row["id"]
            status = int((golden / (key + ".status")).read_text())
            if status:
                raise ValueError(f"oracle did not succeed for {key}: {status}")
            results[key] = [(golden / (key + "." + ext)).read_bytes().hex()
                            for ext in ("out", "err")]
        ROOT.mkdir(exist_ok=True)
        (ROOT / "golden.json").write_text(json.dumps(results, indent=2) + "\n")
        (ROOT / "ORACLE").write_bytes((golden / "ORACLE").read_bytes())


def check(bins):
    golden = json.loads((ROOT / "golden.json").read_text())
    failures = 0
    for key, name, cmd, args in cases():
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "run").write_text(DRIVER)
            p = subprocess.run(["sh", "run", name, bins / cmd, *args], cwd=d,
                               env=dict(PATH="/usr/bin:/bin", LC_ALL="C.UTF-8", TZ="UTC"),
                               capture_output=True)
            if p.returncode or [p.stdout.hex(), p.stderr.hex()] != golden[key]:
                failures += 1
                print(key, p.returncode, p.stdout, p.stderr, golden[key])
    print(f"{len(golden) - failures}/{len(golden)} byte comparisons passed")
    sys.exit(bool(failures))


if __name__ == "__main__":
    if sys.argv[1] == "--capture":
        capture(sys.argv[2])
    else:
        check(Path(sys.argv[1]).resolve())
