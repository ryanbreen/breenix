"""Count the production renderer's primitives on a busy drawing and pointer preview."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("guskit_paint", test_args=("canvas_redraw",)))
