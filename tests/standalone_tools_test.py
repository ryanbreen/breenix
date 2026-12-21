"""What breplay and bcapture, the standalone tools, reach outside Breenix Wonderland.

Each tool moves to Wonderland whole and builds and runs on macOS, Linux, and FreeBSD from
Wonderland's packages and files alone. Before the cut, in Breenix's tree, the rules in
scripts/wonderland.tsv say which paths are Wonderland's and which tools move (the moves
rows). Wonderland's own tree has no rules file: every path in it is Wonderland's, and its
tools are the locked Cargo packages under tools/.
"""

import json
import os
from pathlib import Path
import re
import subprocess
from tempfile import TemporaryDirectory
import unittest


REPOSITORY = Path(__file__).resolve().parents[1]
# Breenix's rules until the cut. Wonderland's tree has no rules file.
RULES = REPOSITORY / "scripts/wonderland.tsv"
TRACKED = set(subprocess.check_output(["git", "ls-files", "-z", "--", "*Cargo.lock"],
                                      cwd=REPOSITORY, text=True).split("\0"))


def cargo_metadata(root, *flags):
    return json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--offline", "--frozen",
         "--all-features", *flags, "--manifest-path", str(root / "Cargo.toml")],
        cwd=root,
    ))


def rule_rows(rules):
    """The (kind, path) rows of a rules file."""
    return [tuple(line.split("\t")[:2]) for line in rules.read_text(encoding="utf-8").splitlines()
            if line and not line.startswith("#")]


def wonderland_paths(repository, rules, extra=()):
    """A test for paths in Wonderland. With a rules file (Breenix's tree before the cut):
    the root, moves, and copies rows, less the owned rows, plus the extra directories.
    Without one (Wonderland's tree): every path in the repository."""
    if not rules.is_file():
        return lambda path: path.is_relative_to(repository)
    rows = rule_rows(rules)
    roots = [repository / path for kind, path, *_ in rows if kind in ("root", "moves", "copies")]
    owned = [repository / path for kind, path, *_ in rows if kind == "owned"]
    roots += [repository / path for path in extra]
    return lambda path: (any(path.is_relative_to(root) for root in roots)
                         and not any(path.is_relative_to(directory) for directory in owned))


# Rust reads these source files outside the module tree, and Cargo metadata does
# not list them.
SOURCE_INCLUDE = re.compile(
    r'#\[path\s*=\s*"([^"]+)"\s*\]|\binclude(?:_str|_bytes)?!\(\s*"([^"]+)"')
# Comments and literals, whose braces and brackets are not Rust's.
UNCODE = re.compile(r'//[^\n]*|/\*.*?\*/|\bb?r(#*)".*?"\1|b?"(?:\\.|[^\\"])*"'
                    r"|b?'(?:\\.|[^\\'\n])'", re.S)
# The hosts that build a standalone tool's dependencies, without cfg(test).
HOSTS = ("macos", "linux", "freebsd")


def cfg_value(predicate, host):
    """True or False when the predicate is known on the host, None when the scan
    cannot tell (features, for one)."""
    predicate = predicate.strip()
    call = re.fullmatch(r"(all|any|not)\s*\((.*)\)", predicate, re.S)
    if call:
        terms, depth, start = [], 0, 0
        for i, c in enumerate(call[2] + ","):
            depth += (c == "(") - (c == ")")
            if c == "," and depth == 0:
                if call[2][start:i].strip():
                    terms.append(cfg_value(call[2][start:i], host))
                start = i + 1
        if call[1] == "not":
            return None if len(terms) != 1 or terms[0] is None else not terms[0]
        wanted = call[1] == "any"
        if wanted in terms:
            return wanted
        return None if None in terms else not wanted
    pair = re.fullmatch(r'(target_os|target_family)\s*=\s*"([^"]*)"', predicate)
    if pair:
        return pair[2] == (host if pair[1] == "target_os" else "unix")
    return {"test": False, "unix": True, "windows": False}.get(predicate)


OUTER_ATTRIBUTE, INNER_ATTRIBUTE = re.compile(r"#!?\["), re.compile(r"\s*#!\[")


def attributes_exclude(text, code, start, end, inner=False):
    """Whether an attribute between start and end keeps its item out of every
    host build: #[test], or a cfg that is false on each host. With inner, only
    the inner attributes that lead the span count."""
    pattern = INNER_ATTRIBUTE.match if inner else OUTER_ATTRIBUTE.search
    while match := pattern(code, start, end):
        depth = 0
        for start in range(match.end() - 1, end):
            depth += (code[start] == "[") - (code[start] == "]")
            if depth == 0:
                break
        body = text[match.end():start].strip()
        cfg = re.fullmatch(r"cfg\s*\((.*)\)", body, re.S)
        if body == "test" or (cfg and all(cfg_value(cfg[1], host) is False for host in HOSTS)):
            return True
        start += 1
    return False


def element(code, position, step):
    """Where the statement, item, field, or argument around position ends in the
    direction of step (-1 or 1): at a separator or an unmatched bracket, outside
    the bracketed groups it passes."""
    opening, closing = ("([", ")]") if step > 0 else (")]", "([")
    depth, i = 0, position
    while (i > 0) if step < 0 else (i < len(code)):
        c = code[i - 1] if step < 0 else code[i]
        if c in opening:
            depth += 1
        elif c in closing:
            if depth == 0:
                break
            depth -= 1
        elif depth == 0 and c in ";{},":
            break
        i += step
    return i


def built_on_hosts(text, code, position):
    """Whether the include at position can reach a host build: no #[test] or
    host-false cfg on its own statement or item, on a block around it, or as an
    inner attribute of the file or such a block. Any gate the scan does not read
    counts as built."""
    if attributes_exclude(text, code, element(code, position, -1), element(code, position, 1)):
        return False
    depth, scopes = 0, [0]
    for i in range(position - 1, -1, -1):
        if code[i] == "}":
            depth += 1
        elif code[i] == "{":
            if depth:
                depth -= 1
                continue
            if attributes_exclude(text, code, element(code, i, -1), i):
                return False
            scopes.append(i + 1)
    return not any(attributes_exclude(text, code, scope, position, inner=True)
                   for scope in scopes)


def foreign_sources(directory, repository, wonderland, library_only=False):
    """(source, included file) pairs that a package's sources read from outside Wonderland.

    For a dependency, library_only leaves out its tests, examples, and benches, and
    includes that #[test] or a cfg false on every host keeps out of the build.
    """
    found = []
    for source in sorted(directory.rglob("*.rs")):
        parts = source.relative_to(directory).parts
        if "target" in parts or (library_only and parts[0] in ("tests", "examples", "benches")):
            continue
        text = source.read_text(encoding="utf-8")
        code = UNCODE.sub(lambda m: re.sub(r"[^\n]", " ", m[0]), text)
        for match in SOURCE_INCLUDE.finditer(text):
            included = Path(os.path.normpath(source.parent / (match[1] or match[2])))
            if wonderland(included) or (library_only
                                        and not built_on_hosts(text, code, match.start())):
                continue
            found.append((os.path.relpath(source, repository),
                          os.path.relpath(included, repository)))
    return found


def foreign_packages(manifest, repository, rules, extra=()):
    """What a standalone tool reaches outside Wonderland, as (package, path) pairs for
    path packages and (source, file) pairs for files that sources include.

    Edges gated to Breenix are left out: Wonderland resolves them to its placeholder
    library and never builds them. The tool moves whole, so every file of its own is
    scanned. Each Wonderland package it reaches is scanned as the hosts build it; see
    foreign_sources.
    """
    wonderland = wonderland_paths(repository, rules, extra)
    # Without --filter-platform, Cargo lists target-specific edges too.
    metadata = cargo_metadata(manifest.parent)
    packages = {Path(package["manifest_path"]).parent: package for package in metadata["packages"]}
    start = manifest.parent.resolve()
    seen, pending = {start}, [start]
    foreign = set(foreign_sources(start, repository, wonderland))
    while pending:
        directory = pending.pop()
        for dependency in packages[directory]["dependencies"]:
            path = dependency.get("path")
            if not path or dependency["target"] == 'cfg(target_os = "breenix")':
                continue
            path = Path(path)
            if not wonderland(path):
                foreign.add((packages[directory]["name"], path.relative_to(repository).as_posix()))
            elif path not in seen and path in packages:
                seen.add(path)
                pending.append(path)
                foreign.update(foreign_sources(path, repository, wonderland, library_only=True))
    return sorted(foreign)


class StandaloneToolsTest(unittest.TestCase):
    def test_moving_packages_depend_on_no_breenix_package(self):
        # Each locked Cargo package under a moves row (breplay and bcapture) moves to
        # Wonderland whole, so on macOS, Linux, and FreeBSD it builds and runs from
        # Wonderland's packages and files alone. In Wonderland's tree they are the locked
        # packages under tools/. Cargo resolves each offline against its committed lock.
        # The shell acid battery's runner and fuzz packages have no committed lock, so
        # wonderland-import.py --carve-check reads their sources instead.
        repository = REPOSITORY
        moving = ([path for kind, path in rule_rows(RULES) if kind == "moves"]
                  if RULES.is_file() else ["tools/"])
        manifests = sorted(manifest for row in moving if row.endswith("/")
                           for manifest in (repository / row).rglob("Cargo.toml")
                           if "target" not in manifest.relative_to(repository / row).parts
                           and (manifest.parent / "Cargo.lock").relative_to(repository).as_posix()
                           in TRACKED)
        self.assertIn(repository / "tools/breplay/Cargo.toml", manifests)
        for manifest in manifests:
            with self.subTest(manifest.parent.relative_to(repository).as_posix()):
                self.assertEqual(foreign_packages(manifest, repository, RULES), [],
                                 "edges outside Wonderland")

    def test_included_sources_outside_wonderland_are_found(self):
        with TemporaryDirectory() as directory:
            repository = Path(directory).resolve()
            rules = repository / "rules.tsv"
            rules.write_text("root\tuserland/\tcommands\nowned\tuserland/runner/\trunner\n",
                             encoding="utf-8")
            tool = repository / "tools/tool/src"
            tool.mkdir(parents=True)
            (tool / "main.rs").write_text(
                '#[path = "../../../userland/runner/src/pty.rs"]\nmod pty;\n'
                '#[path = "../../../userland/crates/x/src/ok.rs"]\nmod ok;\n'
                'const A: &str = include_str!("../../../libs/x/data");\n'
                'const B: &[u8] = include_bytes!("../../../userland/data/b");\n'
                'const C: &[u8] = include_bytes!("../../../../outside/c");\n',
                encoding="utf-8")
            wonderland = wonderland_paths(repository, rules, ["tools/tool"])
            self.assertEqual(foreign_sources(tool.parent, repository, wonderland), [
                ("tools/tool/src/main.rs", "userland/runner/src/pty.rs"),
                ("tools/tool/src/main.rs", "libs/x/data"),
                ("tools/tool/src/main.rs", "../outside/c"),
            ])
            # Wonderland's tree, with no rules: only a file outside the repository.
            wonderland = wonderland_paths(repository, repository / "absent.tsv")
            self.assertEqual(foreign_sources(tool.parent, repository, wonderland), [
                ("tools/tool/src/main.rs", "../outside/c"),
            ])

    @staticmethod
    def tool_through_harness(repository, harness, extra=()):
        """A tool whose one dependency is bu-harness with the given lib.rs, and
        extra (path, text) files in bu-harness."""
        rules = repository / "rules.tsv"
        rules.write_text("root\tuserland/\tcommands\nowned\tuserland/runner/\trunner\n",
                         encoding="utf-8")
        tool, crate = repository / "tools/tool", repository / "userland/crates/bu-harness"
        for directory, text in (
            (tool, '[package]\nname = "tool"\nversion = "0.1.0"\nedition = "2021"\n'
                   '[workspace]\n[dependencies]\n'
                   'bu-harness = { path = "../../userland/crates/bu-harness" }\n'),
            (crate, '[package]\nname = "bu-harness"\nversion = "0.1.0"\nedition = "2021"\n'),
        ):
            (directory / "src").mkdir(parents=True)
            (directory / "Cargo.toml").write_text(text, encoding="utf-8")
        (tool / "src/main.rs").write_text("fn main() {}\n", encoding="utf-8")
        (crate / "src/lib.rs").write_text(harness, encoding="utf-8")
        for path, text in extra:
            (crate / path).parent.mkdir(parents=True, exist_ok=True)
            (crate / path).write_text(text, encoding="utf-8")
        subprocess.run(["cargo", "generate-lockfile", "--offline", "--quiet"],
                       cwd=tool, check=True)
        return foreign_packages(tool / "Cargo.toml", repository, rules, ["tools/tool"])

    def test_included_sources_through_dependencies_are_found(self):
        # breplay reaches btest (an owned runner here) through bu-harness, so an include
        # planted there is as much breplay's as one in its own sources.
        with TemporaryDirectory() as directory:
            repository = Path(directory).resolve()
            found = self.tool_through_harness(
                repository,
                '#[path = "../../../runner/src/pty.rs"]\nmod pty;\n'
                'include!("../../../../libs/x/table.rs");\n')
            self.assertEqual(found, [
                ("userland/crates/bu-harness/src/lib.rs", "libs/x/table.rs"),
                ("userland/crates/bu-harness/src/lib.rs", "userland/runner/src/pty.rs"),
            ])

    def test_dependency_includes_outside_host_builds_are_left_out(self):
        # breplay builds a dependency's library for macOS, Linux, and FreeBSD,
        # but not its tests, examples, or Breenix code. A gate the scan cannot
        # read counts as built.
        x = "../../../../libs/x/"
        harness = (
            f'#[cfg(target_os = "breenix")]\nconst A: &[u8] = include_bytes!("{x}a");\n'
            f'#[test]\nfn t() {{\n    let _ = include_str!("{x}b");\n}}\n'
            f'#[cfg(test)]\nmod tests {{\n    const C: &str = include_str!("{x}c");\n}}\n'
            'fn f(directory: bool) {\n    #[cfg(all(target_os = "breenix", not(test)))]\n'
            f'    if directory {{\n        g(include_bytes!("{x}d"));\n    }}\n}}\n'
            f'#[cfg(any(target_os = "breenix", target_os = "macos"))]\n'
            f'const F: &[u8] = include_bytes!("{x}f");\n'
            f'#[cfg(not(test))]\nconst G: &[u8] = include_bytes!("{x}g");\n'
            f'#[cfg(feature = "h")]\nconst H: &[u8] = include_bytes!("{x}h");\n'
            # A brace in a literal or comment opens no block around the include.
            f'#[cfg(test)]\nconst S: &str = "{{";\nconst I: &[u8] = include_bytes!("{x}i");\n'
            f"#[cfg(test)]\nconst B: char = '{{';\nconst K: &[u8] = include_bytes!(\"{x}k\");\n"
            f'#[cfg(test)]\nconst M: u8 = /* {{ */ 0;\nconst L: &[u8] = include_bytes!("{x}l");\n'
            # A gate on a later field, or on a block's first statement, is not the include's.
            f'const N: S = S {{ a: include_bytes!("{x}n"), #[cfg(test)] b: 0 }};\n'
            f'fn o() {{\n    #[cfg(test)]\n    let _a = 0;\n    let _b = include_bytes!("{x}o");\n}}\n'
        )
        with TemporaryDirectory() as directory:
            repository = Path(directory).resolve()
            found = self.tool_through_harness(repository, harness, [
                ("tests/t.rs", f'const E: &str = include_str!("{x}e");\n'),
                ("examples/e.rs", f'const E: &str = include_str!("{x}e");\n'),
                ("src/gated.rs", f'#![cfg(test)]\nconst J: &str = include_str!("{x}j");\n'),
            ])
            self.assertEqual(sorted(file for _, file in found),
                             ["libs/x/f", "libs/x/g", "libs/x/h", "libs/x/i", "libs/x/k",
                              "libs/x/l", "libs/x/n", "libs/x/o"])


if __name__ == "__main__":
    unittest.main()
