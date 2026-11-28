"""Exercise the compositor input drain and count page-backed allocations."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("bwm_input_buffer"))
