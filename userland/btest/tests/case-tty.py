"""Run in a disposable python:3.13-alpine container with docker run -t and btest at /btest."""

import json
import os
import pwd
from pathlib import Path
import subprocess
import sys


probe = """
import errno, os
try:
    os.open('/dev/tty', os.O_RDWR)
except OSError as error:
    assert error.errno == errno.ENXIO, error
else:
    raise SystemExit('case inherited the supervisor terminal')
assert os.getsid(0) == os.getpgrp() == os.getpid()
"""

if not Path("/.dockerenv").exists() or not Path("/btest").is_file():
    raise SystemExit("requires a disposable Docker container with /btest")
subprocess.run(["adduser", "-D", "btest"], check=True)
work = Path("/var/lib/btest/work")
work.mkdir(parents=True)

account = pwd.getpwnam("btest")
os.chown(work, account.pw_uid, account.pw_gid)
os.initgroups(account.pw_name, account.pw_gid)
os.setgid(account.pw_gid)
os.setuid(account.pw_uid)
os.close(os.open("/dev/tty", os.O_RDWR))

stage = work / "stage"
(stage / "bin").mkdir(parents=True)
(stage / "bin/python").symlink_to(sys.executable)
golden = stage / "suite/golden"
golden.mkdir(parents=True)
case = {"id": "detached", "argv": ["-c", probe], "source": "manual"}
manifest = {"program": "python", "binary": "python", "format": 1, "cases": [case]}
(stage / "suite/manifest.json").write_text(json.dumps(manifest))
for suffix, content in [("out", ""), ("err", ""), ("status", "0\n")]:
    (golden / f"detached.{suffix}").write_text(content)

result = subprocess.check_output(["/btest", "__case-supervisor", stage, "tty"])
print(result.decode(), end="")
assert json.loads(result)["passed"] == 1
