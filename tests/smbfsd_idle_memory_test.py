"""Run the UFS daemon's production request loop and allocator cache on the host."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("smbfsd_idle_memory"))
