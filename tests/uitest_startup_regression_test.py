"""Force closed-before-startup control and invisible registered kiosk windows."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("uitest_startup_regression"))
