"""Run Gus Kit's document actions against real image files on the host."""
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


def file_methods(source, names):
    names = list(names) + ['file_busy', 'request_file', 'start_file_io', 'poll_file_io', 'apply_drawing_result']
    return stand_ins(source, '\n'.join(item(source, f'fn {name}(') for name in dict.fromkeys(names)))


def stand_ins(source, methods):
    # These fixtures have no scroll view, picker, text or polygon in hand, kept copies, join on its way, or name for what a save says.
    saved = re.search(r'const SAVED: &str = ("[^"]*");', source).group(1)
    still = re.search(r'const SAVED_STILL: &str = ("[^"]*");', source).group(1)
    methods = methods.replace('SAVED_STILL', still).replace('SAVED', saved)
    for left_out in ['self.layout.scroll.set_offset(0, 0);', 'self.deselect();', 'self.select.lift = None;', 'if action == UNDO && self.select.put_back() { return; }', 'self.keeper.next_drawing();', 'self.keep();', 'self.close_session();', 'self.picked = false;', 'if !self.place_all() { return; }', 'if self.joining.is_some() && !matches!(action, SAVE | SAVE_AS | QUIT) { return; }', 'if action == UNDO && self.polygon.is_some() { return self.take_back(); }']:
        methods = methods.replace(left_out, '')
    methods = methods.replace('session.core.begin(ops);', 'let _ = ops; session.core.submit(DrawOp::Clear);')
    # Nor is there a user group, whose drawings the window could show.
    methods = re.sub(r'\n *// What another member.*\n *let own = .*\n( *)if own .*(\n\1 .*)+\n\1}', '', methods)
    methods = re.sub(r'self\.can_(host|join)\(\)', 'self.can_start_session()', methods).replace('self.come_back();', '').replace(' && self.group.is_none()', '')
    # Nor do they have templates: a new drawing is bare paper, and the file worker works for the drawing alone.
    methods = methods.replace('self.apply_file_result(', 'self.apply_drawing_result(').replace('self.pictures.own.errand = None; ', '').replace('self.leave_save()', 'self.file_io.leave()')
    methods = re.sub(r'\n( *)(unsaved::Pending::Own|FROM_TEMPLATE) => .*(\n\1 .*)+\n\1},?', '', methods)
    methods = re.sub(r'\n *SAVE_AS_TEMPLATE =>.*', '', methods)
    methods = re.sub(r'\n *(unsaved::Pending::Template\(|if self\.live\(\)\.is_none\(\)).*', '', methods)
    methods = methods.replace('for op in &ops { collab::draw(&mut drawing, op); }', 'let _ = (&mut drawing, ops);')
    # No session here has an answer to wait for.
    return methods + '\nfn whole(&self)->&Drawing {self.canvas()}\nfn ask_replace(&mut self, path: PathBuf, _: versions::Seen) { panic!("asked to replace {path:?}"); }'


def file_module():
    source = (ROOT / 'userspace/programs/src/guskit/file_io.rs').read_text()
    return nest_file_module(source.replace('#[path = "files.rs"]\nmod files;', 'use super::files;'))


def nest_file_module(source):
    # These extracted fixtures exercise different subsets of the production request API, whose own
    # tests run with guskit.rs.
    def nested(name, source):
        source = source.replace('//!', '//').split('#[cfg(test)]\nmod tests')[0]
        source = source.replace('libbreenix::crypto::sha256::sha256', 'super::sha256::sha256')
        return f'#[allow(dead_code)] mod {name} {{ use super::libbreenix;\n' + source + '\n}\n'

    programs = ROOT / 'userspace/programs/src'
    # Only the image formats, which the fixture has beside this, take these from here.
    source = source.replace('canvas::Canvas, scene::{self, Drawing}', 'scene::Drawing')
    return (f'#[allow(dead_code)] #[path = "{ROOT / "libs/libbreenix/src/crypto/sha256.rs"}"] mod sha256;\n'
            f'#[path = "{programs / "no_replace.rs"}"] mod no_replace;\n'
            + nested('versions', (programs / 'guskit/versions.rs').read_text())
            + nested('file_io', job_module() + source) + '#[allow(unused_imports)] use file_io::Over;\n')


def job_module():
    # The file worker is breengel's job, which needs only std. No fixture reads a version's date.
    return (f'#[allow(dead_code)] mod breengel {{ #[path = "{ROOT / "libs/breengel/src/job.rs"}"] pub mod job;\n'
            'pub mod local_time { pub fn now() -> i64 { 0 } pub fn in_file_name(_: i64) -> String { "now".into() } } }\n')


DRAIN = """
fn finish_file(app:&mut App) {
    // Drive the event loop's post-frame start and completion poll.
    app.start_file_io();
    while app.file_busy() { app.poll_file_io(); std::thread::yield_now(); }
}
"""


class NewSave(unittest.TestCase):
    def test_new_does_not_replace_opened_image_or_existing_untitled(self):
        source = (ROOT / 'userspace/programs/src/guskit.rs').read_text()
        methods = file_methods(source, ['action', 'perform', 'begin', 'begin_with', 'open_file', 'save', 'save_to'])
        run_host(self, r'''
#[cfg(test)] mod check {
use std::path::{Path,PathBuf};
#[allow(dead_code)] #[path = "CANVAS"] mod canvas;
#[path = "FILES"] mod files;
// SCENE
mod libbreenix { #[allow(dead_code)] #[path = "ATOMIC"] pub mod atomic_file; }
use canvas::{Canvas, History};
mod save_barrier {pub use super::libbreenix::atomic_file::save_with as save;}
FILE_MODULE
const HOST_SESSION:u16=8; const JOIN_SESSION:u16=9;
struct Session {core:Core} struct Core;
impl Core {fn submit(&mut self,_:DrawOp) {}}
use libcollab::wire::DrawOp;
struct SessionDialog;
use std::os::unix::ffi::OsStringExt;
mod session_dialog {pub enum Mode {Host,Join}}
impl SessionDialog {fn new(_:session_dialog::Mode,_:())->Self {Self}}
mod unsaved {pub enum Pending {Quit,New,Open,OpenVersion,Join}}
struct Keeper; impl Keeper {fn folder(&self)->Option<&Path> {None}}
const NEW:u16=1; const QUIT:u16=2; const UNDO:u16=3; const REDO:u16=4; const OPEN:u16=5; const SAVE:u16=6; const SAVE_AS:u16=7; const OPEN_VERSION:u16=10;
struct App { keeper:Keeper,quit:bool,file_io:file_io::State,session:Option<Session>,session_dialog:Option<SessionDialog>, width:usize, height:usize, history:History<Drawing>, clean:[u8;32], file:Option<PathBuf>, known:Option<file_io::Known>, message:String }
impl App {
    fn open_picker(&mut self, _:bool) { panic!("not opening picker"); }
    fn open_picker_in(&mut self, _:bool, _:Vec<u8>) { panic!("not opening picker"); }
    fn request_quit(&mut self) { self.request(unsaved::Pending::Quit) }
    fn can_start_session(&self)->bool {self.session.is_none()}
    fn logical_window(&self) {}
    // The drawing is clean here, so New does what was asked without the unsaved-changes
    // question, which guskit.rs's own tests answer.
    fn request(&mut self, pending:unsaved::Pending) {self.perform(pending)}
    fn canvas(&self)->&Drawing {self.history.canvas()}
    METHODS
}
DRAIN
#[test] fn new_draw_save_preserves_photo() {
    let dir=std::env::temp_dir().join(format!("guskit-new-draw-{}",std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    std::env::set_var("HOME", &dir);
    let path=dir.join("photo.png");
    let mut image=Canvas::new(8,8); image.pencil(&[(1,1),(3,1)],[12,34,56]); let image=Drawing::from(image);
    let original=files::encode("photo.png",&image,8,8).unwrap();
    std::fs::write(&path,&original).unwrap();
    std::fs::write(dir.join("untitled-1.png"),b"keep existing drawing").unwrap();
    let mut app=App { keeper:Keeper,quit:false,file_io:file_io::State::default(),session:None,session_dialog:None,width:8,height:8,clean:image.state(),history:History::new(image),file:None,known:None,message:String::new() };
    app.open_file(path.clone()); finish_file(&mut app); assert!(app.message.is_empty());
    app.action(NEW);
    let drawn=app.history.canvas().preview(&[(5,5),(7,5)],|c,p|c.pencil(p,[7,8,9]));
    app.history.push(drawn.into()); app.action(SAVE); finish_file(&mut app);
    assert_eq!(std::fs::read(&path).unwrap(),original,"New followed by Save overwrote photo.png");
    assert_eq!(std::fs::read(dir.join("untitled-1.png")).unwrap(),b"keep existing drawing");
    assert_eq!(app.file.as_ref(),Some(&dir.join("untitled-2.png")));
    let saved=std::fs::read(app.file.as_ref().unwrap()).unwrap();
    let (decoded,_)=files::decode("untitled-2.png",&saved,8,8).unwrap();
    assert_eq!(decoded.pixels(),app.history.canvas().pixels());
    assert_eq!(app.message,"Saved");
    assert!(!app.quit,"New or Save quit Gus Kit");
    std::fs::remove_dir_all(dir).unwrap();
}
}
'''.replace('CANVAS', str(ROOT / 'userspace/programs/src/guskit/canvas.rs'))
   .replace('FILES', str(ROOT / 'userspace/programs/src/guskit/files.rs'))
   .replace('ATOMIC', str(ROOT / 'libs/libbreenix/src/atomic_file.rs'))
   .replace('METHODS', methods).replace('FILE_MODULE', file_module()).replace('DRAIN', DRAIN))


if __name__ == '__main__':
    unittest.main()
