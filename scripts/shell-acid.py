#!/usr/bin/env python3
"""Run the shell acid battery against psh as sh on one host, and score it.

    python3 scripts/shell-acid.py macos
    python3 scripts/shell-acid.py linux [--image IMAGE]
    python3 scripts/shell-acid.py breenix [--guest ALIAS]

The suites are the directories of tests/shell-acid that hold *.test files. This
builds psh for the host, runs each case once, compares standard output, standard
error, and the exit status byte for byte, and writes the score record through
release_records.py. Smoosh is scored by the rules of its own runner. The linux
host also scores dash and bash --posix, by the same rules and in the same run.
tests/shell-acid/README.md describes the layout, the rules, and the record.

Only a full run from a clean checkout writes a record. Each run writes what every
case expected and did to target/shell-acid/HOST.json, which git ignores, and for
a reference shell to dash.json or bash.json there.
"""
import argparse
from dataclasses import dataclass, field
import hashlib
import io
import json
import os
from pathlib import Path
import platform
import secrets
import shlex
import shutil
import subprocess
import sys
import tarfile
import tempfile

from release_records import ACID_SUITES, save_acid, tally_acid

ROOT = Path(__file__).resolve().parents[1]
BATTERY = ROOT / "tests/shell-acid"
RUNNER = BATTERY / "runner"
SUFFIX = {"stdout": ".out", "stderr": ".err"}
DATA = (".test", ".ec", *SUFFIX.values())
# The image that psh's own expected output and the fuzz suite come from.
IMAGE = "sha256:2ebb339fb1200ef3c48f1793889e013bba1fb8ab1cef00f54a7099568c76ea2a"
# The image's own shells, which the linux host scores beside psh.
REFERENCES = {"dash": ("/bin/dash",), "bash --posix": ("/bin/bash", "--posix")}
# Seconds for each case. Smoosh's runner sets its own. An Oils case can sleep for longer.
LIMIT = {"smoosh": 5, "oils": 60, "fuzz": 60}
# What the score depends on. A record names the commit, so these must match it.
INPUTS = ("userland", "libs", "toolchain", "tools/bdev", "tests/shell-acid", "scripts/shell-acid.py",
          "scripts/release_records.py")


@dataclass
class Case:
    suite: str
    name: str
    expected: dict
    # Streams that the suite does not assert. They are not compared.
    unasserted: tuple = ()
    directory: str = "-"
    limit: int = 60
    # The POSIX.1-2024 section that leaves the case open, and the streams it leaves open.
    section: str | None = None
    open: tuple = ()
    # The POSIX.1-2017 section, where the later version changed the rule that the case tests.
    section_2017: str | None = None

    @property
    def path(self):
        return f"cases/{self.suite}/{self.name}.test"


@dataclass
class Suite:
    name: str
    cases: dict = field(default_factory=dict)
    upstream: str | None = None


def table(path, columns):
    """The rows of a tab-separated file whose first line is a # header."""
    rows = {}
    if path.is_file():
        for line in path.read_text().splitlines()[1:]:
            fields = line.split("\t")
            if len(fields) != columns or fields[0] in rows:
                raise ValueError(f"bad or repeated row in {path.name}: {line}")
            rows[fields[0]] = fields[1:]
    return rows


def load(name, battery=BATTERY):
    root = battery / name
    suite = Suite(name)
    if (root / "COMMIT").is_file():
        suite.upstream = (root / "COMMIT").read_text().strip()
    if name != "fuzz":
        # The vendored suites do not grow, so a lost case must not shorten the score.
        listed = set(table(root / "files.tsv", 1))
        held = {path.name for path in root.glob("*") if path.suffix in DATA}
        if not listed or listed != held:
            raise ValueError(f"{name}/files.tsv disagrees with the suite's files: {sorted(listed ^ held)}")
    index = table(root / "cases.tsv", 7)
    unspecified = table(root / "unspecified.tsv", 5)
    for path in sorted(root.glob("*.test")):
        case = path.name.removesuffix(".test")
        files = {stream: root / (case + suffix) for stream, suffix in SUFFIX.items()}
        status = root / f"{case}.ec"
        expected = {stream: file.read_bytes() if file.is_file() else b"" for stream, file in files.items()}
        expected["status"] = f"exit {int(status.read_text()) if status.is_file() else 0}"
        row = index.get(case)
        if name == "smoosh":
            # Smoosh's runner compares a stream only when the case has a file for it.
            unasserted = tuple(s for s, file in files.items() if not file.is_file())
        else:
            unasserted = tuple(s for s in SUFFIX if row and s in row[3].split(","))
        streams, section, section_2017, _ = unspecified.get(case, ("", None, "-", ""))
        marked = tuple(streams.split(",")) if streams else ()
        if not set(marked) <= {*SUFFIX, "status"} - set(unasserted):
            raise ValueError(f"{name}/unspecified.tsv marks a stream that is not compared: {case}")
        suite.cases[case] = Case(
            name, case, expected, unasserted=unasserted, directory=row[4] if row else "-", limit=LIMIT[name],
            section=section, open=marked, section_2017=None if section_2017 == "-" else section_2017)
    for kind, rows in (("cases.tsv", index), ("unspecified.tsv", unspecified)):
        if unknown := sorted(set(rows) - set(suite.cases)):
            raise ValueError(f"{name}/{kind} names cases that do not exist: {unknown}")
    if index and set(index) != set(suite.cases):
        raise ValueError(f"{name}/cases.tsv leaves out a case")
    return suite


def score(case, status, stdout, stderr):
    """One case's row in the record."""
    actual = {"stdout": stdout, "stderr": stderr, "status": status}
    differs = [key for key in ("stdout", "stderr", "status")
               if key not in case.unasserted and actual[key] != case.expected[key]]
    # A mark covers only its own streams, and no section leaves a crash or a hang open.
    if differs and set(differs) <= set(case.open) and status.startswith("exit "):
        return {"result": "unspecified", "differs": differs, "section": case.section,
                **({"section_2017": case.section_2017} if case.section_2017 else {})}
    row = {"result": "fail" if differs else "pass"}
    if differs:
        row["differs"] = differs
    elif wrote := [stream for stream in case.unasserted if actual[stream]]:
        row["unasserted"] = wrote
    return row


def command(*words, **options):
    return subprocess.run([str(w) for w in words], check=True, **options)


def output(*words, **options):
    return command(*words, stdout=subprocess.PIPE, **options).stdout


def cargo(manifest, *words, target=None):
    """Build one binary and return its path."""
    words = ["cargo", "build", "--release", "--offline", "-j", "8", "--message-format=json-render-diagnostics",
             "--manifest-path", manifest, *words, *(["--target", target] if target else [])]
    env = {**os.environ, "CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER": "rust-lld",
           "CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_LINKER": "rust-lld"}
    built = [json.loads(line) for line in output("nice", "-n", "15", *words, env=env, cwd=ROOT).splitlines()]
    found = [item["executable"] for item in built if item.get("executable")]
    if len(found) != 1:
        raise ValueError(f"expected one executable from {manifest}")
    return Path(found[0])


def build(target=None):
    psh = cargo(ROOT / "userland/Cargo.toml", "--locked", "-p", "psh", target=target)
    return psh, cargo(RUNNER / "Cargo.toml", target=target)


def stage(directory, cases, programs=()):
    """The files that the runner reads, in the same places on every host."""
    for suite in {case.suite for case in cases}:
        (directory / "cases" / suite).mkdir(parents=True)
    for case in cases:
        shutil.copyfile(BATTERY / case.suite / f"{case.name}.test", directory / case.path)
    # The Oils format feeds a case to the shell's standard input, as its harness
    # does. The others are script files.
    # The fuzz suite records its results in the C locale.
    lines = [f"{c.path}\t{'stdin' if c.suite == 'oils' else 'file'}\t"
             f"{'C' if c.suite == 'fuzz' else 'C.UTF-8'}\t{c.directory}\t{c.limit}\n" for c in cases]
    (directory / "plan").write_text("".join(lines))
    for name, path in programs:
        shutil.copy(path, directory / name)


def collect(words, cases, **options):
    """Run the runner and read its line for each case."""
    process = subprocess.Popen([str(w) for w in words], stdout=subprocess.PIPE, text=True, **options)
    results = {}
    try:
        for line in process.stdout:
            path, status, out, err = line.rstrip("\n").split("\t")
            results[path] = status, bytes.fromhex(out), bytes.fromhex(err)
            if sys.stderr.isatty():
                print(f"\r{len(results)} of {len(cases)}", end="", file=sys.stderr, flush=True)
    finally:
        if sys.stderr.isatty():
            print(file=sys.stderr)
        code = process.wait()
    if code or set(results) != {case.path for case in cases}:
        raise ValueError(f"the runner ended with {code} after {len(results)} of {len(cases)} cases")
    return results


def fresh_path():
    """A new path without digits. A case sets IFS to digits and expands the shell's path."""
    return "/tmp/shell-acid-" + "".join(secrets.choice("ghjkmnpqrstuvwxyz") for _ in range(12))


def run_macos(cases, args):
    psh, runner = build()
    scratch = Path("/private" + fresh_path())
    scratch.mkdir()
    try:
        (scratch / "stage").mkdir()
        stage(scratch / "stage", cases, [("psh", psh), ("runner", runner)])
        facts = {"arch": {"arm64": "aarch64"}.get(platform.machine(), platform.machine()),
                 "binary": digest(psh), "version": platform.mac_ver()[0]}
        words = [scratch / "stage/runner", scratch / "stage", scratch / "work", scratch / "stage/psh"]
        return {"psh": collect(words, cases)}, facts
    finally:
        shutil.rmtree(scratch)


def run_linux(cases, args):
    image, machine = output("docker", "image", "inspect", "--format", "{{.Id}} {{.Architecture}}",
                            args.image, text=True).split()
    arch = {"arm64": "aarch64", "amd64": "x86_64"}[machine]
    with tempfile.TemporaryDirectory(prefix="shell-acid-") as scratch:
        scratch = Path(scratch)
        psh, runner = build(f"{arch}-unknown-linux-musl")
        stage(scratch, cases, [("psh", psh), ("runner", runner)])
        # An unprivileged account, no network, and a private writable directory.
        # --init reaps the processes that a case leaves behind.
        words = ["docker", "run", "--rm", "--init", "--pull=never", "--network=none", "--cap-drop=ALL",
                 "--user=1000:1000", "--read-only", "--tmpfs=/tmp:exec,mode=1777,size=512m",
                 f"--volume={scratch}:/stage:ro", "--entrypoint=/stage/runner", image, "/stage", "/tmp/work"]
        results = {shell: collect([*words, *program], cases)
                   for shell, program in {"psh": ("/stage/psh",), **REFERENCES}.items()}
        return results, {"arch": arch, "binary": digest(psh), "image": image}


def run_breenix(cases, args):
    """Sync the checkout with bdev, then build and run on the guest itself.

    Everything in the account's home goes under bdev's own source and cache.
    """
    config = json.loads((Path.home() / f".config/breenix-devbox/{args.guest}.json").read_text())
    source, cache = config["source"], config["cache"]
    options = ["-F", config["ssh_config"]] if "ssh_config" in config else []
    place, work = f"{cache}/shell-acid", fresh_path()

    def remote(*words):
        return ["ssh", *options, "-T", "-o", "BatchMode=yes", "--", config["host"], shlex.join(words)]

    def script(text):
        return remote("/bin/sh", "-ec", text)

    bdev = cargo(ROOT / "tools/bdev/Cargo.toml", "--locked")
    command(bdev, "--host", args.guest, "sync", "--delete", cwd=ROOT, stdout=sys.stderr)
    with tempfile.TemporaryDirectory(prefix="shell-acid-") as scratch:
        scratch = Path(scratch)
        stage(scratch, cases)
        (scratch / "runner").mkdir()
        shutil.copy(RUNNER / "Cargo.toml", scratch / "runner")
        shutil.copytree(RUNNER / "src", scratch / "runner/src")
        archive = io.BytesIO()
        with tarfile.open(fileobj=archive, mode="w", format=tarfile.USTAR_FORMAT) as tar:
            tar.add(scratch, ".")
    command(*script(f"rm -rf {place}; mkdir -p {place}; tar -C {place} -xf -"), input=archive.getvalue())
    try:
        bcargo = f"nice -n 15 /bin/sh {source}/userland/btest/bootstrap/bcargo build --release --offline"
        command(*script(f"cd {source}/userland; {bcargo} --frozen -p psh --target-dir {cache}/target"),
                stdout=sys.stderr)
        command(*script(f"cd {place}/runner; {bcargo} --target-dir {place}/target"), stdout=sys.stderr)
        built = "*-breenix/release"
        command(*script(f"cp {cache}/target/{built}/psh {place}/psh"))
        binary = output(*remote("sha256sum", f"{place}/psh"), text=True).split()[0]
        arch = output(*remote("uname", "-m"), text=True).strip()
        run = f"exec {place}/target/{built}/shell-acid-runner {place} {work} {place}/psh"
        results = {"psh": collect(script(run), cases)}
    finally:
        command(*script(f"rm -rf {place} {work}"))
    return results, {"arch": arch, "binary": binary}


def digest(path):
    return hashlib.sha256(path.read_bytes()).hexdigest()


def show(data):
    return data if isinstance(data, str) else data.decode("utf-8", "backslashreplace")


def tabulate(results, suites, cases, name):
    """Score one shell. Write its details to NAME.json, print its counts, and return its suites."""
    rows, details = {}, {}
    for case in cases:
        got = results[case.path]
        row = rows.setdefault(case.suite, {})[case.name] = score(case, *got)
        details[f"{case.suite}/{case.name}"] = {
            **row, "expected": {k: show(v) for k, v in case.expected.items() if k not in case.unasserted},
            "actual": dict(zip(("status", "stdout", "stderr"), map(show, got)))}
    report = ROOT / "target/shell-acid" / f"{name}.json"
    report.parent.mkdir(parents=True, exist_ok=True)
    report.write_text(json.dumps(details, indent=1))
    scores = {suite.name: {"upstream": suite.upstream, **tally_acid(rows[suite.name]), "cases": rows[suite.name]}
              for suite in suites if suite.name in rows}
    for suite, row in scores.items():
        print(f"{name} {suite}: {row['passed']} of {len(row['cases'])} passed, {row['failed']} failed, "
              f"{row['unspecified']} unspecified")
    print(f"details: {report.relative_to(ROOT)}")
    return scores


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    hosts = {"macos": run_macos, "linux": run_linux, "breenix": run_breenix}
    parser.add_argument("host", choices=hosts)
    parser.add_argument("--image", default=IMAGE, help="the container image, by ID or name")
    parser.add_argument("--guest", default="arm64-dev", help="the bdev host alias")
    parser.add_argument("--only", nargs="+", metavar="SUITE[/CASE]", help="run part of the battery")
    args = parser.parse_args()

    suites = [suite for suite in map(load, ACID_SUITES) if suite.cases]
    cases = [case for suite in suites for case in suite.cases.values()
             if not args.only or {case.suite, f"{case.suite}/{case.name}"} & set(args.only)]
    if not cases:
        parser.error("no such case")
    status = output("git", "status", "--porcelain", "--", *INPUTS, cwd=ROOT, text=True)
    commit = output("git", "rev-parse", "HEAD", cwd=ROOT, text=True).strip()
    results, facts = hosts[args.host](cases, args)

    scores = {shell: tabulate(got, suites, cases, args.host if shell == "psh" else shell.split()[0])
              for shell, got in results.items()}
    record = {"format": 2, "commit": commit, "host": args.host, "shell": "psh", **facts, "suites": scores.pop("psh")}
    if scores:
        record["references"] = scores
    if args.only:
        print("no record: this was not a full run of psh")
    elif status:
        print("no record: the checkout has changes")
    else:
        print(f"record: {save_acid(record).relative_to(ROOT)}")


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, KeyError, subprocess.CalledProcessError) as error:
        sys.exit(f"shell-acid: {error}")
