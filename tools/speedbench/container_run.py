"""Shared sandbox for preparation, provenance, and paired rows."""
from pathlib import Path
import subprocess

HERE = Path(__file__).resolve().parent


def command(image, cache, binary=None, settings=None):
    args = ["docker", "run", "--rm", "--pull=never", "--network=none", "--read-only",
            "--cap-drop=ALL", "--security-opt=no-new-privileges", "--user=65534:65534",
            "--tmpfs=/tmp:mode=1777,size=4g", "--tmpfs=/other:mode=1777,size=1g",
            "--workdir=/tmp", "--env=RAYON_NUM_THREADS=8", "--cpus=8",
            "-v", f"{cache}:/inputs:ro", "-v", f"{HERE}:/worker:ro"]
    if binary:
        args.extend(["-v", f"{binary}:/ours/{binary.name}:ro"])
    for key, value in (settings or {}).items():
        args.extend(["--env", f"{key}={value}"])
    return [*args, image, "/usr/bin/nice", "-n", "15"]


def preflight(image, cache):
    args = command(image, cache)
    return subprocess.check_output([*args, "/bin/bash", "/worker/preflight.sh"],
                                   text=True).splitlines()
