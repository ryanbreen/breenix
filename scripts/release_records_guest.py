"""Convert a saved btest summary from a Breenix guest into a case table, and cache its
option records.

The guest conversion is Breenix's (DEV-602(2)(c)): it reads the guest's build record
through scripts/userspace-manifest.py and the suite declarations of the Breenix checkout
that built the guest. It imports the shared scripts/release_records.py, which Wonderland
keeps a copy of, for the records cache, the option inventory, and breplay's matcher.

The shared inventory leaves out the commands Breenix owns (DEV-605(2)(b)). Their rows are
Breenix's overlay, scripts/options-breenix.tsv, which this module reads alongside the
shared inventory: importing it merges the overlay into release_records' tables, and
with_overlay does the same for another copy of that module.
"""
import argparse
import json
from pathlib import Path
import re
import subprocess
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release_records  # noqa: E402
from release_records import CASE_FIELDS, COMMIT, coverage, save  # noqa: E402

OVERLAY = Path(__file__).resolve().with_name("options-breenix.tsv")


def with_overlay(records):
    """Merge Breenix's overlay rows into a release_records module's option tables, in
    place, after the shared inventory's (none after the cut). A command in both fails."""
    shared = records.BREPLAY["options"].read_text() if "options" in records.BREPLAY else ""
    merged = records.inventories("\n".join(filter(None, (shared.rstrip("\n"), OVERLAY.read_text()))))
    for table, rows in zip((records.OPTIONS, records.ALIASES, records.LOCAL, records.WITNESSES), merged):
        table.clear()
        table.update(rows)
    return records


with_overlay(release_records)


def guest(summary):
    """Read the final btest summary, never the stream of progress events."""
    tree = summary["tree"]
    if (summary["kind"] != "summary" or summary["unknown"] or tree["dirty"] is not False
            or not re.fullmatch(COMMIT, tree["commit"]) or "error" in summary or "reportError" in summary):
        raise ValueError("expected a clean btest summary with known packages")
    links = bool(summary.get("links"))
    binaries = set()
    suites = {}
    for suite in summary["suites"]:
        command = suite["pkg"]
        if (not re.fullmatch(r"[a-z0-9]+(?:[-_][a-z0-9]+)*", command) or command in suites
                or "status" in suite or "error" in suite or "recordError" in suite
                or ("binary" in suite) != links or ("build" in suite) == links
                or not links and suite["build"]["status"] != "ok" or not suite["cases"]):
            raise ValueError("expected one fresh build, or installed binary, and case record per command")
        if links:
            if not re.fullmatch(r"[0-9a-f]{64}", suite["binary"]["sha256"]):
                raise ValueError("invalid binary digest")
            binaries.add(suite["binary"]["sha256"])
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
    binary = None
    if links:
        binary, = binaries
    return tree["commit"], suites, binary


def check_binary(binary, arch, checkout):
    """The stamp names the synced sources, not the installed file that a links run measured.
    checkout is the Breenix checkout that built the guest's programs."""
    subprocess.run([sys.executable, checkout / "scripts/userspace-manifest.py", "check", "--arch", arch],
                   check=True, cwd=checkout, stdout=sys.stderr)
    built = checkout / "userspace/programs" / ("aarch64" if arch == "aarch64" else "") / ".userspace-manifest.json"
    if json.loads(built.read_text())["elfs"]["bu.elf"] != binary:
        raise ValueError("the binary this run measured is not the bu built from its commit")


def save_guest(commit, suites, arch, binary, checkout):
    """Cache a guest run's option records. checkout is the Breenix checkout that built the
    guest, at the run's commit; the suite declarations come from it, and the option map
    from this checkout's breplay."""
    # A links run is checked against the whole guest build, so no source may differ.
    inputs = [] if binary else ["--", "userland"]
    if (subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=checkout, text=True).strip() != commit
            or subprocess.check_output(["git", "status", "--porcelain", *inputs], cwd=checkout)):
        raise ValueError("guest commit differs from checkout")
    if binary:
        check_binary(binary, arch, checkout)
    suites = {command: cases for command, cases in suites.items() if command in release_records.OPTIONS}
    if not suites:
        return
    # After the cut breplay is Wonderland's alone (DEV-605(2)(c)): the checks above still
    # run, and only a suite that needs the matcher is refused.
    if "manifest" not in release_records.BREPLAY:
        raise ValueError("option records need breplay's matcher, which this checkout lacks")
    manifest = release_records.BREPLAY["manifest"]
    if subprocess.check_output(["git", "status", "--porcelain", "--", manifest.parent],
                               cwd=release_records.ROOT):
        raise ValueError("breplay differs from its commit here, so its option map would too")
    runner = release_records.build_matcher()
    form = {"form": "bu", "binary": binary} if binary else {"form": "individual"}
    for command, cases in suites.items():
        # breplay's own inventory lacks Breenix's commands; it reads the overlay's rows first.
        output = subprocess.check_output([runner, "--option-map", "--extra-rows",
                                          checkout / "userland" / command / "suite"],
                                         input=OVERLAY.read_bytes())
        options = coverage(command, cases, json.loads(output))
        rows = [dict(id=case, status=status, detail=None) for case, (status, _) in cases.items()]
        passed = sum(row["status"] == "pass" for row in rows)
        save(dict(host="breenix", arch=arch, **form, program=command, cases=rows, options=options,
                  passed=passed, failed=len(rows) - passed, unsupported=0), commit)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--btest", type=Path, required=True,
                        help="convert a saved guest summary to a case table on stdout")
    parser.add_argument("--commit", help="full Breenix commit of the guest")
    parser.add_argument("--arch", choices=("aarch64", "x86_64"), help="also cache guest option records")
    parser.add_argument("--form", choices=("bu", "individual"), default="individual")
    parser.add_argument("--breenix", type=Path, metavar="DIR",
                        help="with --arch, the Breenix checkout at the guest's commit, which built it")
    args = parser.parse_args()
    commit, suites, binary = guest(json.loads(args.btest.read_text()))
    if args.commit and args.commit != commit:
        parser.error("guest commit mismatch")
    if args.arch and (args.form == "bu") != bool(binary):
        parser.error("a run through links has the bu form, and a built suite the individual form")
    if binary and not args.arch:
        parser.error("a run through links needs --arch, to check its binary against that build")
    if args.arch and not args.breenix:
        parser.error("--arch needs --breenix DIR, the Breenix checkout at the guest's commit")
    if args.arch:
        save_guest(commit, suites, args.arch, binary, args.breenix.resolve())
    print(*CASE_FIELDS, sep="\t")
    for command, cases in suites.items():
        for case, (status, _) in cases.items():
            print(command, case, status, "-", commit, sep="\t")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"release records: {error}")
