"""Bind a cross-built runner to the exact FreeBSD executables it may stage."""
import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from host_safety import linked

target = "x86_64-unknown-freebsd"
packages = sys.argv[1:]
if not packages:
    sys.exit("expected the packages to replay")
selection = ["--manifest-path", str(ROOT / "userland/Cargo.toml")]
for package in packages:
    selection.extend(["-p", package])
runner = ["--manifest-path", str(ROOT / "tools/breplay/Cargo.toml")]
if linked(target, selection) or linked(target, runner):
    sys.exit("refusing FreeBSD packages linked to libbreenix")
# Keep the exact checked binaries beside the manifest. A later build with
# different flags can replace the workspace's shared release executables.
artifacts = Path(os.environ["OUT_DIR"]) / "artifacts"
records = subprocess.check_output([
    "cargo", "build", "--target", target, "--offline", "--locked", "--release",
    "--target-dir", str(artifacts),
    "-j", "8", "--bins", "--message-format=json-render-diagnostics", *selection,
], cwd=ROOT)
found = set()
for record in map(json.loads, records.splitlines()):
    if record.get("executable") and record["target"]["name"] in packages:
        digest = hashlib.sha256(Path(record["executable"]).read_bytes()).hexdigest()
        print(digest, record["target"]["name"])
        found.add(record["target"]["name"])
if found != set(packages):
    sys.exit("missing FreeBSD command artifact")
