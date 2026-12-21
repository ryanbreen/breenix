"""Run in the bcapture Linux image with the release directory mounted at /ours."""

import os
from pathlib import Path
import resource
import subprocess
import tempfile


def write(*args):
    pid = os.posix_spawn("/ours/zip", ["zip", "-q", *args], os.environ)
    _, status, usage = os.wait4(pid, 0)
    print(args, "peak RSS", usage.ru_maxrss, "KiB", flush=True)
    if status:
        raise RuntimeError(f"zip failed with wait status {status}")


def verify(archive, *members):
    for reader in ("/usr/bin/unzip", "/ours/unzip"):
        with subprocess.Popen([reader, "-p", archive], stdout=subprocess.PIPE) as p:
            for member in members:
                with open(member, "rb") as expected:
                    while chunk := expected.read(1 << 20):
                        if p.stdout.read(len(chunk)) != chunk:
                            raise ValueError(f"{reader} differs in {member}")
            if p.stdout.read(1) or p.wait():
                raise ValueError(f"{reader} failed on {archive}")
        print(reader, archive, "OK", flush=True)


with tempfile.TemporaryDirectory() as root:
    os.chdir(root)
    resource.setrlimit(resource.RLIMIT_AS, (64 << 20, 64 << 20))
    for size in (256 << 20, (1 << 32) + 17):
        with open("sparse", "wb") as f:
            f.seek(size - 4)
            f.write(b"end\xff")
        write("out.zip", "sparse")
        verify("out.zip", "sparse")
    # Copy the ZIP64 payload unchanged and append an uncompressed member.
    Path("tail").write_bytes(b"\x00\xfe" * 65537)
    write("-0", "out.zip", "tail")
    verify("out.zip", "sparse", "tail")
