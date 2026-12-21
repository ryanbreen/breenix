#!/usr/bin/env python3
"""Build the Breenix Wonderland release page from recorded runs.

    python3 scripts/release-page.py MANIFEST [--out DIR] [--userland DIR]

MANIFEST is JSON. Its paths are relative to the manifest's directory.
docs/portable/release-page.md describes the fields. The output is index.html
and summary.md, under target/release-page by default.

The page prints names from the checkout, checked identifiers, numbers, and
fixed text. Failure details, reference paths, and file names in the records can
name a person or a machine, so they are not copied. Rerun this after a
change to the records instead of editing the page.
"""
import argparse
from dataclasses import dataclass, field
import hashlib
import html
import ipaddress
import json
from pathlib import Path
import re
import subprocess
import sys

from release_records import (ACID_REFERENCES, ACID_SUITES, ALIASES, CASE_FIELDS, COMMIT, LOCAL, OPTIONS, REASONS,
                             SMOOSH_RUNNER, WITNESSES, build_matcher, check_acid, coverage, directory)

ROOT = Path(__file__).resolve().parents[1]


def speed_rows(path):
    """speedbench's rows in the table both repositories keep: every row a run can record,
    and the default-thread rows the bar scores (a single-thread twin is not scored)."""
    every, scored = {}, {}
    for line in path.read_text(encoding="utf-8").splitlines():
        if line and not line.startswith("#"):
            name, _, _, options = line.split("\t")[:4]
            every[name] = None
            if "threads=single" not in options.split():
                scored[name] = None
    return every, scored


ALL_ROWS, ROWS = speed_rows(ROOT / "scripts/speedbench-rows.tsv")

UNEXPLAINED = "no recorded reason"
# The daily options that need root or change other processes.
PRIVILEGED = {"chroot": {"--groups", "--skip-chdir", "--userspec"}, "renice": {"-u"}}
SYSTEMS = {"macos": "macOS", "linux": "Linux", "freebsd": "FreeBSD", "breenix": "Breenix"}
ARCHES = {"aarch64": "ARM64", "x86_64": "x86-64"}
FORMS = {"bu": "bu links", "individual": "individual binaries"}
# One FreeBSD architecture satisfies the host list.
REQUIRED = [("macos", "aarch64"), ("linux", "aarch64"), ("linux", "x86_64"), ("freebsd", None),
            ("breenix", "aarch64"), ("breenix", "x86_64")]
TIMED = REQUIRED[:3]
SPEED_BAR = 1.20
LICENSES = ("LICENSE-MIT", "LICENSE-APACHE", "NOTICE")
COUNT_FIELDS = ["command", "passed", "failed", "unsupported"]
DISAGREE = "counts disagree with the cases"
# The one core package that may hold unsafe code.
UNSAFE_PACKAGE = "crates/bu-sys"
RUST = re.compile(r'''//[^\n]*|/\*|\b[bc]?r(#*)"(?s:.*?)"\1|"(?s:\\.|[^"\\])*"'''
                  r"""|'(?:\\[^u]|\\u\{[^}]*\}|[^\\'])'|\b(?P<unsafe>unsafe)\b""")


def target_name(target):
    host, arch = target
    return f"{SYSTEMS[host]} {ARCHES[arch]}" if arch else SYSTEMS[host]


def checked(row, key, pattern, optional=False):
    value = row.get(key)
    if value is None and optional:
        return None
    if not isinstance(value, str) or not re.fullmatch(pattern, value):
        raise ValueError(f"invalid or missing {key}")
    return value


def choice(row, key, names):
    if row.get(key) not in names:
        raise ValueError(f"{key} must be one of {', '.join(names)}")
    return row[key]


def plural(n, noun):
    return f"{n:,} {noun}" if n == 1 else f"{n:,} {noun}s"


def digest(data):
    return hashlib.sha256(data).hexdigest()


def count(value):
    if type(value) is not int or value < 0:
        raise ValueError("expected a count")
    return value


def unsafe_uses(source, offsets=None):
    """Uses of Rust's unsafe keyword, leaving out comments, strings, and characters."""
    found, at = 0, 0
    while token := RUST.search(source, at):
        at = token.end()
        found += token["unsafe"] is not None
        if token["unsafe"] and offsets is not None:
            offsets.append(token.start())
        # Block comments nest.
        depth = int(token[0] == "/*")
        while depth:
            mark = re.compile(r"/\*|\*/").search(source, at)
            if not mark:
                raise ValueError("unterminated comment")
            at = mark.end()
            depth += 1 if mark[0] == "/*" else -1
    return found


@dataclass
class Suite:
    """One command's result. cases is None when only the totals survive."""
    counts: tuple
    cases: dict | None
    sha256: str | None = None
    problem: str | None = None
    options: dict | None = None
    refusals: set = field(default_factory=set)
    missing_modes: set = field(default_factory=set)

    @property
    def clean(self):
        return not self.problem and not self.counts[1]


@dataclass
class Run:
    target: tuple
    form: str
    commit: str
    toolchain: str
    runner: str
    version: str | None
    image: str | None
    published: bool
    raw: bool
    table: str | None = None
    suites: dict = field(default_factory=dict)

    @property
    def name(self):
        return f"{target_name(self.target)}, {FORMS[self.form]}"

    @property
    def link(self):
        """Where the release puts the records. Built from fixed names, so it cannot carry a private one."""
        return f"records/{'-'.join([*self.target, self.form])}" if self.published else None

    def totals(self):
        return [sum(s.counts[i] for s in self.suites.values()) for i in range(3)]


class Core:
    """The commands, their declared cases, and the license files in a checkout."""

    def __init__(self, root):
        self.root = root
        # Nested members are the dispatcher and support packages.
        lines = (root / "core.tsv").read_text().splitlines()
        packages = [s for s in lines if s and not s.startswith("#")]
        self.commands = [s for s in packages if "/" not in s]
        self.cases = {c: self.declared(c) for c in self.commands}
        self.unsafe = {p: self.unsafe_count(p) for p in packages}

    def unsafe_count(self, package):
        """Uses of unsafe in a package's sources and tests, or None without a source."""
        base = self.root / package
        nested = {m.parent for m in base.rglob("Cargo.toml")} - {base}
        sources = [s for s in base.rglob("*.rs") if not nested & set(s.parents)]
        return sum(unsafe_uses(s.read_text()) for s in sources) if sources else None

    def declared(self, command):
        path = self.root / command / "suite/manifest.json"
        if not path.is_file():
            return None
        ids = []
        for case in json.loads(path.read_text())["cases"]:
            # bu-case numbers the mutations that one fuzz row declares.
            repeat = case.get("fuzz", {}).get("count")
            ids += [case["id"]] if repeat is None else [f"{case['id']}-{i}" for i in range(repeat)]
        return ids

    def host_data(self):
        """Cases whose expected output the suites declare per host."""
        found = {}
        for command in self.commands:
            path = self.root / command / "suite/hosts.tsv"
            for line in path.read_text().splitlines() if path.is_file() else []:
                case, kind, value = line.split("\t")
                host = value if kind in ("stdout", "stderr", "stty") else kind.removesuffix("-stty-save")
                if host in SYSTEMS and case in (self.cases[command] or []):
                    cases = found.setdefault((command, host), [])
                    if case not in cases:
                        cases.append(case)
        return found

    def refusals(self, command, suite, host):
        """Read only declared case names and the checkout's expected diagnostics."""
        root = self.root / command / "suite"
        if command == "stty":
            for line in (root / "hosts.tsv").read_text().splitlines():
                case, kind, system = line.split("\t")
                if kind != "stty" or system != host or suite.cases.get(case, ("",))[0] != "pass":
                    continue
                golden = root / "hosts" / host / "golden"
                match = re.match(r"\{prog\}: invalid argument ‘([a-zA-Z0-9]+)’", (golden / f"{case}.err").read_text())
                if match and (golden / f"{case}.status").read_text().strip() == "1":
                    suite.missing_modes.add(match[1])
        # Only the refused switch is a tested refusal, even in a cluster.
        declared = {
            "man": {"refuse-t": "-t", "refuse-h": "-H", "refuse-x": "-X", "refuse-z": "-Z"},
            "file": {"refuse-compile": "-C", "refuse-checking-printout": "-c", "refuse-debug": "-d",
                     "refuse-list": "-l", "refuse-magic-file": "-m"},
            "which": {"aliases": "-i"},
            "zgrep": {"recursive": "-r"},
            "zmore": {"option": "-n"},
            "tar": {c: "--" + c for c in ("acls", "selinux", "rmt-command", "rsh-command")},
            "xz": {c: "--" + c for c in ("x86", "arm", "arm64", "armthumb", "ia64",
                                         "powerpc", "riscv", "sparc")},
        }
        for case, name in declared.get(command, {}).items():
            if (case in (self.cases[command] or [])
                    and suite.cases.get(case, ("",))[0] == "pass"
                    and (root / f"golden/{case}.status").read_text().strip() in ("1", "2")
                    and re.search(rb"not supported|unsupported output device|unknown option",
                                  (root / f"golden/{case}.err").read_bytes())):
                suite.refusals.add(name)


def tally(cases):
    states = [status for status, _ in cases.values()]
    return tuple(map(states.count, ("pass", "fail", "unsupported")))


def without_old_defaults(command, options):
    """Drop a default that options.tsv has since renamed or given another witness, so it earns no credit."""
    if command not in WITNESSES:
        return options
    old = {name for case, names in options["by_case"].items() for name in names
           if name.startswith("@") and name not in OPTIONS[command].full
           and (name not in LOCAL[command] or case != WITNESSES[command])}

    def keep(names):
        return [name for name in names if name not in old]
    return {**options, "by_case": {case: keep(names) for case, names in options["by_case"].items()},
            "daily": keep(options["daily"]), "full": keep(options["full"])}


def read_json_suite(data, run, cached):
    record = json.loads(data)
    if cached or record.get("options") is not None:
        if (record["host"], record["arch"], record["form"]) != (*run.target, run.form):
            raise ValueError("record belongs to another target")
        if record.get("commit", None if cached else run.commit) != run.commit:
            raise ValueError("record belongs to another commit")
    cases = {}
    for case in record["cases"]:
        if case["id"] in cases:
            raise ValueError("duplicate case in a record")
        cases[case["id"]] = (case["status"], case["detail"])
    stored = tuple(count(record[k]) for k in ("passed", "failed", "unsupported"))
    # The case rows are the evidence. Stored totals are only checked against them.
    problem = None if stored == tally(cases) else DISAGREE
    command = record["program"]
    options = record.get("options")
    if options is not None:
        options = without_old_defaults(command, options)
        if options != coverage(command, cases, options["by_case"]):
            raise ValueError("option coverage disagrees with passing cases")
    return command, Suite(tally(cases), cases, digest(data), problem, options)


def read_table(path):
    """Read a case table, or the per-suite totals left when its records are gone."""
    header, *rows = [line.split("\t") for line in path.read_text().splitlines()]
    if header not in (CASE_FIELDS, COUNT_FIELDS) or any(len(r) != len(header) for r in rows):
        raise ValueError("expected a case table or a count table")
    suites = {}
    if header == COUNT_FIELDS:
        for command, *values in rows:
            if command in suites:
                raise ValueError("duplicate suite in a count table")
            suites[command] = Suite(tuple(count(int(v)) for v in values), None)
        return suites, None
    origins = {row[4] for row in rows}
    if len(origins) != 1:
        raise ValueError("a case table must come from one commit")
    cases = {}
    for command, case, status, reason, _ in rows:
        if case in cases.setdefault(command, {}):
            raise ValueError("duplicate case in a case table")
        cases[command][case] = (status, None if reason == "-" else reason)
    for command, found in cases.items():
        suites[command] = Suite(tally(found), found)
    return suites, origins.pop()


def check_suite(suite, declared):
    """An incomplete or inconsistent record never counts as a passing suite."""
    if not declared:
        return "no declared cases"
    if suite.cases is None:
        total = sum(suite.counts)
        return None if total == len(declared) else f"{total} of {len(declared)} cases"
    # A status outside the three kinds leaves the sum short.
    if suite.problem or sum(suite.counts) != len(suite.cases):
        return DISAGREE
    missing = len(set(declared) - set(suite.cases))
    extra = len(set(suite.cases) - set(declared))
    # Newer replay tools can add cases. Keep their recorded outcomes, but
    # only a missing declaration makes an otherwise consistent run incomplete.
    return f"{plural(missing, 'case')} missing, {extra} undeclared" if missing else None


def load_run(row, base, core):
    cached = "records" not in row
    path = (directory(row["commit"], row["host"], row["arch"], row["form"])
            if cached else base / row["records"])
    raw = path.is_dir()
    run = Run(
        target=(choice(row, "host", SYSTEMS), choice(row, "arch", ARCHES)),
        form=choice(row, "form", FORMS),
        commit=checked(row, "commit", COMMIT),
        toolchain=checked(row, "toolchain", r"nightly-\d{4}-\d\d-\d\d|\d+\.\d+\.\d+"),
        runner=checked(row, "runner", COMMIT),
        # Four numeric parts would be indistinguishable from an IPv4 address.
        version=checked(row, "version", r"\d+(\.\d+){0,2}", optional=True),
        image=checked(row, "image", r"sha256:[0-9a-f]{64}", optional=True),
        published=row.get("published", False),
        raw=raw,
    )
    if type(run.published) is not bool:
        raise ValueError("published must be true or false")
    if raw:
        suites = {}
        for file in sorted(path.glob("*.json")):
            command, suite = read_json_suite(file.read_bytes(), run, cached)
            if command in suites:
                raise ValueError("two records for one suite")
            suites[command] = suite
    else:
        suites, origin = read_table(path)
        if origin not in (None, run.commit):
            raise ValueError("the case table names another commit")
        if any(s.cases is not None for s in suites.values()):
            run.raw = True
            run.table = digest(path.read_bytes())
    if not suites:
        raise ValueError("a run has no records")
    # Guest tools outside the core have suites too. They are not released.
    for command in core.commands:
        if command in suites:
            run.suites[command] = suites[command]
            suites[command].problem = check_suite(suites[command], core.cases[command])
            if suites[command].options is not None:
                core.refusals(command, suites[command], run.target[0])
    return run


def load_speed(row, base, seen):
    report = json.loads((base / row["results"]).read_text())
    if report.get("smoke"):
        return []
    arch = choice(row, "arch", ARCHES)
    commit = checked(report, "head", COMMIT)
    rows = []
    for item in report["rows"]:
        target = (choice(item, "host", SYSTEMS), arch)
        name = choice(item, "name", ALL_ROWS)
        if name not in ROWS:
            continue
        if (target, name) in seen:
            raise ValueError("two records for one speed row")
        seen.add((target, name))
        entry = {"target": target, "name": name, "commit": commit, "state": "not measured"}
        if target[0] == "macos" and not item.get("scored", True):
            entry["state"] = "information only"
        elif item["status"] == "verified":
            values = [float(item["ratio"]), *map(float, item["ci"])]
            ours, ref = count(item["ours_bytes"]), count(item["ref_bytes"])
            size = ours / ref if ref else None
            good = values[2] <= SPEED_BAR and 100 * ours <= 101 * ref
            entry.update(values=values, size=size, state="pass" if good else "miss")
        elif item["status"] == "error":
            entry["state"] = "error"
        rows.append(entry)
    return rows


def load_artifacts(row, base, core):
    directory = base / row["directory"]
    files = {}
    for name in ["bu", *core.commands]:
        path = directory / name
        if path.is_file():
            data = path.read_bytes()
            files[name] = (len(data), digest(data))
    if not files:
        raise ValueError("an artifact directory has no core binaries")
    return {"target": (choice(row, "host", SYSTEMS), choice(row, "arch", ARCHES)),
            "commit": checked(row, "commit", COMMIT), "files": files}


def known_issues(path, commit):
    if not path.exists():
        return []
    data = json.loads(path.read_text())
    if data["commit"] != commit:
        raise ValueError("known issues belong to another release")
    rows = []
    for issue in data["issues"]:
        target = choice(issue, "host", SYSTEMS), choice(issue, "arch", ARCHES)
        forms = issue["forms"]
        if not isinstance(forms, list) or not forms or not set(forms) <= FORMS.keys() or len(set(forms)) != len(forms):
            raise ValueError("invalid known issue forms")
        rows.append([checked(issue, "case", r"[\w.+-]+/[\w.+-]+"), target_name(target),
                     " and ".join(FORMS[f] for f in forms),
                     checked(issue, "reason", r"[\w .,'():+-]+"),
                     checked(issue, "fix", r"[0-9a-f]{8,40}")])
    return rows


def safer_rows():
    """The reviewed list in this repository. The records do not change it."""
    lines = (ROOT / "docs/portable/safer-than-gnu.tsv").read_text(encoding="utf-8").splitlines()
    return [line.split("\t")[:4] for line in lines[1:]]


def load_acid(path):
    """Keep the standalone seed count separate from the cases replayed on each host."""
    rows, seen = [], set()
    for file in sorted(path.glob("*.json")) + sorted(path.glob("seeds/*.json")):
        record = check_acid(json.loads(file.read_text()))
        target = choice(record, "host", SYSTEMS), choice(record, "arch", ARCHES)
        seeds = file.parent != path
        if seeds and (record["format"] != 1 or set(record["suites"]) != {"fuzz"}):
            raise ValueError("expected a standalone fuzz score")
        if (target, seeds) in seen:
            raise ValueError("two shell acid records for one host")
        seen.add((target, seeds))
        if record["format"] == 1 and "smoosh" in record["suites"]:
            raise ValueError("a Smoosh score by the withdrawn rule: run the battery again")
        shells = {"psh": record["suites"], **record.get("references", {})}
        for shell in filter(shells.get, ("psh", *ACID_REFERENCES)):
            for name in ACID_SUITES:
                if suite := shells[shell].get(name):
                    rows.append([target_name(target), shell, "Fuzz seeds" if seeds else name.capitalize(),
                                 f"{suite['passed']} of {len(suite['cases'])}", str(suite["failed"]),
                                 str(suite["unspecified"]), record["commit"][:12]])
    return rows


def load(path, core):
    manifest = json.loads(path.read_text())
    if manifest.get("format") != 1:
        raise ValueError("manifest format must be 1")
    base = path.parent
    seen = set()
    data = {
        "commit": checked(manifest, "commit", COMMIT),
        "issues": known_issues(base / "known-issues.json", manifest["commit"]),
        "acid": load_acid(base / manifest.get("shell_acid", "shell-acid")),
        "mirror": checked(manifest, "mirror", COMMIT, optional=True),
        "runs": [load_run(r, base, core) for r in manifest.get("runs", [])],
        "speed": [s for r in manifest.get("speed", []) for s in load_speed(r, base, seen)],
        "artifacts": [load_artifacts(r, base, core) for r in manifest.get("artifacts", [])],
    }
    for rows in ([(r.target, r.form) for r in data["runs"]], [a["target"] for a in data["artifacts"]]):
        if len(rows) != len(set(rows)):
            raise ValueError("two entries describe the same host and form")
    return data


def covers(required, target):
    return required[0] == target[0] and required[1] in (None, target[1])


def undeclared(suite):
    """Unsupported cases without a reason from the fixed list."""
    if suite.cases is None:
        return suite.counts[2]
    return sum(status == "unsupported" and reason not in REASONS
               for status, reason in suite.cases.values())


def run_gaps(run, core, commit):
    """Why one run does not meet the suite criterion for the release commit."""
    gaps = [] if run.commit == commit else [f"recorded at {run.commit[:12]}, not the release commit"]
    absent = len(core.commands) - len(run.suites)
    broken = sum(s.problem is not None for s in run.suites.values())
    passed, failed, unsupported = run.totals()
    total = passed + failed + unsupported
    unexplained = sum(map(undeclared, run.suites.values()))
    if absent:
        gaps.append(f"{plural(absent, 'suite')} without a record")
    if broken:
        gaps.append(plural(broken, "incomplete suite"))
    if failed:
        gaps.append(plural(failed, "failed case"))
    if unexplained:
        gaps.append(f"{plural(unexplained, 'unsupported case')} without a recorded reason")
    if 20 * unsupported > total:
        gaps.append(f"{100 * unsupported / total:.1f}% unsupported, over the 5% limit")
    return gaps


def binary_gaps(data, core, target):
    """One host's clean runs by binary form, and what its binaries lack."""
    runs = [r for r in data["runs"] if r.target == target]
    # Breenix installs the individual commands. Its bu is held to the bar once a run includes it.
    forms = [f for f in FORMS if (target[0], f) != ("breenix", "bu") or any(r.form == f for r in runs)]
    clean = {r.form for r in runs if not run_gaps(r, core, data["commit"])}
    gaps = [f"{target_name(target)}: no clean run of the {FORMS[f]}" for f in forms if f not in clean]
    built = [a for a in data["artifacts"] if a["target"] == target]
    if not built:
        gaps.append(f"{target_name(target)}: no sizes")
    for artifact in built:
        if artifact["commit"] != data["commit"]:
            gaps.append(f"{target_name(target)}: sizes from another commit")
        absent = {"bu", *core.commands} - set(artifact["files"])
        if "bu" not in forms:
            absent.discard("bu")
        if absent:
            gaps.append(f"{target_name(target)}: {len(absent)} of the binaries without a size")
    return len(clean), gaps


def option_row(run, command, suite, runs=()):
    """Count common options once per family and name defaults only locally."""
    daily, full = OPTIONS[command].daily, OPTIONS[command].full
    label = command
    sources = [(suite, set())]
    if command in ALIASES:
        full = LOCAL[command]
        defaults = full - OPTIONS[command].full
        daily = (daily & full) | defaults
        mode = f", {next(iter(defaults))}" if defaults else ""
        label = f"{command} ({ALIASES[command]}{mode})"
    else:
        sources.extend((other, LOCAL[name]) for name, other in run.suites.items()
                       if ALIASES.get(name) == command and other.options is not None and not other.problem)
    if suite is None or suite.options is None:
        return [run.name, label, f"—/{len(daily)}", f"—/{len(full)}",
                ["unmeasured", *sorted(full)]], False
    covered = set().union(*(set(s.options["full"]) - s.refusals - local for s, local in sources))
    missing = [f"{mode} (host terminal rejects this mode)" for mode in sorted(suite.missing_modes)]
    for name in sorted(full - covered):
        results = [s.cases[c] for s, local in sources if name not in local
                   for c, names in s.options["by_case"].items()
                   if name in names]
        if any(name in s.refusals - local for s, local in sources):
            reason = "tested refusal"
        elif not results:
            reason = "no matching case"
        elif any(status != "unsupported" for status, _ in results):
            reason = "no passing case"
        else:
            reason = ", ".join(sorted({r if r in REASONS else UNEXPLAINED for _, r in results}))
        missing.append(f"{name} ({reason})")
    fractions = [f"{len(names & covered)}/{len(names)}" for names in (daily, full)]
    # A privileged option is judged where it can run.
    exempt = privileged(run, command, suite, daily - covered, runs)
    if exempt:
        fractions[0] += f" + {len(exempt)} privileged"
    return [run.name, label, *fractions, missing or "—"], suite.clean and daily <= covered | exempt.keys()


def privileged(run, command, suite, names, runs):
    """Daily options that macOS cannot run unprivileged, with the runs that pass them.

    No test runs as root there. Each such option needs a passing case in
    every other run at this commit, and in at least one.
    """
    if run.target[0] != "macos":
        return {}
    others = [r for r in runs if r.target[0] != "macos" and r.commit == run.commit]
    found = {}
    for name in names & PRIVILEGED.get(command, set()):
        results = [suite.cases[c] for c, listed in suite.options["by_case"].items() if name in listed]
        if not results or any(result != ("unsupported", "privileged") for result in results):
            continue
        passing = [r for r in others if (s := r.suites.get(command)) and s.clean
                   and s.options is not None and name in s.options["full"]]
        if others and len(passing) == len(others):
            found[name] = passing
    return found


def option_criteria(data, core):
    gaps = []
    good = 0
    for target in REQUIRED:
        runs = [r for r in data["runs"] if covers(target, r.target) and r.commit == data["commit"]]
        if not runs:
            gaps.append(f"{target_name(target)}: no run at the release commit")
            continue
        missing = min(len(core.commands) - sum(
            option_row(run, c, s, data["runs"])[1] for c, s in run.suites.items() if s.options is not None)
            for run in runs)
        if missing:
            gaps.append(f"{target_name(target)}: {plural(missing, 'command')} without sufficient coverage")
        else:
            good += 1
    return "3. Options", f"{good} of {len(REQUIRED)} required hosts meet the option bar.", gaps


def criteria(data, core):
    """Rows of (criterion, what the records show, what is missing)."""
    runs = data["runs"]
    rows = []
    lacking = [c for c in core.commands if not core.cases[c]]
    declared = sum(len(c or []) for c in core.cases.values())
    rows.append(("1. Commands", f"{len(core.commands)} core commands and {declared:,} declared cases.",
                 [f"No suite for {', '.join(lacking)}"] if lacking else []))

    complete = [r for r in runs if len(r.suites) == len(core.commands) and r.commit == data["commit"]]
    seen = [t for t in REQUIRED if any(covers(t, r.target) for r in complete)]
    rows.append(("2. Hosts", f"{len(seen)} of {len(REQUIRED)} required hosts have a record for each core suite at the release commit.",
                 [f"{target_name(t)}: no full run at the release commit" for t in REQUIRED if t not in seen]))

    rows.append(option_criteria(data, core))

    gaps, good = [], 0
    for target in REQUIRED:
        held = [r for r in runs if covers(target, r.target)]
        found = [f"{r.name}: {'; '.join(g)}" for r in held if (g := run_gaps(r, core, data["commit"]))]
        gaps += found or ([] if held else [f"{target_name(target)}: no run"])
        good += bool(held) and not found
    rows.append(("4. Suites", f"{good} of {len(REQUIRED)} required hosts meet the bar.", gaps))

    gaps, good = [], 0
    supplied = {r.target for r in runs} | {a["target"] for a in data["artifacts"]}
    for target in REQUIRED:
        # Judge each architecture alone and report the one with fewer gaps.
        found = [binary_gaps(data, core, t) for t in sorted(supplied) if covers(target, t)]
        clean, missing = min(found or [binary_gaps(data, core, target)], key=lambda f: len(f[1]))
        good += clean
        gaps += missing
    lock = core.root / "Cargo.lock"
    crates = lock.read_text().count("\nsource = ") if lock.is_file() else None
    if crates is None:
        gaps.append("No lock file to check for third-party crates")
    elif crates:
        gaps.append(f"{plural(crates, 'third-party crate')} in the lock file")
    gaps += [f"No {name} file" for name in LICENSES if not (core.root / name).is_file()]
    crate_text = "The lock file has no third-party crate." if crates == 0 else ""
    inside = core.unsafe.get(UNSAFE_PACKAGE)
    others = {p: n for p, n in core.unsafe.items() if p != UNSAFE_PACKAGE}
    if inside is None:
        gaps.append(f"No source for {UNSAFE_PACKAGE}")
    for package, uses in others.items():
        if uses is None:
            gaps.append(f"No source for {package}")
        elif uses:
            gaps.append(f"{package}: {plural(uses, 'use')} of unsafe")
    unsafe_text = (f"Uses of unsafe: {inside or 0} in {UNSAFE_PACKAGE} and "
                   f"{sum(n or 0 for n in others.values())} in the other {plural(len(others), 'package')}.")
    rows.append(("5. Binaries", " ".join(filter(None, (
        f"{plural(good, 'clean run')} by binary form.", crate_text, unsafe_text))), gaps))

    gaps = []
    commits = {r.commit for r in runs} | {s["commit"] for s in data["speed"]} | {a["commit"] for a in data["artifacts"]}
    if commits - {data["commit"]}:
        gaps.append("Evidence from other commits: " + ", ".join(c[:12] for c in sorted(commits - {data["commit"]})))
    if data["mirror"] is None:
        gaps.append("The public repository's commit")
    files = {a["target"]: set(a["files"]) for a in data["artifacts"]}
    for run in runs:
        used = {"bu"} if run.form == "bu" else set(core.commands)
        absent = [label for label, value in (
            ("case results", run.raw), ("links to the records", run.link),
            ("host version", run.version or run.target[0] == "linux"),
            ("container image", run.image or run.target[0] != "linux"),
            ("artifact checksums", used <= files.get(run.target, set()))) if not value]
        if absent:
            gaps.append(f"{run.name}: no {', no '.join(absent)}")
    if not runs:
        gaps.append("No runs")
    rows.append(("6. Evidence", "This page is generated. The tables below name each commit, tool, and checksum.", gaps))

    gaps = []
    for target in TIMED:
        timed = [s for s in data["speed"] if s["target"] == target]
        misses = sum(s["state"] not in ("pass", "information only") for s in timed)
        if not timed:
            gaps.append(f"{target_name(target)}: no timings")
            continue
        if misses:
            gaps.append(f"{target_name(target)}: {misses} of {len(timed)} rows not passing")
        old = sum(s["commit"] != data["commit"] for s in timed)
        if old:
            gaps.append(f"{target_name(target)}: {old} of {len(timed)} rows from another commit")
        if len(timed) < len(ROWS):
            gaps.append(f"{target_name(target)}: {len(ROWS) - len(timed)} of {len(ROWS)} rows not recorded")
    passed = sum(s["state"] == "pass" for s in data["speed"])
    scored = sum(s["state"] != "information only" for s in data["speed"])
    rows.append(("Speed", f"{passed} of {scored} scored rows pass.", gaps))
    return rows


@dataclass
class Table:
    title: str
    note: str
    head: list
    rows: list
    # The summary leaves out the long tables.
    summary: bool = False
    folded: bool = False
    # The text and address of a link that ends the note.
    link: tuple = ()


def suite_cell(run, command):
    suite = run.suites.get(command)
    if suite is None:
        return "no record"
    text = "/".join(map(str, suite.counts))
    if suite.problem:
        text += f" incomplete ({suite.problem})"
    elif suite.counts[1]:
        text += " failed"
    elif not suite.counts[0]:
        text += " unsupported only"
    return text


def tables(data, core):
    runs = data["runs"]
    yield Table("Release criteria", "A criterion is met when nothing is listed as missing.",
                ["Criterion", "State", "Records show", "Missing"],
                [[name, "open" if gaps else "met", shown, gaps or "—"]
                 for name, shown, gaps in criteria(data, core)], summary=True)

    rows = []
    for run in runs:
        suites = run.suites.values()
        full = sum(s.clean and not s.counts[2] for s in suites)
        partial = sum(s.clean and s.counts[0] > 0 and s.counts[2] > 0 for s in suites)
        # Each case was unsupported.
        idle = sum(s.clean and not s.counts[0] for s in suites)
        failed = sum(not s.clean for s in suites)
        rows.append([run.name, str(full), str(partial), str(idle), str(failed),
                     str(len(core.commands) - len(suites)),
                     *(f"{n:,}" for n in run.totals())])
    yield Table("Suites by host", "An incomplete suite counts as failed.",
                ["Run", "Suites passed in full", "Passed with unsupported cases", "Unsupported cases only",
                 "Suites failed", "No record", "Cases passed", "Cases failed", "Cases unsupported"], rows, summary=True)

    yield Table("Provenance", "", ["Run", "Commit", "Replay tool", "Toolchain", "Host version", "Container image", "Records"],
                [[r.name, r.commit, r.runner, r.toolchain, r.version or "—", r.image or "—",
                  "by case" if r.raw else "suite totals only"] for r in runs], summary=True)

    rows = []
    for run in runs:
        reasons = dict.fromkeys([*REASONS, UNEXPLAINED], 0)
        for suite in run.suites.values():
            reasons[UNEXPLAINED] += undeclared(suite)
            for status, reason in (suite.cases or {}).values():
                if status == "unsupported" and reason in REASONS:
                    reasons[reason] += 1
        total = sum(run.totals())
        rows.append([run.name, *map(str, reasons.values()), f"{100 * run.totals()[2] / total:.1f}%" if total else "—"])
    yield Table("Unsupported cases by reason", "The limit is 5% of a host's cases.",
                ["Run", *(r[0].upper() + r[1:] for r in REASONS), "No recorded reason", "Share of cases"],
                rows, summary=True)

    rows = []
    for run in runs:
        for command, suite in run.suites.items():
            if suite.problem:
                rows.append([run.name, command, "—", suite.problem])
            if suite.cases is None and suite.counts[1]:
                rows.append([run.name, command, f"{suite.counts[1]} not named", "failed"])
            declared = core.cases[command] or []
            cases = suite.cases or {}
            for case in declared:
                if cases.get(case, ("",))[0] == "fail":
                    rows.append([run.name, command, case, "failed"])
            # Only publish case names from the release manifest.
            extra = cases.keys() - set(declared)
            failed = sum(cases[key][0] == "fail" for key in extra)
            unexplained = sum(cases[key][0] == "unsupported" and cases[key][1] not in REASONS
                              for key in extra)
            if failed:
                rows.append([run.name, command, f"{failed} undeclared", "failed"])
            if unexplained:
                rows.append([run.name, command, f"{unexplained} undeclared", f"unsupported ({UNEXPLAINED})"])
    yield Table("Failed and incomplete suites",
                "The raw record holds the failure text, which can name local paths.",
                ["Run", "Command", "Case", "Result"], rows, summary=True)

    if data.get("issues"):
        yield Table("Known issues", "Cases added after release count in replay totals but do not make a suite incomplete.",
                    ["Case", "Host", "Form", "Reason", "Fixed on main"], data["issues"], summary=True)

    yield Table("Deliberately safer than GNU",
                "For these inputs we refuse or escape something that the reference program accepts. The reference "
                "is the GNU program in the pinned image, or Info-ZIP's for unzip. Each row has a case that "
                "replays the advisory and expects our behavior.",
                ["Command", "Advisory", "Breenix Wonderland", "Reference"], safer_rows(), summary=True)

    if data.get("acid"):
        yield Table("Shell acid battery",
                    "Each shell runs each suite as sh. On Linux, dash and bash --posix run beside psh and are scored "
                    "by the same rules. A case passes when its exit status and each stream that the suite records "
                    "match. An unspecified case differs where POSIX.1-2024 leaves the result open, and it is neither "
                    "passed nor failed. Those cases were looked for among the failures of psh, so a reference "
                    "shell's failures can include more of them. In the Fuzz seeds row, unspecified counts seeds "
                    "where the reference shells disagree. Smoosh follows its own rules. Standard output "
                    "and standard error are compared only when the case has a file for them, the exit status is 0 "
                    "when the case does not give one, and a case has 5 seconds. Those are the rules of",
                    ["Host", "Shell", "Suite", "Passed", "Failed", "Unspecified", "Commit"], data["acid"],
                    summary=True, link=("Smoosh's own test runner", SMOOSH_RUNNER))

    rows = []
    for s in data["speed"]:
        cells = ["—", "—"]
        if "values" in s:
            ratio, low, high = s["values"]
            cells = [f"{ratio:.3f} [{low:.3f}, {high:.3f}]",
                     f"{100 * s['size']:.2f}%" if s["size"] is not None else "—"]
        rows.append([target_name(s["target"]), s["name"], *cells, s["state"], s["commit"][:12]])
    yield Table("Speed against the reference tools",
                f"Time is ours divided by the reference, with its 95% interval. A row passes when the interval's "
                f"upper end is at most {SPEED_BAR:.2f} and the output is at most 101% of the reference's size.",
                ["Host", "Row", "Time ratio", "Output size", "Result", "Commit"], rows, summary=True)

    rows = []
    for a in data["artifacts"]:
        sizes = {name: size for name, (size, _) in a["files"].items()}
        bu = sizes.pop("bu", None)
        total = sum(sizes.values())
        rows.append([target_name(a["target"]), f"{bu:,}" if bu else "—", str(len(sizes)), f"{total:,}",
                     f"{100 * bu / total:.1f}%" if bu and total else "—", a["commit"][:12]])
    yield Table("Artifact sizes", "File lengths in bytes, as built.",
                ["Host", "bu", "Individual binaries", "Their total", "bu as a share", "Commit"], rows, summary=True)

    yield Table("Unsafe code by package",
                "Uses of the unsafe keyword in each package's Rust sources and tests. "
                f"Only {UNSAFE_PACKAGE} may have any.",
                ["Package", "Uses of unsafe"],
                [[p, "missing" if n is None else str(n)] for p, n in core.unsafe.items()], folded=True)

    yield Table("Commands by host", "Each cell gives cases passed/failed/unsupported.",
                ["Command", *(r.name for r in runs)],
                [[c, *(suite_cell(r, c) for r in runs)] for c in core.commands])

    yield Table("Option coverage by host",
                "Options exercised by passing cases over options listed, excluding tested refusals from the numerator. "
                "Daily requires 100% on each host. A privileged option on macOS counts as tested when it "
                "passes in every run on the other hosts. Full is informational. Family rows include shared "
                "options from aliases in this run. Alias rows show name-specific requirements. "
                "A dash means unmeasured.",
                ["Run", "Command", "Daily", "Full", "Uncovered options and reasons"],
                [option_row(r, c, r.suites.get(c), runs)[0] for r in runs for c in core.commands])

    rows = []
    for run in runs:
        for command, suite in run.suites.items():
            if suite.options is None:
                continue
            daily = OPTIONS[command].daily - set(suite.options["full"])
            found = privileged(run, command, suite, daily, runs)
            rows += [[run.name, command, name, [r.name for r in found[name]]] for name in sorted(found)]
    yield Table("Privileged options on macOS",
                "These daily options need root or change other processes, so macOS does not run them. "
                "The daily gate counts each as tested because it passes in every run on the other hosts.",
                ["Run", "Command", "Option", "Passes on"], rows, summary=True)

    rows = []
    for run in runs:
        for command, suite in run.suites.items():
            named = {}
            for case in core.cases[command] or []:
                status, reason = (suite.cases or {}).get(case, (None, None))
                if status == "unsupported":
                    named.setdefault(reason if reason in REASONS else UNEXPLAINED, []).append(case)
            rows += [[run.name, command, reason, ", ".join(named[reason])]
                     for reason in [*REASONS, UNEXPLAINED] if reason in named]
    yield Table("Known differences: unsupported cases", "", ["Run", "Command", "Reason", "Cases"], rows)
    yield Table("Known differences: host data",
                "The suites declare separate expected output for these cases on the named host.",
                ["Command", "Host", "Cases"],
                [[command, SYSTEMS[host], ", ".join(cases)] for (command, host), cases in core.host_data().items()])

    rows = []
    for name in LICENSES:
        path = core.root / name
        rows.append([name, digest(path.read_bytes()) if path.is_file() else "missing"])
    yield Table("License and notices", "The core's license is MIT OR Apache-2.0 once these files are in place.", ["File", "SHA-256"], rows, summary=True)

    artifacts = data["artifacts"]
    yield Table("Artifact checksums", "", ["Binary", "Host", "Bytes", "SHA-256"],
                [[name, target_name(a["target"]), f"{size:,}", sha]
                 for a in artifacts for name, (size, sha) in a["files"].items()], folded=True)
    yield Table("Record checksums", "", ["Run", "Command", "SHA-256"],
                [[r.name, (c, f"{r.link}/{c}.json") if r.link else c, s.sha256]
                 for r in runs for c, s in r.suites.items() if s.sha256]
                + [[r.name, ("case table", f"{r.link}.tsv") if r.link else "case table", r.table]
                   for r in runs if r.table], folded=True)


STYLE = """
:root { color-scheme: light dark; --line: #8885; --bad: #b3261e; --good: #1b6e3c; }
@media (prefers-color-scheme: dark) { :root { --bad: #ff9a90; --good: #7fd6a2; } }
body { font: 15px/1.5 system-ui, sans-serif; max-width: 76rem; margin: 2rem auto; padding: 0 1rem; }
h1 { margin-bottom: .2rem; } h2 { margin-top: 2.2rem; font-size: 1.15rem; }
.scroll { overflow-x: auto; }
table { border-collapse: collapse; font-variant-numeric: tabular-nums; }
th, td { text-align: left; vertical-align: top; padding: .3rem .7rem; border-bottom: 1px solid var(--line); }
td ul { margin: 0; padding-left: 1.1rem; }
.bad { color: var(--bad); font-weight: 600; } .good { color: var(--good); font-weight: 600; }
.hash { font: 12px ui-monospace, monospace; overflow-wrap: anywhere; }
"""


def html_cell(value):
    if isinstance(value, list):
        return "<td><ul>" + "".join(f"<li>{html.escape(v)}</li>" for v in value) + "</ul></td>"
    if isinstance(value, tuple):
        return f'<td><a href="{html.escape(value[1])}">{html.escape(value[0])}</a></td>'
    kind = ""
    if value in ("open", "miss", "missing", "error", "no record") or value.endswith("failed") or "incomplete" in value:
        kind = ' class="bad"'
    elif value in ("met", "pass"):
        kind = ' class="good"'
    elif re.fullmatch(r"(sha256:)?[0-9a-f]{40,}", value):
        kind = ' class="hash"'
    return f"<td{kind}>{html.escape(value)}</td>"


def headline(sections):
    states = [row[1] for row in sections[0].rows]
    left = states.count("open")
    return f"{len(states) - left} of {len(states)} criteria met, {left} open."


def render_html(data, sections):
    out = ['<!doctype html>\n<html lang="en"><head><meta charset="utf-8">'
           '<meta name="viewport" content="width=device-width, initial-scale=1">'
           f"<title>Breenix Wonderland release evidence</title><style>{STYLE}</style></head><body>",
           f"<h1>Breenix Wonderland release evidence</h1><p><strong>{headline(sections)}</strong></p>",
           f'<p>Breenix commit <span class="hash">{data["commit"]}</span><br>Public repository commit '
           f'<span class="hash">{data["mirror"] or "not recorded"}</span></p>']
    for table in sections:
        out.append(f"<h2>{table.title}</h2>")
        if table.note:
            link = ' <a href="{1}">{0}</a>.'.format(*table.link) if table.link else ""
            out.append(f"<p>{table.note}{link}</p>")
        if not table.rows:
            out.append("<p>None recorded.</p>")
            continue
        body = ('<div class="scroll"><table><thead><tr>' + "".join(f"<th>{h}</th>" for h in table.head)
                + "</tr></thead><tbody>\n"
                + "\n".join("<tr>" + "".join(map(html_cell, row)) + "</tr>" for row in table.rows)
                + "\n</tbody></table></div>")
        out.append(f"<details><summary>{plural(len(table.rows), 'row')}</summary>{body}</details>" if table.folded else body)
    return "\n".join(out) + "\n</body></html>\n"


def render_markdown(data, sections):
    out = ["# Breenix Wonderland release evidence", f"**{headline(sections)}**",
           f"Breenix commit `{data['commit']}`. Public repository commit "
           + (f"`{data['mirror']}`." if data["mirror"] else "not recorded.")]
    for table in sections:
        if not table.summary:
            continue
        out.append(f"## {table.title}")
        if table.note:
            out.append(table.note + (" [{}]({}).".format(*table.link) if table.link else ""))
        if not table.rows:
            out.append("None recorded.")
            continue
        lines = [table.head, ["---"] * len(table.head)]
        lines += [["<br>".join(v) if isinstance(v, list) else v for v in row] for row in table.rows]
        out.append("\n".join("| " + " | ".join(line) + " |" for line in lines))
    return "\n\n".join(out) + "\n"


def refuse_private(text):
    """A last check behind the field checks, before anything is written."""
    if re.search(r"/(Users|home|private|var/folders|tmp)/|[\w.+-]+@[\w-]+\.\w", text):
        raise ValueError("refusing to write a local path or an address")
    for token in re.findall(r"[0-9A-Fa-f:.]{3,}", text):
        try:
            ipaddress.ip_address(token.strip("."))
        except ValueError:
            continue
        raise ValueError("refusing to write an IP address")


def rematch(data, core):
    """Replace only option evidence in memory, preserving recorded results and hashes."""
    if core.root.resolve() != ROOT / "userland":
        raise ValueError("rematching requires the checkout's suites")
    runner = build_matcher()
    maps = {}
    for run in data["runs"]:
        if run.commit != data["commit"]:
            raise ValueError("rematching requires records at the release commit")
        for command, suite in run.suites.items():
            if suite.options is None:
                continue
            key = command, run.target[0]
            if key not in maps:
                path = core.root / command / "suite"
                subprocess.run(["git", "diff", "--quiet", run.commit, "--", path], cwd=ROOT, check=True)
                maps[key] = json.loads(subprocess.check_output([runner, "--option-map", path, run.target[0]]))
            suite.options = coverage(command, suite.cases, maps[key])


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("manifest", type=Path)
    parser.add_argument("--out", type=Path, default=ROOT / "target/release-page")
    parser.add_argument("--userland", type=Path, default=ROOT / "userland")
    parser.add_argument("--rematch", action="store_true",
                        help="rescore unchanged suites with breplay --option-map without executing cases")
    opts = parser.parse_args()
    out = opts.out.resolve()
    if out.is_relative_to(ROOT) and not out.is_relative_to(ROOT / "target"):
        parser.error("generated pages belong under target/")
    core = Core(opts.userland)
    data = load(opts.manifest, core)
    if opts.rematch:
        rematch(data, core)
    sections = list(tables(data, core))
    pages = {"index.html": render_html(data, sections), "summary.md": render_markdown(data, sections)}
    for text in pages.values():
        refuse_private(text)
    out.mkdir(parents=True, exist_ok=True)
    for name, text in pages.items():
        (out / name).write_text(text)
    print(headline(sections))


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.CalledProcessError) as error:
        sys.exit(f"release-page: {type(error).__name__}: {error}")
