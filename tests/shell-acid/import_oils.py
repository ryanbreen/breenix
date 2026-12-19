#!/usr/bin/env python3
"""Select Oils spec cases and convert them to the shell acid battery's layout.

    python3 -I tests/shell-acid/import_oils.py OILS_CHECKOUT [--write]

A case is selected when the file records expectations for both dash and BusyBox
ash, those expectations agree, and they describe behavior that the shells have.
Each rule that drops a case is in RULES, and selection.tsv counts the cases each
one dropped, file by file. Without --write this prints those counts only.

It reads spec/*.test.sh and LICENSE.txt and nothing else. The format is described
in the project's spec/README.md and its wiki page "Spec Tests".
"""
import argparse
from collections import Counter
import json
from pathlib import Path
import re
import subprocess
import sys

HERE = Path(__file__).resolve().parent
SHELLS = ("dash", "ash")
STREAMS = ("stdout", "stderr")
LABEL = rb"(OK|BUG|N-I)(?:-\d+)?"
ASSERTION = re.compile(rb"## (?:" + LABEL + rb" ([a-z0-9./-]+) )?"
                       rb"(status|stdout|stderr|stdout-json|stderr-json|code|STDOUT|STDERR):(.*)")

# The first rule that applies drops the case. The order is the order of the columns.
RULES = {
    "one-shell": "the file does not record both dash and BusyBox ash",
    "disagree": "dash and BusyBox ash are expected to differ",
    "not-implemented": "the agreed result is recorded as N-I, a feature that both shells lack",
    "shell-name": "the script tests $SH for dash or ash, so psh would run other commands than they did",
    "other-files": "the case needs files outside spec/*.test.sh",
    "python2": "the script runs python2",
    "strace": "the script counts lines from strace, and a shell without it writes as many",
}


class Case:
    def __init__(self, title, line):
        self.title, self.line = title, line
        self.code = []
        # Keyed by shell and stream. Each value has a label and the expected result.
        self.expected = {}
        self.conflict = None

    def expect(self, label, shells, key, value):
        for shell in shells or [None]:
            if (shell, key) in self.expected:
                self.conflict = f"two values for {shell} {key} in {self.title!r}"
            self.expected[shell, key] = label, value

    def result(self, shell):
        """What the file expects of one shell. A missing key is one that it does not assert."""
        return {key: self.expected.get((shell, key), self.expected.get((None, key)))
                for key in ("status", *STREAMS)
                if (shell, key) in self.expected or (None, key) in self.expected}


def parse(data):
    """The shells that a spec file compares, the directory it expects, and its cases."""
    shells, directory, cases, case, block = set(), "-", [], None, None
    for number, line in enumerate(data.split(b"\n"), 1):
        if block is not None:
            # A block ends at END or at the next assertion. A line "# ..." in it is a comment.
            if not line.startswith(b"## "):
                if not line.startswith(b"# "):
                    block[3].append(line + b"\n")
                continue
            label, names, key, lines = block
            case.expect(label, names, key, b"".join(lines))
            block = None
            if line.rstrip(b" :") == b"## END":
                continue
        if line.startswith(b"#### "):
            case = Case(line[5:].strip().decode(), number)
            cases.append(case)
        elif case is None:
            if line.startswith(b"## compare_shells:"):
                shells = set(line.split(b":", 1)[1].decode().split())
            elif line.startswith(b"## legacy_tmp_dir:"):
                # Upstream makes _tmp for the cases of such a file.
                directory = "_tmp"
        elif match := ASSERTION.fullmatch(line):
            label, names, key, value = match.groups()
            label = label and label.decode()
            names = names and names.decode().split("/")
            key, value = key.decode(), value.strip()
            if key in ("STDOUT", "STDERR"):
                block = label, names, key.lower(), []
            elif key == "code":
                case.code = [value + b"\n"]
            elif key == "status":
                case.expect(label, names, key, int(value))
            elif key.endswith("-json"):
                case.expect(label, names, key[:-5], json.loads(value).encode())
            else:
                case.expect(label, names, key, value + b"\n")
        elif line.startswith(b"## ") and line.rstrip(b" :") != b"## END":
            raise ValueError(f"line {number}: unknown metadata {line!r}")
        elif line.rstrip(b" :") != b"## END":
            case.code.append(line + b"\n")
    if block is not None:
        raise ValueError("a block has no end")
    return shells, directory, cases


def names_shell(code):
    """Whether the script treats dash or ash apart by the value of $SH."""
    tests = re.findall(rb"case\s+\S*\$\{?SH\b.*?\besac\b", code, re.S)
    patterns = [p for test in tests for p in re.findall(rb"(?:\bin\b|;;|\n)\s*\(?([^()\n;]*)\)", test)]
    patterns += re.findall(rb"\$\{?SH\b[^\n]*=[^\n]*", code)
    return any(re.search(rb"(?<![\w-])(dash|ash)\b", pattern) for pattern in patterns)


def rejection(shells, case):
    if not set(SHELLS) <= shells:
        return "one-shell"
    if case.conflict:
        raise ValueError(case.conflict)
    dash, ash = (case.result(shell) for shell in SHELLS)
    if {k: v for k, (_, v) in dash.items()} != {k: v for k, (_, v) in ash.items()}:
        return "disagree"
    if any(label == "N-I" for label, _ in [*dash.values(), *ash.values()]):
        return "not-implemented"
    code = b"".join(case.code)
    if names_shell(code):
        return "shell-name"
    if b"REPO_ROOT" in code or b"spec/testdata" in code:
        return "other-files"
    if b"python2" in code:
        return "python2"
    if b"strace" in code:
        return "strace"
    return None


def convert(source):
    """Yield each file's name, its case count, the selected cases, and the dropped counts."""
    for path in sorted((source / "spec").glob("*.test.sh")):
        shells, directory, cases = parse(path.read_bytes())
        chosen, dropped = [], Counter()
        for number, case in enumerate(cases, 1):
            reason = rejection(shells, case)
            if reason:
                dropped[reason] += 1
            else:
                case.directory = directory
                chosen.append((f"{path.name.removesuffix('.test.sh')}-{number:02}", case))
        yield path.name, len(cases), chosen, dropped


def write(files, commit):
    out = HERE / "oils"
    out.mkdir(exist_ok=True)
    for old in [p for p in out.iterdir() if p.suffix in (".test", ".out", ".err", ".ec")]:
        old.unlink()
    index = ["#case\tfile\tline\tlabel\tunasserted\tdirectory\ttitle"]
    table = ["#file\tcases\tselected\t" + "\t".join(RULES)]
    for name, total, chosen, dropped in files:
        table.append("\t".join(map(str, (name, total, len(chosen), *(dropped[r] for r in RULES)))))
        for stem, case in chosen:
            (out / f"{stem}.test").write_bytes(b"".join(case.code))
            result = case.result("dash")
            for key, suffix in (("stdout", "out"), ("stderr", "err")):
                if key in result and result[key][1]:
                    (out / f"{stem}.{suffix}").write_bytes(result[key][1])
            if result.get("status", (None, 0))[1]:
                (out / f"{stem}.ec").write_text(f"{result['status'][1]}\n")
            label = next((label for label, _ in result.values() if label), None)
            unasserted = [key for key in STREAMS if key not in result]
            index.append("\t".join((stem, name, str(case.line), label or "-",
                                    ",".join(unasserted) or "-", case.directory, case.title)))
    held = sorted(p.name for p in out.iterdir() if p.suffix in (".test", ".out", ".err", ".ec"))
    (out / "files.tsv").write_text("\n".join(["#file", *held]) + "\n")
    (out / "cases.tsv").write_text("\n".join(index) + "\n")
    (out / "selection.tsv").write_text("\n".join(table) + "\n")
    (out / "COMMIT").write_text(commit + "\n")


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("source", type=Path, help="a checkout of github.com/oils-for-unix/oils")
    parser.add_argument("--write", action="store_true", help="replace the cases in tests/shell-acid/oils")
    args = parser.parse_args()
    files = list(convert(args.source))
    for name, total, chosen, dropped in files:
        if chosen or set(dropped) != {"one-shell"}:
            print(name, f"{len(chosen)} of {total}", dict(dropped))
    dropped = sum((d for *_, d in files), Counter())
    print(f"{sum(len(c) for _, _, c, _ in files)} of {sum(t for _, t, _, _ in files)} cases "
          f"in {len(files)} files", dict(dropped))
    if args.write:
        commit = subprocess.check_output(["git", "-C", args.source, "rev-parse", "HEAD"], text=True).strip()
        write(files, commit)


if __name__ == "__main__":
    try:
        main()
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"import_oils: {error}")
