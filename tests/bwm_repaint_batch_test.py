"""The repaint a window drag makes each frame is one submission, however many windows it covers."""
from pathlib import Path
import unittest
from gt710_gr_live_unwind_test import item
from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]


class RepaintBatch(unittest.TestCase):
    def test_a_repaint_over_four_windows_is_one_submission(self):
        source = (ROOT / 'userspace/programs/src/bwm/chrome.rs').read_text()
        code = item(source, 'pub(super) fn compose_partial_redraw(') + item(source, 'fn draw_window_chrome(')
        run_rust(self, r'''
/// Each draw outside a batch is a submission, as is each outermost batch.
#[derive(Default)] struct Surface { drawn: Vec<&'static str>, submissions: usize, batching: bool, clips: usize }
impl Surface {
    fn width(&self) -> usize { 640 }
    fn height(&self) -> usize { 480 }
    fn push_clip(&mut self, _: Clip) { self.clips += 1; }
    fn pop_clip(&mut self) { self.clips -= 1; }
    fn draw(&mut self, what: &'static str) { self.drawn.push(what); if !self.batching { self.submissions += 1; } }
    fn batch<R>(&mut self, f: impl FnOnce(&mut Surface) -> R) -> R {
        if self.batching { return f(self); }
        self.batching = true;
        let result = f(self);
        self.batching = false;
        self.submissions += 1;
        result
    }
}
struct Clip;
impl Clip { fn new(_: i32, _: i32, _: i32, _: i32) -> Clip { Clip } }
#[derive(Default)] struct Compositor { desktop: Surface, background: Surface }
struct CachedFont;
struct Look { taskbar_height: usize, appbar_height: usize }
fn look() -> Look { Look { taskbar_height: 28, appbar_height: 32 } }
fn px(n: usize) -> usize { n }
struct Window { window_id: u64 }
impl Window { fn bounds(&self) -> (i32, i32, i32, i32) { (0, 0, 640, 480) } }
struct Stack;
impl Stack { fn minimized(&self, _: u64) -> bool { false } fn focus(&self) -> Option<u64> { Some(4) } }
fn ordered_windows<'a>(windows: &'a [Window], _: &Stack) -> impl Iterator<Item = &'a Window> { windows.iter() }
fn draw_taskbar(fb: &mut Surface, _: &[u8], _: &mut Option<CachedFont>) { fb.draw("taskbar"); }
fn draw_window_frame(fb: &mut Surface, _: &Window, _: bool, _: &mut Option<CachedFont>) {
    fb.batch(|fb| fb.draw("frame"));
    fb.draw("title");
    fb.draw("control");
}
fn draw_menu(fb: &mut Surface, _: &mut Option<CachedFont>) { fb.draw("menu"); }
fn draw_appbar(fb: &mut Surface, _: &[Window], _: &Stack, _: &mut Option<CachedFont>) { fb.draw("appbar"); }
mod libgfx { pub mod blit { pub fn blit(fb: &mut crate::Surface, _: &crate::Surface, _: i32, _: i32) { fb.draw("background"); } } }
mod libuitest { pub mod startup { pub fn mark(_: &str) {} } }
@CODE@
#[test]
fn one_submission() {
    let windows = [1, 2, 3, 4].map(|window_id| Window { window_id });
    let mut gpu = Compositor::default();
    compose_partial_redraw(&mut gpu, &windows, &Stack, b"", 0, 0, 640, 480, &mut None);
    let frames = ["frame", "title", "control"].repeat(4);
    let drawn = [&["background", "taskbar"][..], &frames, &["menu", "appbar"]].concat();
    assert_eq!((&gpu.desktop.drawn, gpu.desktop.clips), (&drawn, 0));
    assert_eq!(gpu.desktop.submissions, 1, "a drag waits for the device once per submission");

    let mut chrome = Surface::default();
    draw_window_chrome(&mut chrome, &windows, &Stack, &mut None);
    assert_eq!((&chrome.drawn[..], chrome.submissions), (&drawn[2..], 1));
}
'''.replace('@CODE@', code.replace('pub(super)', '')))


if __name__ == '__main__':
    unittest.main()
