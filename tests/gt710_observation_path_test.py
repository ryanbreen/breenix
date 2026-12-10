"""Execute production CAPS and READBACK record construction on the host.

Only the device, core storage and binding inputs are substituted. The record
construction comes from the shared READBACK implementation.
GT710_OBSERVATION_REV selects the source revision for the red check.
"""
from pathlib import Path
import os
import shutil
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'tests'))
from gt710_gr_live_unwind_test import item


class ObservationPath(unittest.TestCase):
    def test_production_caps_install_and_observation_row(self):
        revision = os.environ.get('GT710_OBSERVATION_REV')

        def source(path):
            if revision:
                return subprocess.check_output(['git', 'show', f'{revision}:{path}'], cwd=ROOT, text=True)
            return (ROOT / path).read_text()

        core = source('kernel/src/gpu/mod.rs')
        readback = item(core, 'fn read_back_impl(' if 'fn read_back_impl(' in core else 'fn read_back(')
        # Execute the production serializer through the boundary before user-copy.
        row = readback[readback.index('    let mut rec ='):readback.index('    // Publish pixels')]
        install = item(core, 'pub(crate) fn install_native(')
        native_identities = 'crate::gk208::transfer_identities(id)' in row
        row = row.replace('#[cfg(target_arch = "x86_64")]', '').replace(
            '#[cfg(not(target_arch = "x86_64"))]\n        let native: Option<(u32,u32)> = None;', '')
        fixture = (ROOT / 'tests/fixtures/gt710_observation_path.rs').read_text()
        fixture = fixture.replace('// INSTALL', install)
        fixture = fixture.replace('@MODES_ARG@', ', MODES.to_vec()' if 'modes: Vec<abi::Mode>' in install else '')
        caps = item(core, '    fn caps_record(').replace('#[cfg(target_arch = "x86_64")]', '')
        fixture = fixture.replace('// CAPS', caps)
        if 'self.reason.parts()' in caps:
            reason = item(core, 'pub(crate) enum CoreFailure') + '\n' + item(core, 'impl CoreFailure')
            fixture = fixture.replace('// CORE_FAILURE', '#[derive(Clone, Copy)]\n' + reason)
            fixture = fixture.replace("reason: &'static str", 'reason: CoreFailure').replace('reason: "absent"', 'reason: CoreFailure::Device("absent")')
        if native_identities:
            fixture = fixture.replace('// NATIVE_IDENTITIES', '''pub fn transfer_identities(id: u32) -> Option<(u32, u32)> {
        assert_eq!(id, 8);
        Some((0x123, 0x456))
    }''')
        fixture = fixture.replace('@WRITER_CONTEXT@', '0x321' if native_identities else '0x123')
        fixture = fixture.replace('@NATIVE_FALLBACK_RESOURCE@', '0x654' if native_identities else '0x456')
        fixture = fixture.replace('// RECORD', row).replace('@ROOT@', str(ROOT))
        priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
        with tempfile.TemporaryDirectory(prefix='gt710-observation-') as directory:
            out = Path(directory)
            (out / 'observation.rs').write_text(source('kernel/src/gpu/observation.rs'))
            shutil.copytree(ROOT / 'kernel/src/gpu/gk208/caps', out / 'caps')
            for name, path in [('caps', 'kernel/src/gpu/gk208/caps.rs'),
                               ('completion', 'kernel/src/gpu/completion.rs')]:
                (out / f'{name}.rs').write_text(source(path))
            (out / 'fixture.rs').write_text(fixture)
            subprocess.run(priority + ['rustc', '--edition=2021', '-Dwarnings',
                '--crate-name', 'gpu_abi', '--crate-type', 'rlib',
                str(ROOT / 'libs/gpu-abi/src/lib.rs'), '-o', str(out / 'libgpu_abi.rlib')], check=True)
            subprocess.run(priority + ['rustc', '--edition=2021', '--test', '-Dwarnings',
                '--extern', f'gpu_abi={out / "libgpu_abi.rlib"}',
                str(out / 'fixture.rs'), '-o', str(out / 'fixture')], check=True)
            subprocess.run([str(out / 'fixture'), '--test-threads=1'], check=True)


if __name__ == '__main__':
    unittest.main()
