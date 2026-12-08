#!/usr/bin/env python3
"""Run a command holding an exclusive lock on a file, with the file named in the environment.

  build-lock.py LOCK_FILE ENV_NAME COMMAND [ARGUMENT ...]

The command runs with ENV_NAME set to LOCK_FILE (made absolute) and the lock's descriptor inherited, so the
lock lasts as long as the command and its children, and ends when the last of them exits,
however it exits. A script re-runs itself through this when ENV_NAME does not already name
LOCK_FILE, so a nested run of the same script does not wait for its own parent.

macOS has no flock(1); this is the same lock (flock(2)) on both hosts.
"""
import fcntl
import os
import stat
import sys


def main():
    if len(sys.argv) < 4:
        sys.exit(__doc__.strip().splitlines()[2].strip())
    path, name, command = sys.argv[1], sys.argv[2], sys.argv[3:]
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    fd = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW, 0o600)
    info = os.fstat(fd)
    if not stat.S_ISREG(info.st_mode) or info.st_uid != os.getuid() or info.st_nlink != 1:
        sys.exit(f'build-lock: unsafe lock file {path}')
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        print(f'build-lock: waiting for another build holding {path}', file=sys.stderr, flush=True)
        fcntl.flock(fd, fcntl.LOCK_EX)
    os.set_inheritable(fd, True)
    # Absolute, so a child that changes directory still names this file.
    os.environ[name] = os.path.abspath(path)
    os.execvp(command[0], command)


if __name__ == '__main__':
    main()
