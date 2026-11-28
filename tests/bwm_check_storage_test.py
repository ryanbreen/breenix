"""Scene admission prepares capture storage before deferred validation runs."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("bwm_composition", test_args=("scene_admission_reserves_mixed_capture_sizes_before_validation",)))
