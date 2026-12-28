"""Exercise the bootstrap launcher with a fake CURRENT toolchain."""

import hashlib
import json
import re
from pathlib import Path
import shlex
import subprocess
from tempfile import TemporaryDirectory
import unittest


LAUNCHER = Path(__file__).resolve().parents[1] / "userspace/commands/btest/bootstrap/bcargo"


class BcargoTest(unittest.TestCase):
    def test_relocated_workspace_resolves_shared_libbreenix(self):
        source = LAUNCHER.parents[4]
        for workspace, package in (("userland", "bu-sys"), ("userspace/commands", "btest")):
            with self.subTest(workspace), TemporaryDirectory() as directory:
                view = Path(directory)
                # Cargo writes the lock file that the view gets.
                subprocess.run(["cargo", "metadata", "--offline", "--format-version", "1", "--manifest-path",
                                source / workspace / "Cargo.toml"], check=True, capture_output=True)
                subprocess.run(["/bin/sh", LAUNCHER.with_name("workspace.sh"), source, workspace, view],
                               check=True)
                result = subprocess.run(
                    ["cargo", "tree", "--manifest-path", view / "Cargo.toml", "--target", "all",
                     "--offline", "--locked", "-p", package, "-e", "normal"],
                    capture_output=True, text=True,
                )
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn("libbreenix v", result.stdout)

    def test_verify_checks_the_toolchain_and_runs_a_program(self):
        with TemporaryDirectory() as directory:
            home = Path(directory)
            root = home / "rust"
            version = root / "x86_64-test"
            compiler = version / "bin/rustc"
            compiler.parent.mkdir(parents=True)
            (root / "CURRENT").write_text(version.name)
            compiler.write_text(
                '#!/bin/sh\ncase "$*" in\n-vV) cat "$HOME/version" ;;\n'
                '*proof.rs*) printf "%s\\n" "$@" > "$HOME/arguments"; cp "$HOME/program" proof ;;\n'
                '*) cp "$HOME/object" hello.o ;;\nesac\n'
            )
            compiler.chmod(0o755)
            (home / "version").write_text(
                "rustc 1.90.0-dev (a763a7dd7 2026-11-24)\n"
                "commit-hash: a763a7dd70cc6bc97736aca5eabaf867b36477bf\n"
                "host: x86_64-breenix-hosted\nrelease: 1.90.0-dev\n"
            )
            obj = home / "object"
            obj.write_bytes(b"twin")
            program = home / "program"
            program.write_text('#!/bin/sh\necho "$@"\n')
            program.chmod(0o755)
            runtime = home / "runtime"
            runtime.write_bytes(b"runtime")
            manifest = version / "MANIFEST.json"
            manifest.write_text(json.dumps({
                "files": {"bin/rustc": {"sha256": hashlib.sha256(compiler.read_bytes()).hexdigest()}},
                "runtime": {str(runtime): {"sha256": hashlib.sha256(runtime.read_bytes()).hexdigest()}},
            }, indent=2))
            launcher = home / "bcargo"
            script = LAUNCHER.read_text().replace("root=/opt/breenix/rust", f"root={root}")
            for key, file in [("manifest_sha", manifest), ("hello_sha", obj)]:
                script = re.sub(key + "=[a-f0-9]+", key + "=" + hashlib.sha256(file.read_bytes()).hexdigest(), script)
            launcher.write_text(script.replace("/bin/sha256sum", "shasum -a 256").replace("/bin/awk", "awk"))

            def verify():
                return subprocess.run(["/bin/sh", launcher, "--verify"], cwd=home,
                                      env={"HOME": directory, "PATH": "/usr/bin:/bin"},
                                      capture_output=True, text=True)

            # A concurrent verifier must keep its own scratch directory.
            other = home / ".cache/btest/tmp/verify-$"
            other.mkdir(parents=True)
            result = verify()
            self.assertTrue(other.is_dir())
            self.assertEqual(result.returncode, 0, result.stderr)
            arguments = (home / "arguments").read_text().splitlines()
            self.assertIn(f"-Clink-arg=-T{version}/lib/linker.ld", arguments)
            self.assertIn(f"{version}/targets/x86_64-breenix.json", arguments)
            self.assertNotIn("", arguments)

            # A sync of the machine's programs brings a newer runtime than the manifest's.
            runtime.write_bytes(b"newer")
            result = verify()
            self.assertEqual(result.returncode, 0, result.stderr)
            for file in [compiler, manifest, home / "version", obj, program]:
                before = file.read_bytes()
                file.write_bytes(b"wrong")
                self.assertNotEqual(verify().returncode, 0, file)
                file.write_bytes(before)

    def test_cargo_environment_has_no_rustc_wrapper(self):
        with TemporaryDirectory() as directory:
            home = Path(directory)
            root = home / "rust"
            toolchain = root / "x86_64-test"
            cargo = toolchain / "bin/cargo"
            cargo.parent.mkdir(parents=True)
            (root / "CURRENT").write_text(f"{toolchain.name}\n", encoding="utf-8")
            cargo.write_text("#!/bin/sh\nexec /usr/bin/env\n", encoding="utf-8")
            cargo.chmod(0o755)

            # Use a fixture toolchain and the host's env executable.
            launcher = home / "bcargo"
            launcher.write_text(
                LAUNCHER.read_text(encoding="utf-8").replace(
                    "root=/opt/breenix/rust", f"root={shlex.quote(str(root))}", 1
                ).replace("/bin/env ", "/usr/bin/env "),
                encoding="utf-8",
            )
            source = home / "userland"
            source.mkdir()
            bootstrap = home / "userspace/commands/btest/bootstrap"
            bootstrap.mkdir(parents=True)
            (bootstrap / "workspace.sh").symlink_to(LAUNCHER.with_name("workspace.sh"))
            (source / "Cargo.toml").write_text('[workspace]\nmembers = ["btest"]\n')
            (source / "Cargo.lock").touch()
            # A killed launcher cannot run its EXIT trap. Its view may still be in use.
            stale = home / ".cache/btest/tmp/workspace"
            stale.mkdir(parents=True)
            (stale / "Cargo.toml").write_text("previous build")
            result = subprocess.run(
                ["/bin/sh", str(launcher), "build", "-p", "yes"],
                cwd=source,
                env={"HOME": str(home), "RUSTC_WRAPPER": "/inherited-wrapper"},
                capture_output=True, text=True,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            cargo_env = dict(line.split("=", 1) for line in result.stdout.splitlines())
            self.assertEqual(cargo_env["RUSTC"], str(toolchain / "bin/rustc"))
            self.assertNotIn("RUSTC_WRAPPER", cargo_env)
            self.assertEqual((stale / "Cargo.toml").read_text(), "previous build")
            self.assertEqual(list(stale.parent.iterdir()), [stale])
            self.assertIn(f"--remap-path-prefix={stale.parent}/", cargo_env["CARGO_ENCODED_RUSTFLAGS"])


if __name__ == "__main__":
    unittest.main()
