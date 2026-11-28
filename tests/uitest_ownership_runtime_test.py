"""Execute the production reap path with a compositor exit, without a guest."""
from ui_host_check import run

if __name__ == "__main__":
    raise SystemExit(run("uitest_ownership_runtime"))
