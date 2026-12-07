#!/usr/bin/env python3
"""Time a host-test crate's run and rank its cases by wall time.

Runs `cargo test` for each named crate at 8 test threads with libtest's JSON
report (`--report-time`), then prints the crate's total wall time and its
slowest cases. Writes the per-case rows to --out as JSON when given.

  python3 scripts/host-test-times.py tools/vfs-host-tests [--premerge] [--top 40] [--out f.json]

--premerge sets BREENIX_PREMERGE=1, the pre-merge tier (DEV-300(2)); a crate
without one runs its default set. Builds first with `--no-run` so the timed run
measures tests, not compiles. Run the timed part on a quiet machine (DEV-300(5)).
"""
import argparse
import json
import os
import subprocess
import sys
import time


def cargo(crate, extra):
    return ["nice", "-n", "15", "cargo", "test", "-j", "8", "--no-fail-fast",
            "--manifest-path", f"{crate}/Cargo.toml"] + extra


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("crates", nargs="+")
    ap.add_argument("--premerge", action="store_true")
    ap.add_argument("--top", type=int, default=40)
    ap.add_argument("--out")
    args = ap.parse_args()
    # Both steps share one environment, so the timed run reuses the build.
    env = dict(os.environ, RUSTC_BOOTSTRAP="1")
    env.pop("BREENIX_PREMERGE", None)
    if args.premerge:
        env["BREENIX_PREMERGE"] = "1"
    report = {}
    for crate in args.crates:
        subprocess.run(cargo(crate, ["--no-run"]), check=True, env=env,
                       stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        argv = cargo(crate, ["--", "--test-threads", "8", "-Z", "unstable-options",
                             "--format", "json", "--report-time"])
        start = time.monotonic()
        proc = subprocess.run(argv, capture_output=True, text=True, env=env)
        wall = time.monotonic() - start
        cases, failed = [], []
        for line in proc.stdout.splitlines():
            if not line.startswith("{"):
                continue
            event = json.loads(line)
            if event.get("type") != "test" or event.get("event") not in ("ok", "failed"):
                continue
            cases.append({"name": event["name"], "secs": float(event.get("exec_time", 0.0)), "event": event["event"]})
            if event["event"] == "failed":
                failed.append(event["name"])
                print(f"FAILED {event['name']}:\n{event.get('stdout', '')[-4000:]}", file=sys.stderr)
        cases.sort(key=lambda c: -c["secs"])
        report[crate] = {"wall": wall, "exit": proc.returncode, "cases": cases, "failed": failed}
        print(f"== {crate}: wall {wall:.1f} s, {len(cases)} cases, {len(failed)} failed, exit {proc.returncode}")
        for case in cases[: args.top]:
            print(f"  {case['secs']:8.2f}  {case['name']}")
        for name in failed:
            print(f"  FAILED {name}")
        if proc.returncode and not failed:
            print(proc.stderr[-3000:], file=sys.stderr)
    if args.out:
        with open(args.out, "w") as handle:
            json.dump(report, handle, indent=1)
    sys.exit(1 if any(r["exit"] for r in report.values()) else 0)


if __name__ == "__main__":
    main()
