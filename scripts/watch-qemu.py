#!/usr/bin/env python3
"""Run QEMU until it exits, serial goes idle, a fatal occurs, or a suite finishes."""

import argparse
import codecs
import json
from pathlib import Path
import os
import re
import runpy
import signal
import subprocess
import time

WallClockCheck = runpy.run_path(str(Path(__file__).with_name("wall_clock.py")))["WallClockCheck"]
BootProgress = runpy.run_path(str(Path(__file__).with_name("boot_progress.py")))["BootProgress"]

ROOT = Path(__file__).resolve().parents[1]
DONE = runpy.run_path(str(ROOT / "scripts/wait-boot-done.py"))
VERDICT = runpy.run_path(str(ROOT / "scripts/suite-verdict.py"))
SEQUENCE = runpy.run_path(str(ROOT / "scripts/suite-sequence.py"))
TOOLCHAIN = runpy.run_path(str(ROOT / "scripts/metal/toolchain_evidence.py"))


def stop(process):
    if process.poll() is None:
        process.terminate()
        try:
            process.wait(timeout=5)
        except subprocess.TimeoutExpired:
            process.kill()
    process.wait()


# Modes that print a completion record. Their kernels keep logging after it (the
# periodic census), so the idle timer alone would leave a finished VM running.
COMPLETING_MODES = ("suite", "probe", "tests", "program")


def label(mode, suite):
    if mode == "suite" and "," in suite:
        return f"Suites {suite}"
    return f"Suite {suite}" if mode == "suite" else "Boot probe" if mode == "probe" else "Testing boot"


def deadline_for_suite(default, deadlines, suites, index):
    return deadlines.get(suites[min(index, len(suites) - 1)], default)


def watch(process, serial, mode, suite, idle_exit, gate_timeout, suite_hold, clock, only=None,
          until_desktop_ready=False, suite_deadlines=None):
    suite_deadlines = suite_deadlines or {}
    suites = suite.split(",")
    gate_timeout_current = deadline_for_suite(gate_timeout, suite_deadlines, suites, 0)
    progress = BootProgress(serial)
    desktop_stages = []
    if until_desktop_ready:
        catalog = json.loads((ROOT / "docs/boot-path.json").read_text())
        desktop_stages = [set(stage["marker"].split("|"))
                          for milestone in catalog["milestones"]
                          if milestone["id"] in ("first-userspace", "runtimes")
                          for stage in milestone["stages"]["desktop"]]
    last_size = 0
    started = last_output = time.monotonic()
    boundaries = 0
    done_at = None
    text = ""
    decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
    while process.poll() is None:
        now = time.monotonic()
        try:
            size = serial.stat().st_size
        except FileNotFoundError:
            size = 0
        if size != last_size:
            if size < last_size:
                last_size = 0
                text = ""
                decoder.reset()
            with serial.open("rb") as source:
                source.seek(last_size)
                data = source.read()
            last_size += len(data)
            last_output = now
            text += decoder.decode(data)
            progress.observe(text)
            if until_desktop_ready:
                fatal = DONE["completion"](text, "desktop", "")
                failed = next((line for line in text.splitlines()
                               if re.search(r"\[bwm\].*\bFAILED\b", line)), None)
                if fatal or failed:
                    print(f"FAIL: {fatal[1] if fatal else failed}", flush=True)
                    return "fatal"
                if all(stage & progress.stages for stage in desktop_stages):
                    print("PASS: desktop ready; stopping the VM", flush=True)
                    return "done"
            if mode in COMPLETING_MODES:
                clock.observe(text)
                if mode == "suite" and "," in suite and SEQUENCE["boundaries"](text) > boundaries:
                    boundaries, started = SEQUENCE["boundaries"](text), now
                    if suite_deadlines:
                        for line in reversed(SEQUENCE["lines"](text)):
                            match = re.fullmatch(r"SUITE (\S+) START cases=\d+", line)
                            if match and match[1] in suites:
                                gate_timeout_current = suite_deadlines.get(match[1], gate_timeout)
                                break
                result = DONE["completion"](text, mode, suite, only)
                if result is not None:
                    if result[1].startswith("fatal kernel output:"):
                        print(f"FAIL: {result[1]}", flush=True)
                        return "fatal"
                    if result[1].startswith("suite runner failed:"):
                        print(f"FAIL: {result[1]}", flush=True)
                        return "runner-failed"
                    if not result[0] and DONE["setup_failure"]((result[1],), suites):
                        print(f"FAIL: {result[1]}", flush=True)
                        return "setup-failed"
                    if done_at is None:
                        done_at = now
                        print(f"==> {label(mode, suite)} DONE observed; holding the final screen", flush=True)
        # Match the x86 gate's render delay and configurable panel hold, while
        # continuing to observe fatal output and additional completion records.
        if done_at is not None:
            if now - done_at >= 2 + suite_hold:
                print(f"==> {label(mode, suite)} completed; stopping the VM", flush=True)
                return "done"
        elif mode in COMPLETING_MODES and progress.stalled():
            progress.record()
            return "stalled"
        elif (mode == "suite" or until_desktop_ready) and gate_timeout_current > 0 and now - started >= gate_timeout_current:
            expected = "desktop-ready" if until_desktop_ready else "suite DONE"
            print(f"==> No {expected} within {gate_timeout_current:g}s; stopping the VM", flush=True)
            return "deadline"
        elif not until_desktop_ready and idle_exit > 0 and now - last_output >= idle_exit:
            print(f"==> No serial output for {idle_exit:g}s; stopping the VM", flush=True)
            return "idle"
        time.sleep(0.2)
    if until_desktop_ready:
        return "cancelled"
    if mode not in COMPLETING_MODES:
        return "exit"
    # An operator quit (monitor, window, or signal) must not reboot the guest.
    # A fatal guest record still identifies a guest death if QEMU exited first.
    text = serial.read_bytes().decode("utf-8", errors="replace") if serial.exists() else ""
    result = DONE["completion"](text, mode, suite, only) if mode in COMPLETING_MODES else None
    if result and not result[0] and DONE["setup_failure"]((result[1],), suites):
        print(f"FAIL: {result[1]}", flush=True)
        return "setup-failed"
    if process.returncode >= 0 and result and result[1].startswith("fatal kernel output:"):
        return "fatal"
    if process.returncode >= 0 and result and result[1].startswith("suite runner failed:"):
        print(f"FAIL: {result[1]}", flush=True)
        return "runner-failed"
    if process.returncode == 0 and mode == "suite":
        # Standalone init powers off after its final READY, following DONE and
        # MEMORY. A sequence ends with its own DONE instead.
        lines = [line.rstrip("\r") for line in text.split("\n")[:-1]]
        ready = f"SUITE_SEQUENCE READY {suite}"
        done = next((i for i, line in enumerate(lines) if line.startswith(f"SUITE {suite} DONE ")), -1)
        memory = next((i for i, line in enumerate(lines) if line.startswith(
            (f"SUITE {suite} MEMORY reclaimed=", f"SUITE {suite} ERROR "))), -1)
        error = next((i for i, line in enumerate(lines) if line.startswith(f"SUITE {suite} ERROR ")), -1)
        if (("," in suite and result) or
                (ready in lines and ((result and 0 <= done < memory < lines.index(ready)) or
                                     0 <= error < lines.index(ready)))):
            clock.observe(text)
            return "done"
    return "cancelled"


def milestone_scope(suites, milestone):
    path = json.loads((ROOT / "docs/efforts/path.json").read_text())
    for effort in path["efforts"]:
        for item in effort["milestones"]:
            if effort["id"] + "/" + item["id"] == milestone:
                suite = item["measure"].get("suite")
                if suite in suites:
                    return suite, VERDICT["milestone_categories"](path, milestone, suite)
                raise ValueError(f"{milestone} does not measure a selected suite")
    raise ValueError(f"unknown milestone {milestone}")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--serial", type=Path, required=True)
    parser.add_argument("--mode", required=True)
    parser.add_argument("--suite", default="")
    parser.add_argument("--case", default="", dest="only")
    parser.add_argument("--idle-exit", type=float, default=300)
    parser.add_argument("--gate-timeout", type=float, default=1800)
    parser.add_argument("--suite-deadlines", type=json.loads, default={})
    parser.add_argument("--suite-hold", type=float, default=float(os.environ.get("BREENIX_SUITE_HOLD", "5")))
    parser.add_argument("--until-desktop-ready", action="store_true")
    parser.add_argument("--disk")
    parser.add_argument("--milestone")
    parser.add_argument("--commit")
    parser.add_argument("--toolchain-build", type=Path)
    parser.add_argument("command", nargs=argparse.REMAINDER)
    args = parser.parse_args()
    if args.idle_exit < 0 or args.gate_timeout <= 0 or args.suite_hold < 0:
        parser.error("idle exit and suite hold must be nonnegative; gate timeout must be positive")
    if args.until_desktop_ready and args.mode != "desktop":
        parser.error("--until-desktop-ready requires desktop mode")
    suites = args.suite.split(",")
    if (not isinstance(args.suite_deadlines, dict) or
            any(name not in suites or isinstance(value, bool) or not isinstance(value, (int, float)) or value <= 0
                for name, value in args.suite_deadlines.items())):
        parser.error("suite deadlines must map selected suites to positive seconds")
    scoped, categories, toolchain_build = None, None, None
    if args.milestone and (args.mode != "suite" or args.only or not args.commit):
        parser.error("--milestone needs a full suite boot and its commit")
    if args.commit:
        current = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True).strip()
        if args.commit != current or not re.fullmatch(r"[0-9a-f]{40}", args.commit):
            parser.error("verdict commit differs from the checkout")
    try:
        if args.milestone:
            scoped, categories = milestone_scope(suites, args.milestone)
        if args.mode == "suite" and "toolchain" in suites and not args.only:
            if not args.toolchain_build:
                raise ValueError("toolchain verdict needs the retained image build record")
            toolchain_build = json.loads(args.toolchain_build.read_text())
            TOOLCHAIN["build_identity"](toolchain_build, args.commit, "aarch64")
    except (OSError, ValueError) as error:
        parser.error(str(error))
    command = args.command[1:] if args.command[:1] == ["--"] else args.command
    if not command:
        parser.error("a QEMU command is required after --")

    # Cleanup is synchronous, including signals sent only to this watcher.
    def interrupted(signum, frame):
        raise SystemExit(128 + signum)

    for signum in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(signum, interrupted)
    clock = WallClockCheck(args.serial)
    process = subprocess.Popen(command)
    try:
        reason = watch(process, args.serial, args.mode, args.suite, args.idle_exit,
                       args.gate_timeout, args.suite_hold, clock, args.only, args.until_desktop_ready,
                       args.suite_deadlines)
    finally:
        stop(process)
    if args.until_desktop_ready:
        if reason != "done":
            print(f"FAIL: desktop did not become ready ({reason})", flush=True)
        return 0 if reason == "done" else 1
    if reason == "cancelled":
        print("==> QEMU exited; operator cancellation stops suite collection", flush=True)
        return 128 - process.returncode if process.returncode < 0 else 130
    clock_ok = True
    if args.mode in COMPLETING_MODES:
        clock_ok, clock_reason = clock.verdict()
        print(clock_reason, flush=True)
    if args.milestone:
        current = subprocess.check_output(["git", "-C", str(ROOT), "rev-parse", "HEAD"], text=True).strip()
        dirty = subprocess.check_output(["git", "-C", str(ROOT), "status", "--porcelain"], text=True)
        if current != args.commit or dirty:
            print("FAIL: checkout changed during milestone boot", flush=True)
            return 1
        print(f"==> Milestone {args.milestone} commit={args.commit}", flush=True)
    if toolchain_build is not None:
        try:
            TOOLCHAIN["verify_sysroot"](args.serial.read_text(errors="replace"), toolchain_build, args.commit, "aarch64")
        except (OSError, ValueError) as error:
            print(f"FAIL: {error}", flush=True)
            return 1
    if args.mode == "suite" and "," in args.suite:
        # Each suite's result, whether the sequence finished or the boot was stopped part way.
        milestones = {scoped: args.milestone} if scoped else None
        ok, rows = SEQUENCE["score"](suites, args.serial, [args.serial], args.disk,
                                    milestones=milestones, arch="aarch64")
        for suite, status, detail in rows:
            print(f"{status} {suite}: {detail}", flush=True)
        passed = sum(status == "PASS" for _, status, _ in rows)
        print(f"{'PASS' if ok else 'FAIL'}: {passed} of {len(rows)} suites passed", flush=True)
        if reason in ("stalled", "deadline", "idle"):
            return 124
        return 0 if ok and clock_ok and reason == "done" else 1
    if reason == "stalled":
        return 124
    if reason in ("fatal", "setup-failed", "runner-failed"):
        return 1
    if args.mode in ("probe", "tests", "program"):
        serial = args.serial.read_bytes().decode("utf-8", errors="replace") if args.serial.exists() else ""
        result = DONE["completion"](serial, args.mode, args.suite, args.only)
        print(f"{'PASS' if result and result[0] else 'FAIL'}: {result[1] if result else 'no completion record'}", flush=True)
        return 0 if result and result[0] and clock_ok else 1
    if args.mode == "suite":
        serial = args.serial.read_bytes().decode("utf-8", errors="replace") if args.serial.exists() else ""
        result = DONE["completion"](serial, args.mode, args.suite, args.only,
                                    allow_failed_cases=categories is not None)
        if result is None:
            print(f"FAIL: no complete SUITE {args.suite} DONE before {reason}", flush=True)
            return 1
        if not result[0]:
            print(f"FAIL: {result[1]}", flush=True)
            return 1
        manifest = json.loads((ROOT / f"docs/suites/{args.suite}.json").read_text())
        uploads = Path(str(args.serial) + ".evidence") if args.suite == "ui-testing" else None
        ok, detail = VERDICT["verdict"](manifest, args.serial, [args.serial], only=args.only,
                                        categories=categories, disk=args.disk, uploads=uploads, arch="aarch64")
        if ok and not args.only:
            ok, disk_detail = VERDICT["disk_verdict"](manifest.get("diskChecks", []), args.disk)
            if disk_detail:
                detail += f"; {disk_detail}"
        print(f"{'PASS' if ok else 'FAIL'}: {detail}", flush=True)
        return 0 if ok and clock_ok and reason == "done" else 1
    if reason == "idle":
        return 0
    return process.returncode if process.returncode >= 0 else 128 - process.returncode


if __name__ == "__main__":
    raise SystemExit(main())
