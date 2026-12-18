"""Store a breplay result from stdin, or convert a saved btest summary."""
import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
CACHE = Path.home() / "Library/Caches/breenix-wonderland/records"
COMMIT = r"[0-9a-f]{40}"
REASONS = ("privileged", "keyboard", "clock", "console", "host lacks the facility")
CASE_FIELDS = ["command", "case", "status", "reason", "origin"]


@dataclass(frozen=True)
class Inventory:
    daily: frozenset
    full: frozenset
    totals: tuple


def inventories():
    result = {}
    for line in (ROOT / "tools/breplay/options.tsv").read_text().splitlines():
        if line.startswith("#"):
            continue
        commands, d, f, daily, groups = line.split("\t")
        names = frozenset(daily.split()) - {"-"}
        full = frozenset(g.rstrip(":?").split(",")[0] for g in groups.split() if g != "-")
        for command in commands.split(","):
            if not names <= full or command in result:
                raise ValueError(f"invalid option inventory for {command}")
            result[command] = Inventory(names, full, (int(d), int(f)))
    return result


OPTIONS = inventories()


def coverage(command, cases, by_case):
    """Only successful comparisons of eligible case arguments count."""
    inventory = OPTIONS[command]
    if not isinstance(by_case, dict) or by_case.keys() != cases.keys():
        raise ValueError("option evidence does not match the cases")
    passed = set()
    for case, names in by_case.items():
        if not isinstance(names, list) or names != sorted(set(names)) or not set(names) <= inventory.full:
            raise ValueError("invalid option names")
        if cases[case][0] == "pass":
            passed.update(names)
    return {"by_case": by_case, "daily": sorted(passed & inventory.daily), "full": sorted(passed)}


def directory(commit, host, arch, form):
    if not re.fullmatch(COMMIT, commit) or host not in ("macos", "linux", "freebsd", "breenix"):
        raise ValueError("invalid commit or host")
    if arch not in ("aarch64", "x86_64") or form not in ("bu", "individual"):
        raise ValueError("invalid architecture or form")
    return CACHE / commit / f"{host}-{arch}-{form}"


def save(record, commit):
    command = record["program"]
    if command not in OPTIONS or record.get("commit", commit) != commit:
        raise ValueError("unknown core command or mismatched commit")
    # Raw diffs can contain local paths or machine identifiers.
    for case in record["cases"]:
        if case["status"] != "unsupported" or case.get("detail") not in REASONS:
            case["detail"] = None
    folder = directory(commit, record["host"], record["arch"], record["form"])
    folder.mkdir(parents=True, exist_ok=True)
    dest = folder / f"{command}.json"
    # Keep a second run from silently replacing the first.
    with dest.open("x") as stream:
        json.dump({**record, "commit": commit}, stream, sort_keys=True)
        stream.write("\n")
    print(dest, file=sys.stderr)


def guest(summary):
    """Read the final btest summary, never the stream of progress events."""
    tree = summary["tree"]
    if (summary["kind"] != "summary" or summary["unknown"] or tree["dirty"] is not False
            or not re.fullmatch(COMMIT, tree["commit"]) or "error" in summary or "reportError" in summary):
        raise ValueError("expected a clean btest summary with known packages")
    links = bool(summary.get("links"))
    suites = {}
    for suite in summary["suites"]:
        command = suite["pkg"]
        if (not re.fullmatch(r"[a-z0-9]+(?:[-_][a-z0-9]+)*", command) or command in suites
                or "status" in suite or "error" in suite or "recordError" in suite
                or ("binary" in suite) != links or ("build" in suite) == links
                or not links and suite["build"]["status"] != "ok" or not suite["cases"]):
            raise ValueError("expected one fresh build, or installed binary, and case record per command")
        cases = {}
        for row in suite["cases"]:
            case = row["id"]
            if case in cases or not re.fullmatch(r"[a-z0-9]+(?:-[a-z0-9]+)*", case):
                raise ValueError("invalid or repeated guest case")
            status = {"pass": "pass", "fail": "fail", "error": "fail"}[row["status"]]
            cases[case] = (status, None)
        passed = sum(status == "pass" for status, _ in cases.values())
        if (suite["passed"], suite["failed"]) != (passed, len(cases) - passed):
            raise ValueError("guest counts disagree with cases")
        suites[command] = cases
    if not suites or sorted(suites) != sorted(summary["selection"]):
        raise ValueError("guest suites disagree with selection")
    return tree["commit"], suites, "bu" if links else "individual"


def save_guest(commit, suites, arch, form):
    # Build the native matcher from this checkout. It only parses manifests.
    if (subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=ROOT, text=True).strip() != commit
            or subprocess.check_output(["git", "status", "--porcelain", "--", "userland", "tools/breplay"], cwd=ROOT)):
        raise ValueError("guest commit differs from checkout")
    manifest = ROOT / "tools/breplay/Cargo.toml"
    subprocess.run([sys.executable, ROOT / "scripts/host_safety.py", "check",
                    "--manifest-path", manifest, "-p", "breplay"], check=True, cwd=ROOT)
    target = subprocess.check_output(["rustc", "--print", "host-tuple"], text=True).strip()
    build = subprocess.check_output([
        "nice", "-n", "15", "cargo", "build", "--target", target, "--locked", "--offline", "-j", "8",
        "--message-format=json-render-diagnostics", "--manifest-path", manifest], cwd=ROOT)
    runner, = [item["executable"] for item in map(json.loads, build.splitlines())
               if item.get("executable") and item["target"]["name"] == "breplay"]
    for command, cases in suites.items():
        if command not in OPTIONS:
            continue
        output = subprocess.check_output([runner, "--option-map", ROOT / "userland" / command / "suite"])
        options = coverage(command, cases, json.loads(output))
        rows = [dict(id=case, status=status, detail=None) for case, (status, _) in cases.items()]
        passed = sum(row["status"] == "pass" for row in rows)
        save(dict(host="breenix", arch=arch, form=form, program=command, cases=rows, options=options,
                  passed=passed, failed=len(rows) - passed, unsupported=0), commit)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", help="full Breenix commit of the host build")
    parser.add_argument("--btest", type=Path, help="convert a saved guest summary to a case table on stdout")
    parser.add_argument("--arch", choices=("aarch64", "x86_64"), help="also cache guest option records")
    parser.add_argument("--form", choices=("bu", "individual"), default="individual")
    args = parser.parse_args()
    if args.btest:
        commit, suites, form = guest(json.loads(args.btest.read_text()))
        if args.commit and args.commit != commit:
            parser.error("guest commit mismatch")
        if args.arch and args.form != form:
            parser.error("a run through links has the bu form, and a built suite the individual form")
        if args.arch:
            save_guest(commit, suites, args.arch, args.form)
        print(*CASE_FIELDS, sep="\t")
        for command, cases in suites.items():
            for case, (status, _) in cases.items():
                print(command, case, status, "-", commit, sep="\t")
    elif args.commit and not args.arch:
        save(json.load(sys.stdin), args.commit)
    else:
        parser.error("supply --commit for breplay or --btest for a guest summary")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"release records: {error}")
