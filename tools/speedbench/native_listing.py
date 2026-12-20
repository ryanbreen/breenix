"""Native tree checks where the GNU find and checksum tools are unavailable."""
import hashlib
import os
from pathlib import Path
import stat
import sys


def emit(path, mtime):
    meta = path.lstat()
    fields = [os.fsencode(path), str(meta.st_mode).encode(), str(meta.st_size).encode()]
    if mtime:
        fields.append(str(meta.st_mtime_ns).encode())
    if stat.S_ISREG(meta.st_mode):
        fields.append(hashlib.sha256(path.read_bytes()).hexdigest().encode())
    elif stat.S_ISLNK(meta.st_mode):
        fields.append(os.readlink(os.fsencode(path)))
    sys.stdout.buffer.write(b"\0".join(fields) + b"\0")
    if stat.S_ISDIR(meta.st_mode):
        for child in sorted(path.iterdir(), key=os.fsencode):
            emit(child, mtime)


if __name__ == "__main__":
    for name in sys.argv[2:]:
        emit(Path(name), sys.argv[1] == "mtime")
