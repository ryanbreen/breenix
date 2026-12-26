"""Execute the collaboration stroke helper against Gus Kit's scaled palette.

The host driver replaces input transport and collaboration I/O. Gus Kit's
render/publication, pointer mapping and HSV conversion use production code.
"""
from pathlib import Path
import os
import subprocess
import sys
import tempfile
import unittest

from gt710_gr_live_unwind_test import item
from guskit_layout_test import LABEL_SIZE, source as app_source

ROOT = Path(__file__).resolve().parents[1]


def source(path):
    return app_source(path, 'GUSKIT_COLLAB_BASELINE')


class CollabPalette(unittest.TestCase):
    def test_stroke_selects_the_expected_colour_at_both_scales(self):
        app = source('userspace/programs/src/guskit.rs')
        code = (ROOT / 'tests/fixtures/guskit_layout.rs').read_text()
        code = code.replace('// LAYOUT_MODULE', 'mod dimensions {\n' + source('userspace/programs/src/guskit/dimensions.rs') + '\n}\n' + 'mod layout {\n' + source('userspace/programs/src/guskit/layout.rs') + '\n}\nuse layout::Layout;')
        code = code.replace('// APP_LAYOUT_FIELD', 'layout: Layout, damage: Option<Clip>,')
        code = code.replace('// APP_LAYOUT_INIT', 'layout: Layout::new(scale, 800*scale, 600*scale), damage: None,')
        code = code.replace('// APP_METHODS', '\n'.join(item(app, f'    fn {name}(') for name in ['point', 'pointer', 'choose']))
        code = code.replace('// PRODUCTION', '\n'.join(item(app, f'fn {name}(') for name in ['rgb', 'clip', 'framed', 'knob', 'draw_label', 'render', 'publish']))
        code = code.replace('// PANEL_MODULE', 'mod panel {\n' + source('userspace/programs/src/guskit/panel.rs') + '\n}')
        code = code.replace('// LOOK_MODULE', '#[allow(dead_code)] #[path="' + str(ROOT / 'userspace/programs/src/bwm/look.rs') + '"] mod look;')
        code = code.replace('// NODE_MODULE', source('userspace/programs/src/guskit/node.rs'))
        code = code.replace('// CONSTANTS', '\n'.join(line for line in app.splitlines() if line.startswith('const NAMES:')) + '\n' + LABEL_SIZE)
        scenario = r'''
mod collab_palette {
    use libbui::tree::Tree;
    struct App { model: super::App, published: Tree, stroke: Option<((i32,i32),Vec<(i32,i32)>)> }
    impl App {
        fn attach(&mut self, title: &str) -> Result<(),String> { assert_eq!(title,"Gus Kit (Peer)"); Ok(()) }
        fn key(&mut self, key: u16, modifiers: &[()]) -> Result<(),String> {
            assert!(modifiers.is_empty());
            match key {
                38 => self.model.tool=2,
                1 => assert!(self.model.panel.key(&libbui::KeyInput::new(libbui::Key::Escape)),"Escape closes the picker"),
                _ => panic!("key {key}"),
            }
            Ok(())
        }
        fn tree(&mut self) -> Result<Tree,String> { Ok(self.published.clone()) }
        fn drag(&mut self, key:&str, from:(i32,i32), steps:&[(i32,i32)]) -> Result<(),String> {
            let node=self.published.children.iter().find(|n|n.key==key).ok_or("missing node")?;
            let (x,y)=drag_start(node,from)?;
            super::click(&mut self.model,x,y);
            if key=="canvas" {
                let scale=self.model.layout.scale;
                let point=self.model.point(x,y).ok_or("canvas point outside image")?;
                self.stroke=Some((point,steps.iter().map(|&(x,y)| (x/scale,y/scale)).collect()));
            }
            Ok(())
        }
        fn wait_node(&mut self,key:&str,predicate:impl FnOnce(&serde_json::Value)->bool)->Result<(),String> {
            let value=match key {
                "color-well" => serde_json::json!({"open":self.model.panel.is_open()}),
                _ => { assert_eq!(key,"status"); serde_json::json!({"tool":super::NAMES[self.model.tool],"color":self.model.color()}) }
            };
            if predicate(&value) { Ok(()) } else { Err(format!("status wait cannot pass: {value}")) }
        }
    }
    CANVAS_DRAG
    DRAG_START
    fn attach(t:&mut App,name:&str)->Result<(),String> { t.attach(&format!("Gus Kit ({name})")) }
    enum Op { Stroke { y:usize, color:[u8;3] } }
    struct Script { recorded:Option<(&'static str,Op)> }
    impl Script {
        fn record(&mut self,owner:&'static str,op:Op,refusal:Option<&str>) {
            assert_eq!(refusal,None); self.recorded=Some((owner,op));
        }
        STROKE
    }
    #[test]
    fn collab_palette_colour() {
        for scale in [1,2] { for green in [false,true] {
            let (mut model,_,published)=super::sample(scale,false);
            model.hue=0;model.sat=0;model.val=0;model.selected_color=None;model.stroke=None;model.panel=super::panel::Panel::new(&model.layout);
            let mut t=App {model,published,stroke:None};
            let mut script=Script {recorded:None};
            script.stroke(&mut t,"Peer",20,green).unwrap_or_else(|e|panic!("scale={scale} green={green}: {e}"));
            assert_eq!(t.stroke,Some(((10,20),vec![(30,0)])),"canvas strokes remain in image pixels");
            let Some((owner,Op::Stroke { y,color }))=script.recorded else {panic!("missing stroke")};
            assert_eq!((owner,y,color),("Peer",20,t.model.color()),"the stroke records the colour chosen");
            // The picker's green: hue 120, neither grey nor black.
            assert!(if green {t.model.hue==120 && color[0]==color[2] && color[1]>color[0]} else {color==[0,0,0]},"scale={scale}: {color:?}");
        }}
    }
}
'''
        suite = source('userspace/programs/src/guiapps_suite/guskit.rs')
        helpers = [item(suite, f'pub(super) fn {name}(') for name in ['canvas_drag', 'open_picker', 'pick_green'] if f'fn {name}(' in suite]
        if 'fn green(' in suite:
            helpers.append(item(suite, 'fn green('))
        scenario = scenario.replace('CANVAS_DRAG', '\n'.join(helpers).replace('pub(super) ', ''))
        scenario = scenario.replace('DRAG_START', item(source('libs/libuitest/src/app.rs'), 'pub fn drag_start('))
        scenario = scenario.replace('STROKE', item(source('userspace/programs/src/guiapps_suite/guskit_collab.rs'), '    fn stroke('))
        code += scenario
        (ROOT / 'target').mkdir(exist_ok=True)
        with tempfile.TemporaryDirectory(dir=ROOT / 'target', prefix='guskit-collab-palette-') as directory:
            path = Path(directory)
            (path / 'src').mkdir()
            (path / 'src/lib.rs').write_text(code)
            (path / 'Cargo.toml').write_text(f'''[package]
name = "guskit-collab-palette-check"
version = "0.0.0"
edition = "2021"
[workspace]
[dependencies]
libbui = {{ path = "{ROOT / 'libs/libbui'}" }}
libgfx = {{ path = "{ROOT / 'libs/libgfx'}" }}
libbreenix = {{ path = "{ROOT / 'libs/libbreenix'}" }}
libjson = {{ path = "{ROOT / 'libs/libjson'}" }}
serde_json = {{ package = "libjson-old-name", path = "{ROOT / 'libs/libjson/old-name'}" }}
''')
            env = dict(os.environ, CARGO_BUILD_JOBS='4', RUSTFLAGS='-Dwarnings',
                       CARGO_TARGET_DIR=str(ROOT / 'tools/ui-host-tests/target'))
            priority = ['taskpolicy', '-b'] if sys.platform == 'darwin' else []
            result = subprocess.run(priority + [sys.executable, str(ROOT / 'scripts/host_safety.py'),
                                               'test', '--offline', '--manifest-path', str(path / 'Cargo.toml'),
                                               '--lib', 'collab_palette_colour', '--', '--nocapture'], env=env)
            self.assertEqual(result.returncode, 0)


if __name__ == '__main__':
    unittest.main()
