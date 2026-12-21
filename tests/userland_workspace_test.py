"""Check that userland can build with the target sysroot alone."""

import json
import os
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import tomllib
import unittest


WORKSPACE = Path(__file__).resolve().parents[1] / "userland"
BOUNDARY = WORKSPACE.parent / "scripts/wonderland.tsv"
TRACKED = set(subprocess.check_output(["git", "ls-files", "-z", "--", "*Cargo.lock"],
                                      cwd=WORKSPACE.parent, text=True).split("\0"))


def boundary_rows(boundary, kind):
    """The paths of one kind of row in scripts/wonderland.tsv."""
    return [fields[1] for fields in (line.split("\t") for line in
                                     boundary.read_text(encoding="utf-8").splitlines())
            if len(fields) == 3 and fields[0] == kind]


# Breenix's own packages in the workspace, from the owned rows. The other members
# are Wonderland packages, and the test below refuses their edges to these.
BREENIX_OWNED = {path.removeprefix("userland/").rstrip("/") for path in boundary_rows(BOUNDARY, "owned")
                 if path.endswith("/") and (WORKSPACE.parent / path / "Cargo.toml").is_file()}


def cargo_metadata(root, *flags):
    return json.loads(subprocess.check_output(
        ["cargo", "metadata", "--format-version", "1", "--offline", "--frozen",
         "--all-features", *flags, "--manifest-path", str(root / "Cargo.toml")],
        cwd=root,
    ))


def dependency_features(metadata):
    members = set(metadata["workspace_members"])
    by_directory = {
        str(Path(package["manifest_path"]).parent): package
        for package in metadata["packages"]
    }
    features = set()
    for member in metadata["packages"]:
        if member["id"] not in members:
            continue
        for dependency in member["dependencies"]:
            package = by_directory.get(dependency.get("path"))
            if package is not None:
                key = dependency["rename"] or dependency["name"]
                features.update(f"{key}/{feature}" for feature in package["features"])
    return sorted(features)


def check_workspace(root):
    lock = root / "Cargo.lock"
    with lock.open("rb") as file:
        locked = tomllib.load(file).get("package", [])
    problems = [
        f"locked package {package['name']} is not a path package"
        for package in locked
        if "source" in package or "checksum" in package
    ]
    if problems:
        return problems

    # Resolve the full graph, including path dependencies outside the workspace
    # and target-specific dependencies. Cargo identifies renamed proc macros
    # and custom build scripts by target kind.
    metadata = cargo_metadata(root)
    # --all-features selects workspace features. Cargo also accepts explicit
    # dependency/feature arguments for direct path dependencies of members.
    features = dependency_features(metadata)
    if features:
        metadata = cargo_metadata(root, "--features", ",".join(features))
    if not metadata["workspace_members"]:
        problems.append("userland workspace has no members")
    for package in metadata["packages"]:
        targets = {kind for target in package["targets"] for kind in target["kind"]}
        directory = Path(package["manifest_path"]).parent
        if (directory / "build.rs").exists() or "custom-build" in targets:
            problems.append(f"package {package['name']} has a build script")
        if "proc-macro" in targets:
            problems.append(f"package {package['name']} is a proc macro")
    return problems


def core_dependency_problems(root):
    # Check each edge, including optional, test, and target-specific edges.
    # Cargo must resolve even inactive path dependencies in a split tree.
    core = {root / line for line in (root / "core.tsv").read_text().splitlines()
            if line and not line.startswith("#")}
    dispatcher = root / "crates/bu"
    packages = {Path(p["manifest_path"]).parent: p for p in cargo_metadata(root)["packages"]}
    problems = [] if dispatcher in core else ["crates/bu is not in the core"]
    for member in sorted(core):
        manifest = tomllib.loads((member / "Cargo.toml").read_text())
        for dep in packages[member]["dependencies"]:
            if dep["target"] == 'cfg(target_os = "breenix")':
                if dep["name"] == "libbreenix":
                    # Cargo metadata resolves an inherited path, so find this
                    # edge in the manifest. A direct path would not resolve in
                    # the split tree. An edge with no entry here also fails.
                    kind = f'{dep["kind"]}-dependencies' if dep["kind"] else "dependencies"
                    key = dep["rename"] or dep["name"]
                    specs = [table[name][key]
                             for table in [manifest, *manifest.get("target", {}).values()]
                             for name in {kind, kind.replace("-", "_")}
                             if key in table.get(name, {})]
                    if not specs or any(not isinstance(spec, dict) or spec.get("workspace") is not True
                                        for spec in specs):
                        problems.append(f"{member.name} must inherit libbreenix from the workspace")
                    continue
                # Only Breenix's dispatcher also embeds guest commands.
                if member == dispatcher and dep.get("path") == str(root / dep["name"]):
                    continue
            if not dep.get("path") or Path(dep["path"]) not in core:
                problems.append(f'{member.name} depends on non-core {dep["name"]}')
    return problems


def breenix_owned_edges(root, owned):
    # Cargo metadata lists normal, dev, build, optional, and target-specific edges.
    metadata = cargo_metadata(root)
    members = {Path(package["manifest_path"]).parent: package
               for package in metadata["packages"] if package["id"] in metadata["workspace_members"]}
    owned = {root / name for name in owned}
    missing = sorted(path.name for path in owned - set(members))
    edges = set()
    for directory, package in members.items():
        if directory in owned:
            continue
        for dependency in package["dependencies"]:
            if dependency.get("path") and Path(dependency["path"]) in owned:
                edges.add((directory.relative_to(root).as_posix(), Path(dependency["path"]).name))
    return missing, edges


def wonderland_paths(boundary, extra=()):
    """A test for paths in Wonderland: the root, moves, and copies rows of the boundary
    file, less its owned rows, plus the extra directories."""
    repository = boundary.parent.parent
    rows = [line.split("\t") for line in boundary.read_text(encoding="utf-8").splitlines()
            if line and not line.startswith("#")]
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
# The hosts that build a standalone tool's dependencies, never with cfg(test).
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


def foreign_packages(manifest, boundary, extra=()):
    """What a standalone tool reaches outside Wonderland, as (package, path) pairs for
    path packages and (source, file) pairs for files that sources include.

    Edges gated to Breenix are left out: Wonderland resolves them to its placeholder
    library and never builds them. The tool moves whole, so every file of its own is
    scanned. Each Wonderland package it reaches is scanned as the hosts build it; see
    foreign_sources.
    """
    repository = boundary.parent.parent
    wonderland = wonderland_paths(boundary, extra)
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


class UserlandWorkspaceTest(unittest.TestCase):
    def test_core_dependency_closure(self):
        problems = core_dependency_problems(WORKSPACE)
        self.assertFalse(problems, "\n".join(problems))

    def test_wonderland_members_depend_on_no_breenix_package(self):
        missing, edges = breenix_owned_edges(WORKSPACE, BREENIX_OWNED)
        self.assertEqual(missing, [], "Breenix-owned packages that are not members")
        self.assertEqual(sorted(edges), [], "Wonderland members that depend on a Breenix package")

    def test_moving_packages_depend_on_no_breenix_package(self):
        # Each locked Cargo package under a moves row (breplay and bcapture) moves to
        # Wonderland whole, so on macOS, Linux, and FreeBSD it builds and runs from
        # Wonderland's packages and files alone. The rows name them, not this test: the
        # cut deletes them, and the cutover removes their rows with them. Cargo resolves
        # each offline against its committed lock. The shell acid battery's runner and
        # fuzz packages have no committed lock, so wonderland-import.py --carve-check
        # reads their sources instead.
        repository = WORKSPACE.parent
        manifests = sorted(manifest for row in boundary_rows(BOUNDARY, "moves") if row.endswith("/")
                           for manifest in (repository / row).rglob("Cargo.toml")
                           if "target" not in manifest.relative_to(repository / row).parts
                           and (manifest.parent / "Cargo.lock").relative_to(repository).as_posix()
                           in TRACKED)
        self.assertIn(repository / "tools/breplay/Cargo.toml", manifests)
        for manifest in manifests:
            with self.subTest(manifest.parent.relative_to(repository).as_posix()):
                self.assertEqual(foreign_packages(manifest, BOUNDARY), [],
                                 "edges outside Wonderland")

    def test_included_sources_outside_wonderland_are_found(self):
        with TemporaryDirectory() as directory:
            repository = Path(directory).resolve()
            boundary = repository / "scripts/wonderland.tsv"
            boundary.parent.mkdir()
            boundary.write_text("root\tuserland/\tcommands\nowned\tuserland/btest/\trunner\n",
                                encoding="utf-8")
            tool = repository / "tools/tool/src"
            tool.mkdir(parents=True)
            (tool / "main.rs").write_text(
                '#[path = "../../../userland/btest/src/pty.rs"]\nmod pty;\n'
                '#[path = "../../../userland/crates/x/src/ok.rs"]\nmod ok;\n'
                'const A: &str = include_str!("../../../libs/x/data");\n'
                'const B: &[u8] = include_bytes!("../../../userland/data/b");\n',
                encoding="utf-8")
            wonderland = wonderland_paths(boundary, ["tools/tool"])
            self.assertEqual(foreign_sources(tool.parent, repository, wonderland), [
                ("tools/tool/src/main.rs", "userland/btest/src/pty.rs"),
                ("tools/tool/src/main.rs", "libs/x/data"),
            ])

    @staticmethod
    def tool_through_harness(repository, harness, extra=()):
        """A tool whose one dependency is bu-harness with the given lib.rs, and
        extra (path, text) files in bu-harness."""
        boundary = repository / "scripts/wonderland.tsv"
        boundary.parent.mkdir()
        boundary.write_text("root\tuserland/\tcommands\nowned\tuserland/btest/\trunner\n",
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
        return foreign_packages(tool / "Cargo.toml", boundary, ["tools/tool"])

    def test_included_sources_through_dependencies_are_found(self):
        # breplay reaches btest's runner through bu-harness, so an include
        # planted there is as much breplay's as one in its own sources.
        with TemporaryDirectory() as directory:
            repository = Path(directory).resolve()
            found = self.tool_through_harness(
                repository,
                '#[path = "../../../btest/src/pty.rs"]\nmod pty;\n'
                'include!("../../../../libs/x/table.rs");\n')
            self.assertEqual(found, [
                ("userland/crates/bu-harness/src/lib.rs", "libs/x/table.rs"),
                ("userland/crates/bu-harness/src/lib.rs", "userland/btest/src/pty.rs"),
            ])

    def test_dependency_includes_outside_host_builds_are_left_out(self):
        # breplay builds a dependency's library for macOS, Linux, and FreeBSD,
        # never its tests, examples, or Breenix code. A gate the scan cannot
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

    def test_direct_libbreenix_path_is_rejected_in_each_spelling(self):
        # Cargo also accepts underscores in the 2021 edition's table names.
        direct = '{ path = "../../../libs/libbreenix" }'
        problem = "bu must inherit libbreenix from the workspace"
        for table, spec, expected in (
            ("dependencies", "{ workspace = true }", []),
            ("dependencies", direct, [problem]),
            ("dev-dependencies", direct, [problem]),
            ("dev_dependencies", direct, [problem]),
            ("build_dependencies", direct, [problem]),
        ):
            with self.subTest(table=table, spec=spec), TemporaryDirectory() as directory:
                base = Path(directory).resolve()
                root, library = base / "userland", base / "libs/libbreenix"
                for package, text in (
                    (library, '[package]\nname = "libbreenix"\nversion = "0.1.0"\nedition = "2021"\n'),
                    (root / "crates/bu",
                     '[package]\nname = "bu"\nversion = "0.1.0"\nedition = "2021"\n'
                     f"[target.'cfg(target_os = \"breenix\")'.{table}]\nlibbreenix = {spec}\n"),
                ):
                    (package / "src").mkdir(parents=True)
                    (package / "src/lib.rs").touch()
                    (package / "Cargo.toml").write_text(text, encoding="utf-8")
                (root / "Cargo.toml").write_text(
                    '[workspace]\nresolver = "2"\nmembers = ["crates/bu"]\n'
                    '[workspace.dependencies]\nlibbreenix = { path = "../libs/libbreenix" }\n',
                    encoding="utf-8"
                )
                (root / "core.tsv").write_text("crates/bu\n", encoding="utf-8")
                subprocess.run(["cargo", "generate-lockfile", "--offline", "--quiet"],
                               cwd=root, check=True)
                self.assertEqual(core_dependency_problems(root), expected)

    def test_workspace_builds_without_host_packages(self):
        problems = check_workspace(WORKSPACE)
        self.assertFalse(problems, "\n".join(problems))

    def test_build_scripts_are_rejected(self):
        for script, build in (("build.rs", "false"), ("generate.rs", '"generate.rs"')):
            with self.subTest(script=script), TemporaryDirectory() as directory:
                root = Path(directory)
                (root / "Cargo.toml").write_text(
                    '[package]\nname = "app"\nversion = "0.1.0"\nedition = "2021"\n'
                    f'build = {build}\n', encoding="utf-8"
                )
                (root / "src").mkdir()
                (root / "src/lib.rs").touch()
                (root / script).write_text('fn main() {}\n', encoding="utf-8")
                subprocess.run(["cargo", "generate-lockfile", "--offline", "--quiet"],
                               cwd=root, check=True)
                self.assertEqual(check_workspace(root), ["package app has a build script"])

    def test_registry_lock_entry_is_rejected_before_cargo_resolution(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.lock").write_text(
                'version = 4\n\n[[package]]\nname = "registry-dependency"\n'
                'version = "0.1.0"\nsource = "registry+https://example.invalid/index"\n',
                encoding="utf-8"
            )
            self.assertEqual(check_workspace(root), [
                "locked package registry-dependency is not a path package",
            ])

    def test_dependency_feature_cannot_enable_a_proc_macro(self):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.toml").write_text(
                '[workspace]\nresolver = "2"\nmembers = ["app"]\n'
                'exclude = ["helper", "macros"]\n', encoding="utf-8"
            )
            for name, extra in {
                "app": '[dependencies]\nrenamed = { package = "helper", path = "../helper" }\n',
                "helper": '[dependencies]\nmacros = { path = "../macros", optional = true }\n',
                "macros": '[lib]\nproc-macro = true\n',
            }.items():
                (root / name / "src").mkdir(parents=True)
                (root / name / "src/lib.rs").touch()
                (root / name / "Cargo.toml").write_text(
                    f'[package]\nname = "{name}"\nversion = "0.1.0"\nedition = "2021"\n'
                    f'{extra}', encoding="utf-8"
                )
            subprocess.run(["cargo", "generate-lockfile", "--offline", "--quiet"],
                           cwd=root, check=True)
            self.assertIn("package macros is a proc macro", check_workspace(root))


if __name__ == "__main__":
    root = Path(sys.argv[1]).resolve() if len(sys.argv) > 1 else WORKSPACE
    try:
        problems = check_workspace(root)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        sys.exit(f"userland guard: {error}")
    if problems:
        sys.exit("\n".join(problems))
    print("userland guard: path packages only, with no build scripts or proc macros")
