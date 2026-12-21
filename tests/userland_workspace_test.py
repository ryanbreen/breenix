"""Check that userland can build with the target sysroot alone."""

import json
from pathlib import Path
import re
import subprocess
import sys
from tempfile import TemporaryDirectory
import tomllib
import unittest


WORKSPACE = Path(__file__).resolve().parents[1] / "userland"
BOUNDARY = WORKSPACE.parent / "scripts/wonderland.tsv"
# The boundary tests of breplay and bcapture, which move to Wonderland with them, are in
# tests/standalone_tools_test.py; this file reads only paths Breenix keeps.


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


class UserlandWorkspaceTest(unittest.TestCase):
    def test_core_dependency_closure(self):
        problems = core_dependency_problems(WORKSPACE)
        self.assertFalse(problems, "\n".join(problems))

    def test_wonderland_members_depend_on_no_breenix_package(self):
        missing, edges = breenix_owned_edges(WORKSPACE, BREENIX_OWNED)
        self.assertEqual(missing, [], "Breenix-owned packages that are not members")
        self.assertEqual(sorted(edges), [], "Wonderland members that depend on a Breenix package")

    def test_wonderland_members_take_libbreenix_only_on_breenix(self):
        # The dry run's held set: a Wonderland member that takes libbreenix outside a
        # cfg(target_os = "breenix") table cannot build on Wonderland's hosts. DEV-600(3)(f)
        # removes bu-machine's unused edge; telnetd stays held for its lane (lane 18).
        held = {"telnetd"}
        metadata = cargo_metadata(WORKSPACE)
        members = set(metadata["workspace_members"])
        owned = {WORKSPACE / name for name in BREENIX_OWNED}
        ungated = sorted(package["name"] for package in metadata["packages"]
                         if package["id"] in members
                         and Path(package["manifest_path"]).parent not in owned
                         and any(dependency["name"] == "libbreenix"
                                 and dependency["target"] != 'cfg(target_os = "breenix")'
                                 for dependency in package["dependencies"]))
        self.assertEqual([name for name in ungated if name not in held], [])

    def test_breenix_programs_have_version_rows(self):
        # DEV-600(3)(d), the dry run's D1: Wonderland's bu-versions table leaves out
        # Breenix's own programs, so Breenix's overlay table checks their --version
        # lines. A program is an owned package beside the commands (not under crates/)
        # that builds a binary of its own name: src/main.rs or a [[bin]] table.
        programs = sorted(
            name for name in BREENIX_OWNED if "/" not in name
            and ((WORKSPACE / name / "src/main.rs").is_file()
                 or tomllib.loads((WORKSPACE / name / "Cargo.toml").read_text()).get("bin")))
        self.assertIn("init", programs)
        table = WORKSPACE / "crates/breenix-versions/tests/version/table.rs"
        rows = re.findall(r'^\s*\("([^"]+)", "([^"]+)",', table.read_text(encoding="utf-8"), re.M) \
            if table.is_file() else []
        self.assertEqual(sorted(name for name, _ in rows), programs,
                         "Breenix's programs and the rows of its overlay version table")
        self.assertEqual([name for name, package in rows if name != package], [])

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
