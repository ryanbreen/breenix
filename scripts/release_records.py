"""Store a breplay result from stdin, or convert a saved btest summary."""
import argparse
from dataclasses import dataclass
import json
from pathlib import Path
import re
import subprocess
import sys
import tomllib

ROOT = Path(__file__).resolve().parents[1]
CACHE = Path.home() / "Library/Caches/breenix-wonderland/records"
COMMIT = r"[0-9a-f]{40}"
REASONS = ("privileged", "keyboard", "clock", "console", "host lacks the facility")
CASE_FIELDS = ["command", "case", "status", "reason", "origin"]
# The shell acid battery's suites, in the order that the page shows them.
ACID_SUITES = ("smoosh", "oils", "fuzz")
ACID_STREAMS = ("stdout", "stderr", "status")
# The shells that the Linux run scores beside psh.
ACID_REFERENCES = ("dash", "bash --posix")
# Smoosh's own runner, whose rules decide its score, at the commit that the cases come from.
SMOOSH_RUNNER = ("https://github.com/mgree/smoosh/blob/cc67dbe6a4953e51431997eac025b5e3f46c3d2d"
                 "/tests/shell_tests.sh")
# breplay's option inventory and manifest. Breenix keeps a copy of this file for its shell
# acid battery, and its copy loses the marked lines at the cut, when tools/breplay moves to
# Wonderland (scripts/wonderland-import.py --cut). Without them it has no inventory, and
# refuses to save option records.
BREPLAY = {}
BREPLAY["options"] = ROOT / "tools/breplay/options.tsv"  # wonderland: cut
BREPLAY["manifest"] = ROOT / "tools/breplay/Cargo.toml"  # wonderland: cut


@dataclass(frozen=True)
class Inventory:
    daily: frozenset
    full: frozenset


# Keep the raw spelling inventory for validating each individual record.
# Only the release page combines evidence across names in the same run.
def inventories():
    families = {}
    local = {}
    witnesses = {}
    result = {}
    for line in BREPLAY["options"].read_text().splitlines():
        if line.startswith(("#alias\t", "#family\t")):
            kind, command, family, names, *fields = line.split("\t")
            if command in families:
                raise ValueError(f"duplicate alias {command}")
            families[command] = family
            local[command] = frozenset(names.split())
            if kind == "#alias":
                if not names.startswith("@") or not fields:
                    raise ValueError(f"invalid alias {command}")
                witnesses[command] = fields[0]
        if line.startswith("#"):
            continue
        commands, daily, groups = line.split("\t")
        names = frozenset(daily.split())
        aliases = [[s.rstrip(":?") if s != ":" else s for s in group.split(",")]
                   for group in groups.split()]
        spellings = [s for group in aliases for s in group]
        full = frozenset(group[0] for group in aliases)
        if (not names or len(names) != len(daily.split()) or "" in spellings
                or len(set(spellings)) != len(spellings)):
            raise ValueError(f"empty or duplicate option in {commands}")
        for command in commands.split(","):
            if not names <= full or command in result:
                raise ValueError(f"invalid option inventory for {command}")
            result[command] = Inventory(names, full)
    for command, family in families.items():
        row = result[command]
        if command in witnesses:
            # Flags absent from the family parser belong to this name alone.
            local[command] |= row.full - result[family].full
        if local[command] == {"*"}:
            local[command] = row.full
        if family in families or not row.full - local[command] <= result[family].full:
            raise ValueError(f"incompatible family for {command}")
        if command not in witnesses and not local[command] <= row.full:
            raise ValueError(f"unknown local option for {command}")
    return result, families, local, witnesses


OPTIONS, ALIASES, LOCAL, WITNESSES = {}, {}, {}, {}
OPTIONS, ALIASES, LOCAL, WITNESSES = inventories()  # wonderland: cut


def workspace_commands():
    """The commands in core.tsv, and every command name the userland workspace builds."""
    root = ROOT / "userland"
    core = {line for line in (root / "core.tsv").read_text().splitlines()
            if line and not line.startswith("#") and "/" not in line}
    members = tomllib.loads((root / "Cargo.toml").read_text())["workspace"]["members"]
    # Top-level members are commands, and those in crates/ are libraries. The
    # dispatcher adds names that no package can have, such as mkfs.vfat.
    table = (root / "crates/bu/src/table.rs").read_text()
    names = re.findall(r'^    \("([^"]+)", ', table, re.M)
    return core, {name for name in members if "/" not in name} | set(names)


def check_rows(rows, core, built):
    """Each core command needs a row. Any other row must name a command that is built."""
    if missing := sorted(core - set(rows)):
        raise ValueError(f"options.tsv has no row for {missing}")
    if unknown := sorted(set(rows) - built):
        raise ValueError(f"options.tsv has rows but the workspace has no command for {unknown}")


def coverage(command, cases, by_case):
    """Only successful comparisons of eligible case arguments count."""
    inventory = OPTIONS[command]
    local = LOCAL[command] - inventory.full if command in WITNESSES else set()
    if not isinstance(by_case, dict) or by_case.keys() != cases.keys():
        raise ValueError("option evidence does not match the cases")
    passed = set()
    for case, names in by_case.items():
        if not isinstance(names, list) or names != sorted(set(names)) or not set(names) <= inventory.full | local:
            raise ValueError("invalid option names")
        if local.intersection(names) and WITNESSES[command] != case:
            raise ValueError("wrong witness for alias mode")
        if cases[case][0] == "pass":
            passed.update(names)
    return {"by_case": by_case, "daily": sorted(passed & (inventory.daily | local)), "full": sorted(passed)}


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


def build_matcher():
    # Build the native matcher from this checkout. It only parses manifests.
    manifest = BREPLAY["manifest"]
    subprocess.run([sys.executable, ROOT / "scripts/host_safety.py", "check",
                    "--manifest-path", manifest, "-p", "breplay"], check=True, cwd=ROOT)
    target = subprocess.check_output(["rustc", "--print", "host-tuple"], text=True).strip()
    build = subprocess.check_output([
        "nice", "-n", "15", "cargo", "build", "--target", target, "--locked", "--offline", "-j", "8",
        "--message-format=json-render-diagnostics", "--manifest-path", manifest], cwd=ROOT)
    runner, = [item["executable"] for item in map(json.loads, build.splitlines())
               if item.get("executable") and item["target"]["name"] == "breplay"]
    return runner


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
    suites = {command: cases for command, cases in suites.items() if command in OPTIONS}
    if not suites:
        return
    if subprocess.check_output(["git", "status", "--porcelain", "--", BREPLAY["manifest"].parent], cwd=ROOT):
        raise ValueError("breplay differs from its commit here, so its option map would too")
    runner = build_matcher()
    form = {"form": "bu", "binary": binary} if binary else {"form": "individual"}
    for command, cases in suites.items():
        output = subprocess.check_output([runner, "--option-map", checkout / "userland" / command / "suite"])
        options = coverage(command, cases, json.loads(output))
        rows = [dict(id=case, status=status, detail=None) for case, (status, _) in cases.items()]
        passed = sum(row["status"] == "pass" for row in rows)
        save(dict(host="breenix", arch=arch, **form, program=command, cases=rows, options=options,
                  passed=passed, failed=len(rows) - passed, unsupported=0), commit)


def tally_acid(cases):
    """A suite's counts. Only an exact match passes, and an unspecified difference is not a failure."""
    results = [row["result"] for row in cases.values()]
    return {"passed": results.count("pass"), "failed": results.count("fail"),
            "unspecified": results.count("unspecified")}


def check_acid(record):
    """Refuse a shell acid record whose counts or rows could mislead."""
    directory(record["commit"], record["host"], record["arch"], "individual")
    # Format 1 read a stream without a Smoosh file as empty, which is not Smoosh's rule.
    if record["format"] not in (1, 2) or record["shell"] != "psh" or not re.fullmatch(r"[0-9a-f]{64}", record["binary"]):
        raise ValueError("invalid shell acid record")
    suites, references = record["suites"], record.get("references", {})
    check_acid_suites(suites, record["format"])
    wanted = ACID_REFERENCES if record["format"] == 2 and record["host"] == "linux" and "smoosh" in suites else ()
    if set(references) != set(wanted):
        raise ValueError("wrong reference shells in a shell acid record")
    for scores in references.values():
        check_acid_suites(scores, record["format"])
        if {name: set(suite["cases"]) for name, suite in scores.items()} != {
                name: set(suite["cases"]) for name, suite in suites.items()}:
            raise ValueError("a reference shell ran other cases than psh")
    return record


def check_acid_suites(suites, version):
    if not suites or not set(suites) <= set(ACID_SUITES):
        raise ValueError("unknown shell acid suite")
    for name, suite in suites.items():
        for case, row in suite["cases"].items():
            result, differs = row["result"], row.get("differs", [])
            shape = {"pass": {"result"}, "fail": {"result", "differs"},
                     "unspecified": {"result", "differs", "section"}}[result]
            optional = {"pass": {"unasserted"}, "fail": {"unrecorded"} if version == 1 else set(),
                        "unspecified": {"section_2017"}}[result]
            if (not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._+-]*", case)
                    or not shape <= row.keys() <= shape | optional
                    or not set(differs) | set(row.get("unasserted", [])) <= set(ACID_STREAMS)
                    or (result == "pass") == bool(differs)
                    or any(key in row and not re.fullmatch(r"X[A-Z]+ [\w.,; ()]+", row[key])
                           for key in ("section", "section_2017"))):
                raise ValueError(f"invalid shell acid row {name}/{case}")
        if not suite["cases"] or {key: suite[key] for key in tally_acid({})} != tally_acid(suite["cases"]):
            raise ValueError(f"{name}'s counts disagree with its cases")


def save_acid(record):
    """Put one run's score in the records cache, beside the replay records of its commit.
    The release page reads the records it is given, so a release copies this folder
    beside its manifest (docs/portable/release-page.md)."""
    check_acid(record)
    folder = CACHE / record["commit"] / "shell-acid"
    # The standalone generator scores seeds. The battery replays reduced scripts.
    if record["format"] == 1 and set(record["suites"]) == {"fuzz"}:
        folder /= "seeds"
    dest = folder / f"{record['host']}-{record['arch']}.json"
    dest.parent.mkdir(parents=True, exist_ok=True)
    # Keep a second run from silently replacing the first.
    with dest.open("x") as stream:
        json.dump(record, stream, sort_keys=True, indent=1)
        stream.write("\n")
    return dest


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--commit", help="full Breenix commit of the host build")
    parser.add_argument("--btest", type=Path, help="convert a saved guest summary to a case table on stdout")
    parser.add_argument("--arch", choices=("aarch64", "x86_64"), help="also cache guest option records")
    parser.add_argument("--form", choices=("bu", "individual"), default="individual")
    parser.add_argument("--breenix", type=Path, metavar="DIR",
                        help="with --arch, the Breenix checkout at the guest's commit, which built it")
    args = parser.parse_args()
    if args.btest:
        commit, suites, binary = guest(json.loads(args.btest.read_text()))
        if args.commit and args.commit != commit:
            parser.error("guest commit mismatch")
        if args.arch and (args.form == "bu") != bool(binary):
            parser.error("a run through links has the bu form, and a built suite the individual form")
        if binary and not args.arch:
            parser.error("a run through links needs --arch, to check its binary against that build")
        if args.arch and not args.breenix:
            parser.error("--arch needs --breenix DIR, the Breenix checkout at the guest's commit")
        if args.arch and not OPTIONS:
            parser.error("option records need breplay's option inventory, which this checkout lacks")
        if args.arch:
            save_guest(commit, suites, args.arch, binary, args.breenix.resolve())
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
