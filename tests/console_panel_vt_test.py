"""Exercise panel publication across foreground VTs with the production Screen methods."""
from pathlib import Path
import json
import os
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
fixture = ROOT / 'tests/console_panel_vt_test.rs'
with tempfile.TemporaryDirectory(prefix='console-panel-vt-') as tmp:
    path = Path(tmp)
    (path / 'src').mkdir()
    manifest = '\n'.join([
        '[package]', 'name="console-panel-vt-check"', 'version="0.1.0"', 'edition="2021"',
        '[dependencies]',
        f'console-font={{path="{ROOT}/libs/console-font"}}',
    ])
    (path / 'Cargo.toml').write_text(manifest)
    modules = 'extern crate alloc;\n'
    for name in ['boxdraw', 'grid', 'status', 'raster', 'ribbon', 'panel']:
        modules += f'#[path="{ROOT}/kernel/src/console/{name}.rs"] pub mod {name};\n'
    (path / 'src/lib.rs').write_text(modules + f'include!({json.dumps(str(fixture))});\n')
    subprocess.run(['cargo', 'test', '--offline', '--manifest-path', str(path / 'Cargo.toml'), '--lib'],
                   check=True, env=dict(os.environ, CARGO_BUILD_JOBS='1', RUSTFLAGS='-Dwarnings', BREENIX_SOURCE=str(ROOT)))
