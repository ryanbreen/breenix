"""Run the compositor's production buffers through the 660-epoch host workload."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("bwm_composition", test_args=("memory_bound_",)))
