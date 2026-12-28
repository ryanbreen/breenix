"""Run the demos' actual render and error bodies without a GPU. What their scenes show and
report is checked in tools/gfx-refgen/gallery/tests/apps.rs."""
from pathlib import Path
import os
import re
import subprocess
import sys
import tempfile
import unittest

from ui_host_check import fixture_command, rustc_dependencies

ROOT = Path(__file__).resolve().parents[1]
SRC = ROOT / 'userspace/programs/src'


def source(name):
    return (SRC / f'{name}.rs').read_text()


# A libgfx that counts what it submits: a call outside a batch is a submission of its own.
STUBS = '''
extern crate self as libgfx;
pub mod color {
#[derive(Clone,Copy)] pub struct Color {pub r:u8,pub g:u8,pub b:u8}
impl Color {pub const BLACK:Self=Self::rgb(0,0,0);pub const WHITE:Self=Self::rgb(255,255,255);pub const fn rgb(r:u8,g:u8,b:u8)->Self{Self{r,g,b}}}
}
pub mod surface {use crate::color::Color;
#[derive(Default)] pub struct Surface {pub submissions:usize,batched:bool}
impl Surface {
pub fn clear(&mut self,_c:Color){self.emit();}
pub fn emit(&mut self){if !self.batched {self.submissions+=1;}}
pub fn batch(&mut self,f:impl FnOnce(&mut Self)){self.batched=true;f(self);self.batched=false;self.submissions+=1;}
}}
pub mod shapes {use crate::{color::Color,surface::Surface};
pub fn fill_rect(f:&mut Surface,_x:i32,_y:i32,_w:i32,_h:i32,_c:Color){f.emit();}
}
'''


class Review(unittest.TestCase):
    def execute(self, code, libraries=(), test=True):
        args = rustc_dependencies(*libraries) if libraries else []
        with tempfile.TemporaryDirectory() as directory:
            path = Path(directory)
            (path / 'test.rs').write_text(code)
            result = subprocess.run((['taskpolicy', '-b'] if sys.platform == 'darwin' else []) +
                                    ['rustc', '--edition=2021', '-Dwarnings',
                                     *(['--test'] if test else []), str(path / 'test.rs'),
                                     *args, '-o', str(path / 'test')],
                                    capture_output=True, text=True, env=dict(os.environ, CARGO_BUILD_JOBS='4'))
            self.assertEqual(result.returncode, 0, result.stderr)
            command = fixture_command(path / 'test') if libraries else [path / 'test']
            return subprocess.run(command, capture_output=True, text=True)

    def test_confetti_frame_batches_200_particles(self):
        # The runner draws a frame in one batch, which the scene must not end. The stub has only
        # filled rectangles, so a drawing call of another kind does not compile here.
        runner = (ROOT / 'libs/breengel/src/app.rs').read_text()
        self.assertIn('win.surface()?.batch(|fb| app.draw(fb, Theme::active()));', runner)
        code = STUBS + f'''
#[path="{SRC}/demos/scene.rs"] pub mod scene;
#[path="{SRC}/demos/status.rs"] pub mod status;
#[path="{SRC}/confetti/scene.rs"] pub mod confetti;
#[test] fn bounded_submissions() {{use scene::Scene;let mut s=confetti::Confetti::new();s.pointer(&libbui::InputState::from_raw(150,100,0,0,0));s.advance(640);
let n=s.tree().children.len();assert!(n>=200,"{{n}} particles");
let mut fb=surface::Surface::default();fb.batch(|fb|s.draw(fb));assert!(fb.submissions<=2,"{{}} submits for {{n}} particles",fb.submissions);}}
'''
        result = self.execute(code, ('libbui', 'libjson'))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)

    def assert_reported(self, result):
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertIn('latched GPU error', result.stderr)
        self.assertNotIn('panicked', result.stderr)

    def test_present_error_reports_failure_without_panicking(self):
        with self.subTest(app='biconkit'):
            text = source('biconkit')
            # Run the exact terminal present/error block in a separate process.
            tail = text[text.rfind('\n', 0, text.rindex('win.present()')) + 1:]
            tail = tail[:tail.rfind('}')].rstrip()
            tail = tail[:tail.rfind('}')].rstrip()
            code = 'struct Win;impl Win{fn present(&mut self)->Result<(), String>{Err("latched GPU error".into())}fn pausing(&self)->bool{false}}\nfn main(){let mut win=Win;\n' + tail + '\n}'
            self.assert_reported(self.execute(code, test=False))
        # The others leave their window to the runner: run each one's `main` on its error.
        runner = (ROOT / 'libs/breengel/src/app.rs').read_text()
        error = runner[runner.index('/// Why `run` stopped'):runner.index('/// How long an idle app sleeps')]
        for name in ['confetti', 'demo', 'particles', 'rectangles']:
            with self.subTest(app=name):
                main = source(name)[source(name).index('fn main()'):]
                module, scene = re.search(r'stage::play\((\w+)::(\w+)::new\(\)\)', main).groups()
                code = f'''mod breengel {{pub mod app {{use core::fmt;pub type Error=&'static str;
{error}
pub fn failed()->Result<(),AppError>{{let _=AppError::Open;Err(AppError::Window("frame","latched GPU error"))}}
}}}}
mod stage {{pub fn play<S>(_:S)->Result<(),crate::breengel::app::AppError>{{crate::breengel::app::failed()}}}}
mod {module} {{pub struct {scene};impl {scene}{{pub fn new()->Self{{Self}}}}}}
{main}'''
                self.assert_reported(self.execute(code, test=False))


if __name__ == '__main__':
    unittest.main()
