"""Native tree checks where the GNU find and checksum tools are unavailable."""
import hashlib
import os
from pathlib import Path
import stat
import sys


def stamp(nanoseconds, began, ended):
    if began and Path(began).stat().st_mtime_ns <= nanoseconds <= Path(ended).stat().st_mtime_ns:
        return "now"
    return nanoseconds


def emit(kind, began, ended, path):
    meta = path.lstat()
    children = sorted(path.iterdir(), key=os.fsencode) if stat.S_ISDIR(meta.st_mode) else []
    if kind == "state":
        fields = [meta.st_ino, meta.st_mode, meta.st_size, meta.st_mtime_ns, meta.st_ctime_ns]
    elif kind == "identity":
        fields = [meta.st_nlink, f"{meta.st_dev}:{meta.st_ino}"]
    elif kind == "accessed":
        fields = [stamp(meta.st_atime_ns, began, ended)] if stat.S_ISREG(meta.st_mode) else []
    else:
        # Link permissions follow the umask here and have no effect.
        mode = stat.S_IFLNK if stat.S_ISLNK(meta.st_mode) else meta.st_mode
        fields = [mode, meta.st_nlink, meta.st_uid, meta.st_gid, meta.st_size,
                  stamp(meta.st_mtime_ns, began, ended)]
        if stat.S_ISREG(meta.st_mode):
            fields.append(hashlib.sha256(path.read_bytes()).hexdigest())
        elif stat.S_ISLNK(meta.st_mode):
            fields.append(os.readlink(path))
    if fields:
        fields = [os.fsencode(path), *(os.fsencode(str(f)) for f in fields)]
        sys.stdout.buffer.write(b"\t".join(fields) + b"\0")
    for child in children:
        emit(kind, began, ended, child)


if __name__ == "__main__":
    for name in sys.argv[4:]:
        emit(*sys.argv[1:4], Path(name))
