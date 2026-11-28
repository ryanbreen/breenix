"""Exercise Gus Kit's renderer with recorded GPU primitives and exact picker pixels."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("guskit_paint", test_args=("picker_pixels",)))
