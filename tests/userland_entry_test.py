from pathlib import Path
import re
import subprocess
import sys
import tomllib
import unittest


WORKSPACE = Path(__file__).resolve().parents[1] / "userland"


class UserlandEntryTest(unittest.TestCase):
    def test_dispatch_table_is_current(self):
        subprocess.run([sys.executable, WORKSPACE / "crates/bu/generate.py", "--check"], check=True)

    def test_entry_libraries_leave_process_arguments_to_main(self):
        # Help and version can return before a second argv read for operands.
        bu = WORKSPACE / "crates/bu"
        manifest = tomllib.loads((bu / "Cargo.toml").read_text())
        # Commands that link libbreenix are listed for Breenix and Linux only.
        dependencies = dict(manifest["dependencies"])
        del dependencies["bu-sys"]
        for target in manifest["target"].values():
            dependencies.update(target["dependencies"])
        for source in WORKSPACE.glob("*/src/lib.rs"):
            if "pub fn main(" in source.read_text():
                self.assertIn(source.parents[1].name, dependencies)
        for command, dependency in dependencies.items():
            src = (bu / dependency["path"] / "src").resolve()
            self.assertTrue((src / "lib.rs").is_file(), command)
            for source in src.rglob("*.rs"):
                if source == src / "main.rs":
                    continue
                with self.subTest(command=command, file=source.relative_to(src)):
                    text = source.read_text()
                    # Older family libraries have a standalone run() wrapper.
                    # Only that wrapper may read process arguments.
                    if source == src / "lib.rs" and "pub fn main(" not in text:
                        text = re.sub(
                            r"pub fn run\([^\n]*\) -> ExitCode \{\n"
                            r"    run_with_args\((?:\w+, )?std::env::args_os\(\)\)\n\}",
                            "", text, count=1,
                        )
                    self.assertIsNone(re.search(r"\benv\s*::\s*args(?:_os)?\b", text))
