"""Run Gus Kit's production drawing, semantic publication and pointer mapping on the host.

GUSKIT_LAYOUT_BASELINE selects an older revision for the same behavioral check.
Only GPU/window I/O and unrelated document/session operations are replaced.
"""
from pathlib import Path
import os
import subprocess
import sys
import tempfile
import unittest
from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]
LABEL_SIZE = 'const LABEL_SIZE:f32=12.0;'


def source(path, baseline='GUSKIT_LAYOUT_BASELINE'):
    rev = os.environ.get(baseline)
    if rev:
        text = subprocess.check_output(['git', 'show', f'{rev}:{path}'], cwd=ROOT, text=True)
    else:
        text = (ROOT / path).read_text()
    # The older fixtures assemble app methods individually. Resolve the moved
    # paint methods without changing their independent replay and geometry checks.
    if path == 'userspace/programs/src/guskit.rs' and 'mod paint;' in text:
        paint = source('userspace/programs/src/guskit/paint.rs', baseline)
        text += '\n' + paint.replace('pub(super) fn ', 'fn ')
    return text


# No text is written in these fixtures, there are no fonts to write one in, and nobody pulls.
NO_TEXT = 'select:Default::default(),shown:0,jiggle:Jiggle{held:None},text:None,faces:text::Faces,font:0,letters:0,polygon:None,'
TEXT = """
#[derive(Clone,Copy)] struct Text;
impl Text {
    fn bounds(&self)->Clip {unreachable!()}
    fn frame(&self)->Clip {unreachable!()}
    fn text(&self)->String {unreachable!()}
    fn cursor(&self)->usize {unreachable!()}
    fn selection(&self)->Option<(usize,usize)> {unreachable!()}
    fn restyle(&mut self,_:&text::Faces,_:usize,_:usize) {}
}
mod text {
    pub struct Face {pub name:&'static str}
    pub struct Faces;
    impl Faces {pub fn list(&self)->&[Face] {&[]} pub fn load(&mut self) {}}
}
const TEXT:usize=7;
const PULL:usize=8;
const SELECT:usize=10;
use scene::{Drawing,Thing};
use libcollab::wire::{Area,DrawOp,Id};
/// The image with something painted on it.
fn painted(image:&Drawing,by:impl FnOnce(&mut Canvas))->Drawing {let mut canvas=image.canvas().clone();by(&mut canvas);canvas.into()}
#[derive(Clone,Copy)] struct Jiggle {held:Option<(canvas::Point,canvas::Point)>}
impl Jiggle {
    fn prepare(&mut self,_:&Surface,_:&mut living::Living)->Result<(),String> {Ok(())}
    fn draw(&self,_:&mut Surface,_:(i32,i32),_:i32,_:std::time::Instant,_:impl Fn(u8)->Color) {}
    fn wake(&self,_:std::time::Instant)->Option<std::time::Duration> {None}
}
#[derive(Clone,Copy)] struct Polygon;
impl Polygon {
    fn points(&self)->&[Point] {unreachable!()}
    fn corners(&self)->&[Point] {unreachable!()}
    fn closes(&self)->bool {unreachable!()}
}
use panel::Chosen;
mod jiggle {pub const OWN:u8=u8::MAX;}
use jiggle::OWN;
impl Cursors {fn color(&self,_:u8)->[u8;3] {unreachable!()}}
use layout::{LINES,SIZES};
fn draw_name(_:&mut Surface,_:&text::Face,_:Rect,_:Color) {}
fn draw_word(_:&mut Surface,_:&text::Face,_:&str,_:Rect,_:i32,_:Color) {}
impl App {
    // Nor is there a user group.
    fn draw_people(&self,_:&mut Surface,_:&Theme) {}
    fn people_nodes(&self)->Vec<libbui::tree::Node> {Vec::new()}
    fn drawing_name(&self)->String {self.file.as_ref().map_or("Untitled".into(),|file|file.display().to_string())}
    fn picture(&self)->&Canvas {self.canvas()}
    fn whole(&self)->&Drawing {self.canvas()}
    fn select_at(&mut self,_:&libbui::InputState,_:i32,_:i32) {}
    fn draw_text_marks(&self,_:&mut Surface,_:(i32,i32),_:Color) {}
    fn draw_corners(&self,_:&mut Surface,_:(i32,i32),_:Color) {}
    fn place_all(&mut self)->bool {true}
    fn sheet_nodes(&self)->Vec<libbui::tree::Node> {Vec::new()}
    fn corner_at(&mut self,_:&libbui::InputState,_:i32,_:i32) {}
    fn write_at(&mut self,_:&libbui::InputState,_:i32,_:i32) {}
    fn pull_at(&mut self,_:&libbui::InputState,_:i32,_:i32) {}
    fn wobble(&mut self,_:std::time::Instant)->Option<Clip> {None}
}
"""


def drawing(code, app):
    """Give a fixture the production canvas, and what is painted over it: strokes, textures, and what moves."""
    guskit = ROOT / 'userspace/programs/src/guskit'
    code = code.replace('// CANVAS_MODULE', f'#[path="{guskit / "canvas.rs"}"] mod canvas;\n#[path="{guskit / "living.rs"}"] mod living;\n'
        + '\n'.join(f'#[allow(dead_code,unused_imports)] #[path="{guskit / name}.rs"] mod {name};' for name in ['scene', 'select'])
        + '\nmod collab {\nuse super::canvas::{shape::Style, textures::{edge, Paint}};\nuse libcollab::wire::Look;\n' + item(source('userspace/programs/src/guskit/collab.rs'), 'pub fn look(') + '\n}')
    code = code.replace('// APP_METHODS', '// APP_METHODS\n' + '\n'.join(item(app, f'    fn {name}') for name in [
        'paint(', 'chosen(', 'drawing(', 'stroke_of', 'draw_strokes(', 'draw_parts(', 'strokes(', 'moving(', 'visible(', 'swatch(', 'prepare_living(', 'marks_bounds(', 'in_frame(', 'draw_selection(', 'selected(', 'shown(', 'marks_damage(']))
    code = code.replace('shown:u32,', 'select:select::Select,shown:u32,jiggle:Jiggle,text:Option<Text>,faces:text::Faces,font:usize,letters:usize,polygon:Option<Polygon>,')
    code = code.replace('shown:0,', NO_TEXT) + TEXT
    cursors = source('userspace/programs/src/guskit/cursors.rs')
    return (code + '\nmod stroke {\n' + source('userspace/programs/src/guskit/stroke.rs')
            + '\n}\nuse {stroke::Stroke, canvas::{materials, shape::Style, textures::{Paint, TEXTURES}}, living::{stacked, Fills, Kind}, panel::Well};\n'
            + '\n'.join([item(cursors, 'pub fn overlap(')] + [item(app, f'fn {name}(') for name in ['kind', 'ground', 'textured']] + [next(line for line in app.splitlines() if line.startswith('const MARK:'))]))


class GusKitLayout(unittest.TestCase):
    def test_scaled_drawing_bounds_and_tool_centres(self):
        app = source('userspace/programs/src/guskit.rs')
        code = (ROOT / 'tests/fixtures/guskit_layout.rs').read_text()
        layout = source('userspace/programs/src/guskit/layout.rs') if 'mod layout;' in app else ''
        code = drawing(code, app)
        code = code.replace('// LAYOUT_MODULE', 'mod dimensions {\n' + source('userspace/programs/src/guskit/dimensions.rs') + '\n}\n' + 'mod layout {\n' + layout + '\n}\nuse layout::Layout;' if layout else '')
        code = code.replace('// APP_LAYOUT_FIELD', 'layout: Layout, damage: Option<Clip>,' if layout else '')
        code = code.replace('// APP_LAYOUT_INIT', 'layout: Layout::new(scale, 800*scale, 600*scale), damage: None,' if layout else '')
        code = code.replace('// APP_METHODS', '\n'.join(item(app, f'    fn {name}(') for name in ['point', 'pointer', 'choose', 'show_color']))
        code = code.replace('// PRODUCTION', '\n'.join(item(app, f'fn {name}(') for name in ['rgb', 'clip', 'framed', 'knob', 'union', 'draw_label', 'render', 'publish']))
        code = code.replace('// PANEL_MODULE', 'mod panel {\n' + source('userspace/programs/src/guskit/panel.rs') + '\n}')
        code = code.replace('// LOOK_MODULE', '#[allow(dead_code)] #[path="' + str(ROOT / 'userspace/programs/src/bwm/look.rs') + '"] mod look;')
        code = code.replace('// NODE_MODULE', source('userspace/programs/src/guskit/node.rs'))
        code = code.replace('// CONSTANTS', '\n'.join(line for line in app.splitlines() if line.startswith('const NAMES:')) + '\nuse canvas::shape::POLYGON;' + LABEL_SIZE)
        with tempfile.TemporaryDirectory(prefix='guskit-layout-') as tmp:
            path = Path(tmp)
            (path / 'src').mkdir()
            (path / 'src/lib.rs').write_text(code)
            (path / 'Cargo.toml').write_text(f'''[package]
name = "guskit-layout-check"
version = "0.0.0"
edition = "2021"
[workspace]
[dependencies]
libbui = {{ path = "{ROOT / 'libs/libbui'}" }}
libgfx = {{ path = "{ROOT / 'libs/libgfx'}" }}
libbreenix = {{ path = "{ROOT / 'libs/libbreenix'}" }}
libpixcheck = {{ path = "{ROOT / 'libs/libpixcheck'}" }}
libcollab = {{ path = "{ROOT / 'libs/libcollab'}" }}
libjson = {{ path = "{ROOT / 'libs/libjson'}" }}
serde_json = {{ package = "libjson-old-name", path = "{ROOT / 'libs/libjson/old-name'}" }}
''')
            env = dict(os.environ, CARGO_BUILD_JOBS='4',
                       CARGO_TARGET_DIR=str(ROOT / 'tools/ui-host-tests/target'), RUSTFLAGS='-Dwarnings')
            priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
            result = subprocess.run(priority + ['cargo', 'test', '--offline', '--manifest-path', str(path / 'Cargo.toml'), '--lib', '--', '--nocapture'], env=env)
            self.assertEqual(result.returncode, 0)


if __name__ == '__main__':
    unittest.main()
