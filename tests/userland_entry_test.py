from pathlib import Path
import re
import tomllib
import unittest


WORKSPACE = Path(__file__).resolve().parents[1] / "userland"


class UserlandEntryTest(unittest.TestCase):
    def test_entry_libraries_leave_process_arguments_to_main(self):
        # The bu entry test imports converted commands as dev-dependencies.
        # Help and version can return before a second argv read for operands.
        bu = WORKSPACE / "crates/bu"
        manifest = tomllib.loads((bu / "Cargo.toml").read_text())
        # Commands that link libbreenix are listed for Breenix and Linux only.
        dependencies = dict(manifest["dev-dependencies"])
        for target in manifest["target"].values():
            dependencies.update(target["dev-dependencies"])
        for command, dependency in dependencies.items():
            src = (bu / dependency["path"] / "src").resolve()
            self.assertTrue((src / "lib.rs").is_file(), command)
            for source in src.rglob("*.rs"):
                if source == src / "main.rs":
                    continue
                with self.subTest(command=command, file=source.relative_to(src)):
                    self.assertIsNone(re.search(r"\benv\s*::\s*args(?:_os)?\b", source.read_text()))
