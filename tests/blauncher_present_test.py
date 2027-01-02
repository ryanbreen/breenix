"""Run the launcher's frame through the production GPU validator.

Only the GPU syscall boundary is substituted; the launcher's view, libbui, Surface,
BGL encoding, shape geometry and stream validation execute production code.
"""
from pathlib import Path
import os
import re
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]


class LauncherPresent(unittest.TestCase):
    def test_first_frame_is_admitted(self):
        with tempfile.TemporaryDirectory(prefix='blauncher-present-') as directory:
            path = Path(directory)
            for name in ('libgfx', 'bgl', 'libbui', 'system', 'app'):
                (path / name).mkdir()
            # Build the unchanged libraries against a host GPU syscall boundary.
            for name in ('libgfx', 'bgl', 'libbui'):
                manifest = (ROOT / f'libs/{name}/Cargo.toml').read_text()
                def dependency(match):
                    dep = match[1]
                    target = path / dep if dep in ('system', 'bgl', 'libgfx') else ROOT / 'libs' / dep
                    return f'path = "{target}"'
                manifest = re.sub(r'path = "../([^\"]+)"', dependency, manifest)
                library = f'path = "{ROOT}/libs/{name}/src/lib.rs"'
                manifest = (manifest.replace('[lib]', f'[lib]\n{library}') if '[lib]' in manifest
                            else manifest + f'\n[lib]\n{library}\n')
                (path / name / 'Cargo.toml').write_text(manifest)
            (path / 'system/Cargo.toml').write_text(f'''[package]
name="breengel-system"
version="0.1.0"
edition="2021"
[workspace]
[lib]
path="lib.rs"
[dependencies]
gpu-abi={{path="{ROOT}/libs/gpu-abi",features=["alloc"]}}
[features]
suite=[]
''')
            (path / 'system/lib.rs').write_text(f'''
#[path="{ROOT}/libs/libbreenix/src/gpu.rs"] mod calls;
pub mod gpu {{
    pub use crate::calls::*;
    pub const BLENDS_IN_ORDER: bool = false;
    pub mod abi {{ pub use gpu_abi::breengel::paint; pub use crate::calls::abi::*; }}
    // The check here is the one of a device without paints.
    pub fn paints() -> bool {{ false }}
    pub fn steps(pipe: u32) -> Option<u64> {{ abi::stream::steps(pipe, false) }}
    pub fn depth(pipe: u32) -> u64 {{ abi::stream::depth(pipe, false) }}
}}
#[path="{ROOT}/libs/system/src/shared/slot.rs"] pub mod slot;
#[path="{ROOT}/libs/system/src/shared/memory.rs"] pub mod memory;
#[path="{ROOT}/libs/system/src/shared/tree_page.rs"] pub mod tree_page;
#[path="{ROOT}/libs/system/src/shared/font_file.rs"] mod font_file;
pub mod fonts {{
    pub use super::font_file::*;
    pub fn holding(_: &str) -> Vec<FontFile> {{ Vec::new() }}
    pub fn open(_: &std::path::Path) -> std::io::Result<FontBytes> {{ Err(std::io::ErrorKind::NotFound.into()) }}
}}

#[path="{ROOT}/libs/libbreenix/src/errno.rs"] pub mod errno;
#[path="{ROOT}/tests/fixtures/blauncher_gpu_admission.rs"] mod host;
pub use host::SCALE;
pub mod image {{
    pub fn read_only(_: &[u8])->bool {{true}}
    pub fn static_rows(_: &[&[u8]])->bool {{true}}
}}
pub mod error {{ #[derive(Debug)] pub enum Error {{ Os(u8) }} }}
pub mod time {{ pub fn now_monotonic()->Result<std::time::Duration,super::error::Error> {{Ok(std::time::Duration::ZERO)}} }}
pub mod process {{
    pub struct Pid;
    impl Pid {{pub fn raw(&self)->u64 {{1}}}}
    pub fn getpid()->Result<Pid,super::error::Error> {{Ok(Pid)}}
    pub fn yield_now()->Result<(),super::error::Error> {{Ok(())}}
}}
mod syscall {{ pub mod raw {{
    pub unsafe fn syscall3(n:u64,op:u64,p:u64,_len:u64)->u64 {{
        assert_eq!(n,416); crate::host::dispatch(op as u32,p) as u64
    }}
}} }}
''')
            (path / 'app/Cargo.toml').write_text('''[package]
name="blauncher-present-check"
version="0.1.0"
edition="2021"
[workspace]
[[bin]]
name="check"
path="main.rs"
[dependencies]
libgfx={path="../libgfx"}
libbui={path="../libbui"}
breengel-system={path="../system"}
libjson={path="@ROOT@/libs/libjson"}
'''.replace('@ROOT@', str(ROOT)))
            launcher = ROOT / 'userspace/programs/src/blauncher'
            (path / 'app/main.rs').write_text(f'''
use libgfx::{{ttf_font::{{CachedFont,Font}},surface::{{Format,Surface}}}};
#[allow(dead_code)] #[path="{launcher}/catalog.rs"] mod catalog;
#[path="{launcher}/layout.rs"] mod layout;
#[path="{launcher}/node.rs"] mod node;
#[allow(dead_code)] #[path="{launcher}/view.rs"] mod view;
fn main() {{
    let font=Font::parse(include_bytes!("{ROOT}/fonts/DejaVuSans.ttf")).unwrap();
    libbui::text::set_font(Some(CachedFont::with_default_cache(font)),14.0);
    for scale in [1,2] {{
        breengel_system::SCALE.store(scale,std::sync::atomic::Ordering::Relaxed);
        let (w,h)=layout::window(800,0);
        let mut view=view::View::new(catalog::parse(include_str!("{ROOT}/userspace/programs/share/applications/catalog")));
        view.layout((w,h));
        let mut fb=Surface::new((w as u32*scale) as usize,(h as u32*scale) as usize,Format::BGRX).unwrap();
        view.draw(&mut fb,libbui::Theme::active());
        let mapped=fb.error().map(|e|breengel_system::errno::Errno::from_raw(-e));
        assert_eq!(fb.error(),None,"launcher first frame at scale {{scale}}: raw GPU error {{:?}}, Window maps it to {{mapped:?}}",fb.error());
    }}
}}
''')
            subprocess.run(['cargo', 'run', '--offline', '--quiet', '--manifest-path',
                           str(path / 'app/Cargo.toml'), '--bin', 'check'], check=True,
                           env=dict(os.environ, CARGO_BUILD_JOBS='4', RUSTFLAGS='-Dwarnings'))


if __name__ == '__main__':
    unittest.main()
