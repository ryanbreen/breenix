#!/usr/bin/env python3
"""Run the stored-frame production modules on the host, without a kernel build."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run('ui_stored_frames'))
