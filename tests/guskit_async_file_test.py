"""Drive production file requests, event delivery and presentation over blocked I/O.

Only window/GPU transport and file read/write boundaries are host recorders.
GUSKIT_IO_BASELINE selects the production source revision under test.
"""
from pathlib import Path
import os
import re
import subprocess
import tempfile
import unittest
from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]


def run_host(test, code):
    with tempfile.TemporaryDirectory() as directory:
        work = Path(directory)
        dependencies = '\n'.join(f'{name} = {{ path = "{ROOT / "libs" / name}" }}'
                                 for name in ['libpixcheck', 'libimg', 'libimg-encode', 'libcollab'])
        (work / 'Cargo.toml').write_text('[package]\nname="guskit-review-host"\nversion="0.0.0"\nedition="2021"\n[lints.rust]\nunexpected_cfgs={level="warn",check-cfg=["cfg(target_os, values(\\"breenix\\"))"]}\n[workspace]\n[dependencies]\n' + dependencies)
        (work / 'src').mkdir()
        (work / 'src/lib.rs').write_text(code.replace('// SCENE', scene_module()))
        command = ['taskpolicy', '-b', 'cargo', 'test', '--offline', '--manifest-path', str(work / 'Cargo.toml')]
        # Each generated fixture uses the same package name and version.
        # Keep Cargo from reusing another fixture's compiled test binary.
        env = dict(os.environ, CARGO_BUILD_JOBS='4', RUSTFLAGS='-Dwarnings',
                   CARGO_TARGET_DIR=str(work / 'target'))
        result = subprocess.run(command, capture_output=True, text=True, env=env)
        test.assertEqual(result.returncode, 0, result.stdout + result.stderr)


def scene_module():
    """What a drawing knows, for the fixtures that open and save one."""
    path = ROOT / 'userspace/programs/src/guskit/scene.rs'
    return f'extern crate alloc; #[allow(dead_code, unused_imports)] #[path = "{path}"] mod scene; use scene::Drawing;'


def stand_ins(methods):
    # These fixtures have no scroll view, picker, text or polygon in hand, kept copies, join on its way, or question about a file.
    asking = (ROOT / 'userspace/programs/src/guskit/asking.rs').read_text()
    saved = re.search(r'const SAVED: &str = ("[^"]*");', asking).group(1)
    methods = methods.replace('asking::saved(self.file_at(i), &path)', f'{saved}.to_owned()')
    for left_out in ['self.deselect();', 'if action == UNDO && self.select.put_back() { return; }', 'self.keeper.next_drawing();', 'self.keep();', 'self.close_session();', 'self.picked = false;', 'if !self.place_all() { return; }', 'if self.joining.is_some() && !matches!(action, SAVE | SAVE_AS | QUIT) { return; }', 'if action == UNDO && self.polygon.is_some() { return self.take_back(); }']:
        methods = methods.replace(left_out, '')
    # Nor do they have a view on the drawing, one that is too large for a picture, or a damaged file.
    methods = re.sub(r'\n *let used = image.used\(\);', '', methods)
    methods = re.sub(r'\n *// A drawing opens as its user looked at it.*?\n                }', '', methods, flags=re.S).replace('path, image, look, known', 'path, image, known, ..')
    methods = methods.replace('look: self.look_kept()', 'look: files::Look { at: (0, 0), zoom: 256 }')
    methods = re.sub(r'(Completion::(?:TooLarge|Damaged) \{) [a-z, ]* \}\) => \{.*?\n            \}', r'\1 .. }) => panic!("a question"),', methods, flags=re.S)
    methods = re.sub(r'(Completion::Exported \{) path, still \}\) => .*', r'\1 .. }) => panic!("a picture"),', methods)
    # Nor can another drawing take the place of the one that a question is about.
    methods = methods.replace('if let Some(left) = self.before.take() { return self.save_left(left, path, over, smaller); }', '')
    # Nor is there a user group, whose drawings the window could show.
    methods = re.sub(r'\n *// What another member.*\n *let own = .*\n( *)if own .*(\n\1 .*)+\n\1}', '', methods)
    methods = re.sub(r'self\.can_(host|join)\(\)', 'self.can_start_session()', methods).replace('self.come_back();', '').replace(' && self.group.is_none()', '')
    # Nor do they have templates: the file worker works for the drawing alone.
    methods = methods.replace('self.apply_file_result(', 'self.apply_drawing_result(').replace('self.pictures.own.errand = None; ', '')
    # No session here has an answer to wait for.
    return methods + '\nfn whole(&self)->&Drawing {self.canvas()}\nfn ask_replace(&mut self, path: PathBuf, _: versions::Seen) { panic!("asked to replace {path:?}"); }'


def nest_file_module(source):
    # These extracted fixtures exercise different subsets of the production request API, whose own
    # tests run with guskit.rs.
    def nested(name, source):
        source = source.replace('//!', '//').split('#[cfg(test)]\nmod tests')[0]
        source = source.replace('libbreenix::crypto::sha256::sha256', 'super::sha256::sha256')
        return f'#[allow(dead_code, unused_imports)] mod {name} {{ use super::libbreenix;\n' + source + '\n}\n'

    programs = ROOT / 'userspace/programs/src'
    # Only the image formats, which the fixture has beside this, take these from here.
    source = source.replace('canvas::Canvas, scene::{self, Drawing}', 'scene::Drawing')
    return (f'#[allow(dead_code)] #[path = "{ROOT / "libs/libbreenix/src/crypto/sha256.rs"}"] mod sha256;\n'
            f'#[path = "{programs / "no_replace.rs"}"] mod no_replace;\n'
            + nested('versions', (programs / 'guskit/versions.rs').read_text())
            + nested('file_io', job_module() + source) + '#[allow(unused_imports)] use file_io::{Over, Picture};\n')


def job_module():
    # The file worker is breengel's job, which needs only std. No fixture reads a version's date.
    return (f'#[allow(dead_code)] mod breengel {{ #[path = "{ROOT / "libs/breengel/src/job.rs"}"] pub mod job;\n'
            'pub mod local_time { pub fn now() -> i64 { 0 } pub fn in_file_name(_: i64) -> String { "now".into() } } }\n')


class AsyncFiles(unittest.TestCase):
    def test_save_and_open_acknowledge_a_busy_frame_before_io(self):
        revision = os.environ.get('GUSKIT_IO_BASELINE')
        def source(path):
            return subprocess.check_output(['git', 'show', f'{revision}:{path}'], cwd=ROOT, text=True) if revision else (ROOT / path).read_text()
        app = source('userspace/programs/src/guskit.rs')
        window = source('libs/breengel/src/window.rs')
        names = ['save', 'save_to', 'open_file', 'file_busy', 'request_file', 'start_file_io', 'poll_file_io', 'apply_drawing_result']
        methods = '\n'.join(item(app, f'    fn {name}(') for name in names if f'    fn {name}(' in app)
        io_module = source('userspace/programs/src/guskit/file_io.rs') if 'mod file_io;' in app else ''
        methods = stand_ins(methods)
        # These are the I/O boundary replacements, including baseline synchronous I/O.
        methods = methods.replace('std::fs::read(&path)', 'blocked_read(&path)')
        io_module = io_module.replace('std::fs::read(&path)', 'crate::check::blocked_read(&path)')
        io_module = io_module.replace('std::fs::read(file)', 'crate::check::blocked_read(file)')
        io_module = io_module.replace('#[path = "files.rs"]\nmod files;', 'use super::files;')
        frame = item(app[app.index('fn main()'):], '        let presentation_failed = if redraw') + ' else { false };'
        frame = frame.replace(' || !shown.is_empty() || trouble.is_some() || moves && due', '').replace('trouble.map_or_else(|| present_frame', 'present_frame').replace('redraw, shown), Err)', 'redraw, Vec::new())').replace('&mut win', 'win').replace('&mut app', 'app').replace('app.start_over();', '')
        code = (ROOT / 'tests/fixtures/guskit_async_file.rs').read_text()
        code = code.replace('// FILE_IO_MODULE', nest_file_module(io_module) if io_module else '')
        code = code.replace('// FILE_IO_FIELD', 'file_io: file_io::State, known: Option<file_io::Known>,' if io_module else '')
        code = code.replace('// FILE_IO_INIT', 'file_io: file_io::State::default(), known: None,' if io_module else '')
        code = code.replace('// FILE_METHODS', methods)
        code = code.replace('// DELIVER', item(window, '    fn deliver('))
        code = code.replace('// PRESENT_FRAME', item(app, 'fn present_frame('))
        code = code.replace('// FRAME', frame)
        code = code.replace('// BUSY_CHECK', 'if app.file_busy() { std::thread::yield_now(); }' if io_module else '')
        code = code.replace('// POLL', 'app.poll_file_io();' if 'fn poll_file_io(' in app else '')
        run_host(self, code.replace('CANVAS_PATH', str(ROOT / 'userspace/programs/src/guskit/canvas.rs'))
                 .replace('FILES_PATH', str(ROOT / 'userspace/programs/src/guskit/files.rs'))
                 .replace('ATOMIC_PATH', str(ROOT / 'libs/libbreenix/src/atomic_file.rs')))


if __name__ == '__main__':
    unittest.main()
