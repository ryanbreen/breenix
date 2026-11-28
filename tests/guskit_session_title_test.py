"""Exercise Gus Kit's production registration update on a new session."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("guskit_dispatch", test_args=("session_title_updates_the_registered_window_once_per_new_name",)))
