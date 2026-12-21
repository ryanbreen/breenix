"""Store a breplay result from stdin.

This module is shared: Wonderland's release page and Breenix's shell acid battery both
import it, and it holds only host-neutral code that reads no path Breenix alone keeps.
Converting a Breenix guest's btest summary is Breenix's, in a module of its own that
imports this one (DEV-602(2)(c)).
"""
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
# Only the release page combines evidence across names in the same run. The text is
# options.tsv's, or that with a host repository's own rows after it.
def inventories(text):
    families = {}
    local = {}
    witnesses = {}
    result = {}
    for line in text.splitlines():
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
OPTIONS, ALIASES, LOCAL, WITNESSES = inventories(BREPLAY["options"].read_text())  # wonderland: cut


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
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--commit", required=True, help="full commit of the host build")
    args = parser.parse_args()
    save(json.load(sys.stdin), args.commit)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, TypeError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"release records: {error}")
