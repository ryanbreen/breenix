#!/usr/bin/env python3
"""Stub the two places where the persistent launcher can block."""
import os
from pathlib import Path
import shutil
import signal
import sys

run = Path(sys.argv[sys.argv.index('--run-dir') + 1])
if sys.argv[2] == 'build':
    run.mkdir()
    shutil.copyfile(sys.argv[sys.argv.index('--operator-account') + 1], run / 'operator-account')
    os.kill(os.getppid(), int(os.environ['TEST_SIGNAL']))
else:
    (run / 'boot.lock').mkdir()
    print('queued', flush=True)
signal.pause()
