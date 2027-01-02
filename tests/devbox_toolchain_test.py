"""Mac-side checks for staging the pinned development toolchain."""

import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tarfile
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / 'scripts/devbox'))
import toolchain
import dev_base
import developer_sysroot


DRIVER = 'librustc_driver-fixture.so'


class DevBaseTest(unittest.TestCase):
    def test_host_command_can_be_published_alongside_linker(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            target = 'x86_64-breenix'
            (root / 'sysroot/lib/rustlib' / target / 'lib').mkdir(parents=True)
            files = {}
            path = root / f'targets/{target}.json'
            path.parent.mkdir()
            path.touch()
            files[f'targets/{target}.json'] = {'sha256': dev_base.sha256(path)}
            twins = {}
            for stage, tool in (('k5', 'rustc'), ('k7', 'cargo')):
                path = root / tool
                path.touch()
                twins[f'BREENIX_MAC_{tool.upper()}'] = str(path)
                record = root / 'toolchain/rust-host' / stage / 'x86_64.json'
                record.parent.mkdir(parents=True)
                record.write_text(json.dumps({f'mac_{tool}_sha256': dev_base.sha256(path)}))

            def build(args, **kwargs):
                if '--target-dir' not in args:
                    return
                directory = args[args.index('--target-dir') + 1]
                if '--target' in args:
                    binary = directory / target / 'release/host'
                else:
                    binary = directory / 'release/bld'
                binary.parent.mkdir(parents=True)
                binary.write_bytes(binary.name.encode())

            with patch.dict(os.environ, twins), patch.object(dev_base, 'ROOT', root), \
                    patch.object(dev_base, 'inputs', return_value='0' * 64), \
                    patch.object(dev_base, 'require_pinned_std'), \
                    patch.object(dev_base, 'link_inputs', return_value=root / 'link'), \
                    patch.object(dev_base, 'WORKSPACES', ('userland',)), \
                    patch.object(dev_base, 'programs', return_value=[('host', '/usr/bin/host', '0755', 0)]), \
                    patch.object(dev_base, 'metadata', return_value={'packages': [{'name': 'host', 'dependencies': []}]}), \
                    patch.object(subprocess, 'run', build):
                out = dev_base.build(root, {'files': files})
                self.assertEqual(dev_base.prebuilt(out, 'host').read_bytes(), b'host')

    def test_a_toolchain_older_than_the_rust_library_s_sources_is_refused(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(dev_base, 'ROOT', Path(tmp)):
            root = Path(tmp)

            def write(name, text):
                (root / name).parent.mkdir(parents=True, exist_ok=True)
                (root / name).write_text(text)

            def git(*args):
                subprocess.run(['git', '-C', root, '-c', 'user.name=t', '-c', 'user.email=t@t', *args], check=True,
                               stdout=subprocess.DEVNULL)

            sources = {'rust-fork.toml': f'commit = "{"a" * 40}"\n', dev_base.OVERLAY: 'overlay',
                       'x86_64-breenix.json': '{}', 'libs/libc/src/lib.rs': 'one', 'libs/libc/README.md': 'one'}
            for name, text in sources.items():
                write(name, text)
            write(dev_base.RECORD, json.dumps({
                'fork': {'commit': 'a' * 40, 'overlay_sha256': dev_base.sha256(root / dev_base.OVERLAY)},
                'targets': {'targets/x86_64-breenix.json': dev_base.sha256(root / 'x86_64-breenix.json')}}))
            git('init', '-q')
            git('add', '-A')
            git('commit', '-qm', 'record')
            write('libs/libc/README.md', 'two')
            dev_base.require_pinned_std()
            for name, text, why in (
                    ('rust-fork.toml', f'commit = "{"b" * 40}"\n', 'is commit aaaaaaaa, but rust-fork.toml pins bbbbbbbb'),
                    (dev_base.OVERLAY, 'other', 'is from before a change of toolchain/targets/e6'),
                    ('x86_64-breenix.json', '{ }', 'is from before a change of x86_64-breenix.json'),
                    ('libs/libc/src/lib.rs', 'two', 'is from before a change of libs/libc')):
                write(name, text)
                with self.assertRaisesRegex(ValueError, f'{why}.*scripts/devbox/toolchain.py renew'):
                    dev_base.require_pinned_std()
                write(name, sources[name])
            # Committed after the record too.
            write('libs/libc/src/lib.rs', 'two')
            git('commit', '-qam', 'libc')
            with self.assertRaisesRegex(ValueError, 'libs/libc'):
                dev_base.require_pinned_std()

    def test_a_receipt_ends_with_each_source_that_the_check_for_a_stale_library_has(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(dev_base, 'ROOT', Path(tmp)), \
                patch.object(dev_base, 'WORKSPACES', ()):
            root = Path(tmp)
            real = dev_base.sha256
            changed = []

            # Every other input is there with no text.
            def digest(path):
                path = Path(path)
                return 'changed' if path in changed else real(path) if path.is_file() else ''

            (root / 'libs/libc/src/unix').mkdir(parents=True)
            for name in ('src/lib.rs', 'src/unix/mod.rs', 'Cargo.toml', 'build.rs', 'README.md'):
                (root / 'libs/libc' / name).touch()
            with patch.object(dev_base, 'sha256', digest):
                before = dev_base.inputs()
                for name in ('rust-fork.toml', dev_base.RECORD, dev_base.OVERLAY, 'x86_64-breenix.json',
                             'libs/libc/Cargo.toml', 'libs/libc/build.rs', 'libs/libc/src/unix/mod.rs'):
                    changed[:] = [root / name]
                    self.assertNotEqual(dev_base.inputs(), before, name)
                changed[:] = [root / 'libs/libc/README.md']
                self.assertEqual(dev_base.inputs(), before)

    def test_a_source_restored_with_its_old_time_is_compiled_again(self):
        with tempfile.TemporaryDirectory() as tmp, patch.object(dev_base, 'ROOT', Path(tmp)):
            root, out = Path(tmp), Path(tmp) / 'target/dev-base'
            changed, other = root / 'userland/yes/src/lib.rs', root / 'libs/libbreenix/src/lib.rs'
            for path in (changed, other):
                path.parent.mkdir(parents=True)
                path.write_text('fn first() {}')
                os.utime(path, (1000, 1000))
            stale = out / 'guest/unknown'
            stale.mkdir(parents=True)
            dev_base.show_changes(out)
            self.assertFalse(stale.exists())
            changed.write_text('fn experiment() {}')
            os.utime(changed, (2000, 2000))
            dev_base.show_changes(out)
            # The programs built now are newer than the copy that comes back.
            built = out / 'yes'
            built.touch()
            changed.write_text('fn first() {}')
            os.utime(changed, (1000, 1000))
            dev_base.show_changes(out)
            self.assertGreaterEqual(changed.stat().st_mtime_ns, built.stat().st_mtime_ns)
            self.assertEqual(other.stat().st_mtime, 1000)
            os.utime(changed, (1000, 1000))
            dev_base.show_changes(out)
            self.assertEqual(changed.stat().st_mtime, 1000)

    def test_mac_twins_come_from_the_durable_store_without_the_environment(self):
        with tempfile.TemporaryDirectory() as tmp:
            root, store = Path(tmp) / 'repo', Path(tmp) / 'store'
            closure = Path(tmp) / 'closure'
            (closure / 'bin').mkdir(parents=True)
            (closure / 'bin/rustc').write_bytes(b'rustc')
            (closure / 'lib').mkdir()
            (closure / 'lib/librustc_driver.dylib').write_bytes(b'driver')
            archive = Path(tmp) / 'closure.tar'
            with tarfile.open(archive, 'w', format=tarfile.USTAR_FORMAT) as tar:
                tar.add(closure, arcname='.')
            pinned = store / 'pinned-inputs'
            pinned.mkdir(parents=True)
            closure_pin = dev_base.sha256(archive)
            archive.replace(pinned / closure_pin)
            (pinned / 'cargo').write_bytes(b'cargo')
            cargo_pin = dev_base.sha256(pinned / 'cargo')
            (pinned / 'cargo').replace(pinned / cargo_pin)
            records = root / 'toolchain/rust-host'
            (records / 'k7').mkdir(parents=True)
            (records / 'k7/x86_64.json').write_text(json.dumps({'mac_cargo_sha256': cargo_pin}))
            (records / 'devbox-mac.json').write_text(json.dumps({'mac_rustc_closure_sha256': closure_pin}))
            environment = {key: value for key, value in os.environ.items()
                           if key not in ('BREENIX_MAC_RUSTC', 'BREENIX_MAC_CARGO')}
            with patch.dict(os.environ, environment, clear=True), \
                    patch.object(dev_base, 'ROOT', root), patch.object(dev_base, 'STORE', store):
                rustc, cargo = dev_base.mac_twins()
                self.assertEqual(cargo, (pinned / cargo_pin).resolve())
                self.assertEqual(rustc, (store / 'toolchain/k5-mac' / closure_pin / 'bin/rustc').resolve())
                self.assertEqual((rustc.parent.parent / 'lib/librustc_driver.dylib').read_bytes(), b'driver')
                # A store copy whose bytes no longer match the pin is refused.
                (pinned / cargo_pin).write_bytes(b'other')
                with self.assertRaisesRegex(ValueError, 'differs from k7/x86_64.json'):
                    dev_base.mac_twins()


class CompilerScriptTest(unittest.TestCase):
    """/usr/bin/rustc, with a compiler that prints its arguments, one on a line."""

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.all = Path(temporary.name)
        script = Path(toolchain.ROOT / 'userspace/programs/share/rust/rustc').read_text()
        self.assertEqual(script.count('/opt/breenix/rust'), 1)
        self.script = self.all / 'rustc'
        self.script.write_text(script.replace('/opt/breenix/rust', str(self.all)))
        for version, hosted in (('aarch64-aaaaaaaa-00000001', False), ('aarch64-aaaaaaaa-00000002', True)):
            top = self.all / version
            (top / 'bin').mkdir(parents=True)
            (top / 'bin/rustc').write_text('#!/bin/sh\necho "host: aarch64-breenix-hosted"\nprintf "%s\\n" "$@"\n')
            (top / 'bin/rustc').chmod(0o755)
            if hosted:
                (top / 'lib/rustlib/aarch64-breenix-hosted/lib').mkdir(parents=True)
        self.old, self.new = 'aarch64-aaaaaaaa-00000001', 'aarch64-aaaaaaaa-00000002'

    def rustc(self, version, *arguments):
        (self.all / 'CURRENT').write_text(version + '\n')
        run = subprocess.run(['sh', self.script, *arguments], capture_output=True, text=True, check=True, timeout=10)
        host, *rest = run.stdout.splitlines()
        return host, rest

    def commands(self, version):
        """What a compilation for the target of Breenix's commands begins with."""
        top = self.all / version
        return ['--sysroot', f'{top}/sysroot', f'-Clinker={top}/bin/bld', f'-Clink-arg=-T{top}/lib/linker.ld',
                f'-Lnative={top}/lib', '-Clink-arg=--allow-multiple-definition', '-Cdefault-linker-libraries=no']

    def test_a_version_without_a_library_for_the_host_compiles_as_before(self):
        target = f'{self.all}/{self.old}/targets/aarch64-breenix.json'
        self.assertEqual(self.rustc(self.old, 'hello.rs', '-o', 'hello')[1],
                         self.commands(self.old) + ['--target', target, 'hello.rs', '-o', 'hello'])
        self.assertEqual(self.rustc(self.old, '--target', target, 'hello.rs')[1],
                         self.commands(self.old) + ['--target', target, 'hello.rs'])
        for ask in (['-vV'], ['--version', '--verbose']):
            self.assertEqual(self.rustc(self.old, *ask), ('host: aarch64-breenix', ask))
        self.assertEqual(self.rustc(self.new, '-vV'), ('host: aarch64-breenix-hosted', ['-vV']))
        self.assertEqual(self.rustc(self.new, 'hello.rs')[1], ['hello.rs'])

    def test_only_a_target_is_a_target(self):
        file = f'{self.all}/{self.new}/targets/x86_64-breenix.json'
        for given, passed in ((['--target', 'x86_64-breenix'], ['--target', file]),
                              (['--target=x86_64-breenix'], [f'--target={file}']),
                              (['--target', file], ['--target', file])):
            self.assertEqual(self.rustc(self.new, *given, 'a b.rs')[1], self.commands(self.new) + passed + ['a b.rs'])
        for arguments in (['--out-dir', 'build --target=x86_64-breenix', 'main.rs'],
                          ['--out-dir', '--target=x86_64-breenix', 'main.rs'],
                          ['--cfg', '--target', 'x86_64-breenix', 'main.rs'],
                          ['-o', '--target x86_64-breenix', '', "it's $HOME `ls` \\n *", 'main.rs'],
                          ['--test', '-O', 'main.rs', '--target', 'aarch64-breenix-hosted']):
            self.assertEqual(self.rustc(self.new, *arguments)[1], arguments)


class ToolchainStageTest(unittest.TestCase):
    arch = 'x86_64'

    def setUp(self):
        self.tool_rlib = f'lib/rustlib/{self.arch}-breenix/lib/libstd.rlib'
        hosted_rlib = f'lib/rustlib/{self.arch}-breenix-hosted/lib/libstd.rlib'
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.out = self.root / 'publish/toolchain'
        self.records = self.root / 'records'
        self.inputs = {name: self.root / name for name in (
            'developer', 'sysroot', 'targets', 'fixture', 'bld', 'kd')}
        self.inputs['cargo'] = self.root / 'cargo'
        self.put(self.inputs['cargo'], b'cargo')
        compiler = {
            'fork_commit': 'a' * 40,
            'compiler_tree': 'b' * 40,
            'llvm_commit': 'c' * 40,
            'mac_rustc_sha256': '1' * 64,
            'hosted_rustc_sha256': hashlib.sha256(b'K5 rustc').hexdigest(),
            'hosted_driver_sha256': hashlib.sha256(b'K5 driver').hexdigest(),
            'hosted_link': {'driver': DRIVER},
            # The legacy capture stays in K5 for the compiler's link replay.
            'sysroot': {'files_sha256': {
                self.tool_rlib: hashlib.sha256(b'legacy tool std').hexdigest(),
                hosted_rlib: hashlib.sha256(b'hosted std').hexdigest(),
            }},
        }
        self.record(self.records / f'k5/{self.arch}.json', compiler)
        self.record(self.records / f'k6/{self.arch}.json', {
            'rustc_sha256': compiler['mac_rustc_sha256'],
            'rustc_commit': compiler['fork_commit'],
            'inputs': {f'lib/tools/{name}': {'sha256': hashlib.sha256(b'legacy').hexdigest()}
                       for name in ('linker.ld', 'libc.a')},
        })
        digests = {key: compiler[key] for key in (
            'mac_rustc_sha256', 'hosted_rustc_sha256', 'hosted_driver_sha256')}
        # ARM64's Cargo was built before the guest compiler was optimized at the same revision.
        built_with = ({'k5_compiler_digests': digests} if self.arch == 'x86_64' else
                      {'k5_compiler_digests': {**digests, 'hosted_rustc_sha256': '2' * 64},
                       'staging_k5_compiler_digests': digests})
        self.record(self.records / f'k7/{self.arch}.json', {
            **{key: compiler[key] for key in ('fork_commit', 'compiler_tree', 'llvm_commit')},
            **built_with,
            'fixture_sha256': {},
            'cargo_sha256': hashlib.sha256(b'cargo').hexdigest(),
        })
        bld_digest = self.put(self.inputs['bld'] / 'bld', b'bld')
        # The compiler of the K5 record was built alone. That of a toolchain came with the tools.
        library = f'lib/rustlib/{self.arch}-breenix-hosted'
        self.developer = [f'bin/{name}' for name in ('rustc', *toolchain.TOOL_PROGRAMS)] + [
            f'lib/{DRIVER}', f'{library}/target.json', f'{library}/bin/bld',
            *(f'{library}/lib/{name}' for name in developer_sysroot.C_LIBRARIES),
            *(f'{library}/lib/lib{crate}-0123456789abcdef.rlib' for crate in developer_sysroot.CRATES)]
        self.record(self.records / f'developer/{self.arch}.json', {
            'fork_commit': compiler['fork_commit'], 'driver': DRIVER,
            'files_sha256': {name: self.put(self.inputs['developer'] / name, Path(name).name.encode())
                             for name in self.developer}})
        self.record(self.inputs['bld'] / 'build.json', {'files_sha256': {'bld': bld_digest}})
        self.runtime = {name: self.put(self.inputs['kd'] / name, name.encode())
                        for name in ('ld-breenix.so', 'libc.so')}
        self.record(self.inputs['kd'] / 'build.json', self.runtime)
        # The E6 tool target capture pins the tool rlibs, link inputs, targets, bld and runtime.
        files = {f'sysroot/{self.tool_rlib}': self.put(self.inputs['sysroot'] / self.tool_rlib, b'tool std')}
        files.update({f'lib/tools/{name}': self.put(self.inputs['fixture'] / 'lib/tools' / name, name.encode())
                      for name in ('linker.ld', 'libc.a')})
        self.record(self.records / f'e6/{self.arch}.json', {
            'files_sha256': files,
            'targets': {f'targets/{name}.json': self.put(self.inputs['targets'] / f'{name}.json', name.encode())
                        for name in (f'{self.arch}-breenix', f'{self.arch}-breenix-hosted')},
            'bld': bld_digest,
            'runtime': self.runtime,
        })

    @staticmethod
    def put(path, data):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return hashlib.sha256(data).hexdigest()

    def record(self, path, record):
        self.put(path, json.dumps(record).encode())

    def stage(self):
        # The ELF dependency audit takes real ELF files and the host LLVM
        # reader. Keep the real repository pin checks for these fixtures.
        with patch.object(toolchain, 'verify_hosted_elf'):
            return toolchain.stage(self.arch, self.out, self.records, **self.inputs)

    def current(self, candidate, runtime):
        digests = ''.join(f'{digest}  /lib/{name}\n' for name, digest in runtime.items())
        return subprocess.run(
            [sys.executable, toolchain.__file__, 'current', '--out', self.out, candidate],
            input=digests.encode(), capture_output=True, check=False, timeout=10,
        )

    def test_digest_refusal_leaves_no_candidate(self):
        for path in (self.inputs['developer'] / 'lib' / DRIVER, self.inputs['sysroot'] / self.tool_rlib,
                     self.inputs['cargo'], self.inputs['targets'] / f'{self.arch}-breenix.json',
                     self.inputs['fixture'] / 'lib/tools/libc.a', self.inputs['bld'] / 'bld',
                     self.inputs['kd'] / 'ld-breenix.so', self.inputs['kd'] / 'libc.so'):
            with self.subTest(path=path.name):
                original = path.read_bytes()
                path.write_bytes(b'tampered')
                with self.assertRaisesRegex(ValueError, 'SHA-256'):
                    self.stage()
                self.assertFalse(list(self.out.glob(f'{self.arch}-*')))
                self.assertFalse((self.out.parent / 'runtime').exists())
                path.write_bytes(original)

    def test_a_library_that_lacks_a_part_is_refused(self):
        path = self.records / f'developer/{self.arch}.json'
        whole = json.loads(path.read_text())
        parts = [name for name in whole['files_sha256'] if '/rustlib/' in name and not name.endswith('/bld')]
        self.assertGreater(len(parts), 25)
        for part in parts:
            with self.subTest(part=part):
                files = {name: digest for name, digest in whole['files_sha256'].items() if name != part}
                self.record(path, {**whole, 'files_sha256': files})
                name = re.sub('^lib|-[0-9a-f]+.rlib$', '', Path(part).name) if part.endswith('.rlib') else Path(part).name
                with self.assertRaisesRegex(ValueError, f'the library lacks .*{re.escape(name)}$'):
                    self.stage()
                self.assertFalse(list(self.out.glob(f'{self.arch}-*')))

    def test_changed_payload_and_receipt_cannot_override_pins(self):
        for directory, name in (('bld', 'bld'), ('kd', 'ld-breenix.so')):
            with self.subTest(name=name):
                self.out = self.root / f'publish-{directory}/toolchain'
                source = self.inputs[directory] / name
                receipt = self.inputs[directory] / 'build.json'
                original, original_receipt = source.read_bytes(), receipt.read_bytes()
                digest = self.put(source, b'changed fixture bytes')
                record = json.loads(original_receipt)
                (record['files_sha256'] if directory == 'bld' else record)[name] = digest
                self.record(receipt, record)
                try:
                    with self.assertRaisesRegex(ValueError, f'SHA-256.*{re.escape(name)}'):
                        self.stage()
                    self.assertEqual(list(self.out.glob(f'{self.arch}-*')), [])
                    self.assertFalse((self.out.parent / 'runtime').exists())
                finally:
                    source.write_bytes(original)
                    receipt.write_bytes(original_receipt)

    def test_layout_and_manifest(self):
        toolchain_id = self.stage()
        version = self.out / toolchain_id
        manifest = json.loads((version / 'MANIFEST.json').read_text())
        expected = {
            *self.developer, 'bin/cargo', 'bin/bld',
            'lib/libc.a', 'lib/linker.ld', f'sysroot/{self.tool_rlib}',
            f'targets/{self.arch}-breenix.json', f'targets/{self.arch}-breenix-hosted.json',
        }
        self.assertRegex(toolchain_id, rf'^{self.arch}-aaaaaaaa-[0-9a-f]{{8}}$')
        self.assertEqual(manifest['id'], toolchain_id)
        self.assertEqual(manifest['fork_commit'], 'a' * 40)
        self.assertEqual(set(manifest['files']), expected)
        self.assertEqual({str(p.relative_to(version)) for p in version.rglob('*') if p.is_file()},
                         expected | {'MANIFEST.json'})
        for name, facts in manifest['files'].items():
            path = version / name
            mode = 0o755 if '/bin/' in f'/{name}' or name.endswith('.so') else 0o444
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), mode)
            self.assertEqual(facts, {
                'size': path.stat().st_size, 'mode': f'{mode:04o}',
                'sha256': hashlib.sha256(path.read_bytes()).hexdigest(),
            })
        self.assertEqual(set(manifest['runtime']), {f'/lib/{name}' for name in self.runtime})
        for name, digest in self.runtime.items():
            path = self.out.parent / 'runtime' / toolchain_id / name
            self.assertEqual(manifest['runtime'][f'/lib/{name}'], {
                'size': path.stat().st_size, 'mode': '0755', 'sha256': digest,
            })
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o755)

    def test_a_version_changed_after_staging_is_not_installed(self):
        version = self.out / self.stage()
        self.assertEqual(toolchain.verify_version(version), version.name)
        compiler = version / 'bin/rustc'
        original = compiler.read_bytes()
        compiler.write_bytes(b'changed')
        with self.assertRaisesRegex(ValueError, 'differs from the manifest'):
            toolchain.verify_version(version)
        compiler.write_bytes(original)
        (version / 'bin/extra').write_bytes(b'')
        with self.assertRaisesRegex(ValueError, 'files its manifest lists'):
            toolchain.verify_version(version)

    def test_current_is_an_explicit_single_line_activation(self):
        existing = self.out / 'CURRENT'
        self.put(existing, b'x86_64-12345678-abcdef01\n')
        toolchain_id = self.stage()
        self.assertEqual(existing.read_bytes(), b'x86_64-12345678-abcdef01\n')

        valid = self.current(toolchain_id, self.runtime)
        self.assertEqual(valid.returncode, 0, valid.stderr)
        self.assertEqual(valid.stdout, f'{toolchain_id}\n'.encode())
        for candidate in ('../' + toolchain_id, toolchain_id + '\n', 'x86_64-12345678-abcdef01'):
            with self.subTest(candidate=candidate):
                invalid = self.current(candidate, self.runtime)
                self.assertNotEqual(invalid.returncode, 0)
                self.assertEqual(invalid.stdout, b'')
        self.assertEqual(existing.read_bytes(), b'x86_64-12345678-abcdef01\n')

    def test_rollback_requires_both_installed_runtime_digests(self):
        previous = self.stage()
        for installed in ({}, {'ld-breenix.so': '0' * 64, 'libc.so': '1' * 64},
                          {**self.runtime, 'ld-breenix.so': '0' * 64},
                          {**self.runtime, 'libc.so': '1' * 64}):
            with self.subTest(installed=installed):
                refused = self.current(previous, installed)
                self.assertNotEqual(refused.returncode, 0)
                self.assertEqual(refused.stdout, b'')
                self.assertIn(b'installed runtime', refused.stderr)
        restored = self.current(previous, self.runtime)
        self.assertEqual(restored.returncode, 0, restored.stderr)
        self.assertEqual(restored.stdout, f'{previous}\n'.encode())
        (self.out.parent / 'runtime' / previous / 'libc.so').unlink()
        missing_backup = self.current(previous, self.runtime)
        self.assertNotEqual(missing_backup.returncode, 0)
        self.assertEqual(missing_backup.stdout, b'')
        self.assertIn(b'staged runtime differs', missing_backup.stderr)

    def test_staging_changed_runtime_retains_previous_runtime(self):
        previous = self.stage()
        previous_runtime = self.runtime.copy()
        self.runtime['libc.so'] = self.put(self.inputs['kd'] / 'libc.so', b'next libc')
        e6 = json.loads((self.records / f'e6/{self.arch}.json').read_text())
        self.record(self.records / f'e6/{self.arch}.json', {**e6, 'runtime': self.runtime})
        candidate = self.stage()
        self.assertNotEqual(previous, candidate)
        for version, runtime in ((previous, previous_runtime), (candidate, self.runtime)):
            for name, digest in runtime.items():
                path = self.out.parent / 'runtime' / version / name
                self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), digest)

    def test_paired_btest_requires_matching_sources_and_executable(self):
        binary = self.root / 'btest'
        digest = self.put(binary, b'\x7fELF btest')
        (self.root / 'btest.sha256').write_text(f'{dev_base.inputs()} {digest}\n')
        self.assertEqual(dev_base.prebuilt(self.root), binary)
        with patch.object(dev_base, 'inputs', return_value='0' * 64):
            with self.assertRaisesRegex(ValueError, 'receipt'):
                dev_base.prebuilt(self.root)
        binary.write_bytes(b'\x7fELF different')
        with self.assertRaisesRegex(ValueError, 'receipt'):
            dev_base.prebuilt(self.root)

    def stage_elf_runtime(self):
        self.runtime = {name: self.put(self.inputs['kd'] / name, b'\x7fELF ' + name.encode())
                        for name in ('ld-breenix.so', 'libc.so')}
        self.record(self.inputs['kd'] / 'build.json', self.runtime)
        e6 = json.loads((self.records / f'e6/{self.arch}.json').read_text())
        self.record(self.records / f'e6/{self.arch}.json', {**e6, 'runtime': self.runtime})
        # A program written on Breenix that loads objects takes the same C library.
        library = f'lib/rustlib/{self.arch}-breenix-hosted/lib/libc.so'
        developer = json.loads((self.records / f'developer/{self.arch}.json').read_text())
        developer['files_sha256'][library] = self.put(self.inputs['developer'] / library, b'\x7fELF libc.so')
        self.record(self.records / f'developer/{self.arch}.json', developer)
        return self.stage()

    def test_replace_usr_keeps_selection_and_installs_commands(self):
        version = self.out / self.stage_elf_runtime()
        stamp = dev_base.inputs()
        for name, *_ in dev_base.programs():
            digest = self.put(self.root / name, b'\x7fELF ' + name.encode())
            (self.root / f'{name}.sha256').write_text(f'{stamp} {digest}\n')
        mke2fs, debugfs = toolchain.require_e2fsprogs('mke2fs', 'debugfs')
        image = self.root / 'replacement.img'
        subprocess.run([mke2fs, '-q', '-t', 'ext2', image, '8M'], check=True)
        commands = []
        for line in (toolchain.ROOT / 'libs/libbreenix/src/layout.tsv').read_text().splitlines():
            if line.startswith('rule '):
                if 'mkdir /etc/pam.d' not in commands:
                    commands.append('mkdir /etc/pam.d')
                line = f'file etc/pam.d/{line.split()[1]} 0644 0 0'
            if line.startswith(('dir ', 'file ')):
                kind, path, mode, uid, gid = line.split()
                commands.append(f'mkdir /{path}' if kind == 'dir' else f'write /dev/null /{path}')
                prefix = '04' if kind == 'dir' else '010'
                commands.extend([f'set_inode_field /{path} mode {prefix}{mode}',
                                 f'set_inode_field /{path} uid {uid}', f'set_inode_field /{path} gid {gid}'])
            elif line.startswith('link '):
                kind, path, target = line.split()
                commands.append(f'symlink /{path} {target}')
        subprocess.run([debugfs, '-w', '-f', '-', image], input='\n'.join(commands) + '\n',
                       text=True, check=True, capture_output=True)
        with patch.object(toolchain, 'RECORDS', self.records), patch.dict(
                os.environ, BREENIX_DEV_BASE=str(self.root), BREENIX_REPLACE_USR='1'):
            toolchain.release(version, image, dev_base=True)
        source = self.root / 'paired-image'
        source.mkdir()
        subprocess.run([debugfs, '-R', f'rdump /usr {source}', image], check=True, capture_output=True)
        for name in ('clear', 'reset', 'yes', 'sshd', 'bbench'):
            directory = 'sbin' if name == 'sshd' else 'bin'
            self.assertEqual((source / 'usr' / directory / name).read_bytes(), (self.root / name).read_bytes())
        installer = self.root / 'installer'
        subprocess.run(['rustc', '--edition=2021', toolchain.ROOT / 'tests/metal_replace_usr_host.rs',
                        '-o', installer], check=True)
        subprocess.run([installer, self.root], check=True)
        installed = self.root / 'paired-root/usr/bin'
        self.assertEqual((installed / 'btest').read_bytes(), (self.root / 'btest').read_bytes())
        self.assertEqual((installed / 'bcargo').read_bytes(),
                         (toolchain.ROOT / 'userspace/commands/btest/bootstrap/bcargo').read_bytes())

    def test_release_writes_the_selection_and_runtime_into_the_paired_root(self):
        toolchain_id = self.stage_elf_runtime()
        mke2fs, debugfs = toolchain.require_e2fsprogs('mke2fs', 'debugfs')
        tree = self.root / 'tree'
        self.put(tree / 'sbin/init', b'\x7fELF init')
        image = self.root / 'ext2.img'
        subprocess.run([mke2fs, '-q', '-t', 'ext2', '-d', tree, image, '8M'], check=True)

        def release(version, target=None):
            # The checked E6 record is this commit's (toolchain/rust-host/e6/x86_64.json).
            with patch.object(toolchain, 'RECORDS', self.records, create=True):
                return toolchain.release(version, image, target or self.arch)

        def shown(path):
            return subprocess.run([debugfs, '-R', f'cat {path}', image], capture_output=True).stdout

        # A version whose runtime copy changed is refused before the image is touched.
        retained = toolchain.runtime_path(self.out, toolchain_id) / 'libc.so'
        original = retained.read_bytes()
        retained.chmod(0o644)
        retained.write_bytes(b'\x7fELF other libc')
        retained.chmod(0o755)
        before = image.read_bytes()
        with self.assertRaisesRegex(ValueError, 'staged runtime differs'):
            release(self.out / toolchain_id)
        self.assertEqual(image.read_bytes(), before)
        retained.chmod(0o644)
        retained.write_bytes(original)
        retained.chmod(0o755)

        # A retained version staged from other pins (a pre-E6 tool target) is not this
        # commit's E6 toolchain, though its own manifest and runtime agree.
        e6 = json.loads((self.records / f'e6/{self.arch}.json').read_text())
        legacy_libc = self.put(self.inputs['fixture'] / 'lib/tools/libc.a', b'legacy libc.a')
        self.record(self.records / f'e6/{self.arch}.json', {
            **e6, 'files_sha256': {**e6['files_sha256'], 'lib/tools/libc.a': legacy_libc}})
        legacy_id = self.stage()
        self.record(self.records / f'e6/{self.arch}.json', e6)
        self.put(self.inputs['fixture'] / 'lib/tools/libc.a', b'libc.a')
        with self.assertRaisesRegex(ValueError, "not this commit's E6 toolchain"):
            release(self.out / legacy_id)
        self.assertEqual(image.read_bytes(), before)

        other = {'x86_64': 'aarch64', 'aarch64': 'x86_64'}[self.arch]
        with self.assertRaisesRegex(ValueError, f'cannot go into an {other} root'):
            release(self.out / toolchain_id, other)
        self.assertEqual(image.read_bytes(), before)

        self.assertEqual(release(self.out / toolchain_id), toolchain_id)
        self.assertEqual(shown('/usr/lib/breenix/rust-current'), f'{toolchain_id}\n'.encode())
        for name in ('ld-breenix.so', 'libc.so'):
            self.assertEqual(hashlib.sha256(shown(f'/lib/{name}')).hexdigest(), self.runtime[name])
        # metal-build installs it into the release root it hands the paired deploy.
        build = (Path(toolchain.__file__).resolve().parents[1] / 'metal/metal-build').read_text()
        self.assertIn("os.environ.get('BREENIX_E6_DEVBOX')", build)
        self.assertIn("devbox/toolchain.py'), 'release', '--version'", build)


class Arm64ToolchainStageTest(ToolchainStageTest):
    arch = 'aarch64'

    def test_replace_usr_keeps_selection_and_installs_commands(self):
        # btest and bcargo are staged into x86-64 images only.
        version = self.out / self.stage_elf_runtime()
        with patch.object(toolchain, 'RECORDS', self.records), \
                self.assertRaisesRegex(ValueError, 'x86_64 roots only'):
            toolchain.release(version, self.root / 'absent.img', self.arch, dev_base=True)

    def test_a_compiler_cargo_was_not_staged_with_is_refused(self):
        path = self.records / 'k7/aarch64.json'
        k7 = json.loads(path.read_text())
        k7['staging_k5_compiler_digests']['hosted_driver_sha256'] = '3' * 64
        self.record(path, k7)
        with self.assertRaisesRegex(ValueError, 'must match the K5 build record'):
            self.stage()


if __name__ == '__main__':
    unittest.main()
