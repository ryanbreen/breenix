#!/usr/bin/env python3
"""Turn `cargo build --message-format=json` output into rustc --extern arguments.

Reads Cargo's JSON messages on stdin and prints one `name=/path/lib.rlib` line
for each crate tools/structure-deps/Cargo.toml depends on. Exits 1 when any of
them is missing, so scripts/run-structure-tests.sh never passes a partial set.
"""
import json
import sys

WANTED = ("syn", "quote", "proc_macro2", "libjson", "libpixcheck")


def main() -> int:
    found = {}
    for line in sys.stdin:
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            message = json.loads(line)
        except ValueError:
            continue
        if message.get("reason") != "compiler-artifact":
            continue
        name = message.get("target", {}).get("name")
        if name not in WANTED:
            continue
        for path in message.get("filenames", []):
            if path.endswith(".rlib"):
                found[name] = path
    missing = [name for name in WANTED if name not in found]
    if missing:
        print("structure-deps: cargo built no rlib for " + ", ".join(missing), file=sys.stderr)
        return 1
    for name in WANTED:
        print(f"{name}={found[name]}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
