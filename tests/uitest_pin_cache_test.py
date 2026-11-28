"""Verified file identities survive session forks and invalidate on file changes."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("uitest_pin_cache"))
