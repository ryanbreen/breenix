"""Run production config snapshots and the extracted GUI case boundary on the host."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("ui_config_isolation"))
