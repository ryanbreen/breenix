"""Client pixels remain usable beside the window manager's resize border."""
from pathlib import Path
import unittest
from gt710_gr_live_unwind_test import item
from bwm_look_source import LOOK
from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r'''
const RESIZE_GRAB: usize = 8;
thread_local! { static SCALE: std::cell::Cell<usize> = const { std::cell::Cell::new(1) }; }
fn px(n: usize) -> usize { SCALE.with(|s| n * s.get()) }
fn pxi(n: i32) -> i32 { px(n as usize) as i32 }
#[derive(Debug, PartialEq)]
enum ResizeEdge { TopLeft, TopRight, BottomLeft, BottomRight, Left, Right, Top, Bottom }
CONTROL
struct Window { x: i32, y: i32, width: usize, height: usize, chromeless: bool }
impl Window { METHODS }
fn window() -> Window {
    Window { x: 100, y: 80, width: 800 + px(2 * look().border_width),
             height: 600 + px(look().title_bar_height + 2 * look().border_width), chromeless: false }
}
'''


class ResizeContent(unittest.TestCase):
    def test_resize_grab_scales_from_logical_units(self):
        config = (ROOT / "userspace/programs/src/bwm/config.rs").read_text()
        desk = (ROOT / "userspace/programs/src/bwm/desk.rs").read_text()
        import re
        self.assertRegex(config, r"const RESIZE_GRAB: usize = 8;")
        self.assertRegex(item(desk, "pub(super) fn hit_resize_edge("), r"px\(RESIZE_GRAB\)")
        self.assertRegex(item(config, "pub(super) fn px("), r"n\s*\*\s*ui\(\)\.scale")

    def run_window(self, names, body):
        source = (ROOT / "userspace/programs/src/bwm/desk.rs").read_text()
        methods = "\n".join(item(source, f"pub(super) fn {name}(") for name in names).replace("pub(super)", "")
        control = ("#[derive(Clone, Copy, PartialEq)]\n" + item(source, "pub(super) enum Control {")
                   + "\n" + item(source, "impl Control {")).replace("pub(super)", "")
        # One harness serves both cases; each extracts only the methods it drives.
        run_rust(self, "#![allow(dead_code)]" + LOOK + HARNESS.replace("CONTROL", control).replace("METHODS", methods) + body)

    def test_content_edges_deliver_to_client_and_frame_still_resizes(self):
        self.run_window(["content_x", "content_y", "content_width", "content_height",
                         "total_height", "frame", "hit_content", "hit_resize_edge"], r'''
#[test]
fn client_edges_and_frame() {
    for scale in [1, 2] {
        SCALE.with(|s| s.set(scale));
        let mut w = window();
        let (x, y) = (w.content_x(), w.content_y());
        let r = pxi(look().radius);
        // Actual Gus Kit stroke (10, 176+10), the client's top corners, and where its
        // bottom edge and sides meet the curve of the window's corners.
        for (dx, dy) in [(10, 186), (0, 0), (799, 0), (r, 599), (799 - r, 599), (0, 599 - r), (799, 599 - r)] {
            assert!(w.hit_content(x + dx, y + dy));
            assert_eq!(w.hit_resize_edge(x + dx, y + dy), None, "scale={scale} client=({dx},{dy})");
        }
        assert_eq!(w.hit_resize_edge(x - 1, y + 80), Some(ResizeEdge::Left));
        assert_eq!(w.hit_resize_edge(x + 800, y + 80), Some(ResizeEdge::Right));
        assert_eq!(w.hit_resize_edge(x + 80, y + 600), Some(ResizeEdge::Bottom));
        assert_eq!(w.hit_resize_edge(w.x, w.y), Some(ResizeEdge::TopLeft));
        w.chromeless = true;
        assert_eq!(w.hit_resize_edge(w.x, w.y), None);
    }
}
''')

    def test_rounded_corners_resize_and_the_shadow_is_never_hit(self):
        """The client has no pixels past the curve, and a click on the shadow falls through."""
        self.run_window(["content_x", "content_y", "content_width", "content_height", "total_height",
                         "frame", "content_rect", "corners", "title_rect", "bounds", "hit_title", "hit_any", "hit_content", "hit_resize_edge",
                         "control_rect", "close_btn_rect", "minimize_btn_rect", "hit_close_button", "hit_minimize_button"], r'''
#[test]
fn corners_and_shadow() {
    for scale in [1, 2] {
        SCALE.with(|s| s.set(scale));
        let w = window();
        let (right, bottom) = (w.x + w.width as i32, w.y + w.height as i32);
        let (cx, cy) = (w.content_x(), w.content_y());
        // The client's bottom corner pixels lie past the curve: they resize, like the
        // frame's own corners.
        for (x, y, edge) in [
            (w.x, w.y, ResizeEdge::TopLeft), (right - 1, w.y, ResizeEdge::TopRight),
            (w.x, bottom - 1, ResizeEdge::BottomLeft), (right - 1, bottom - 1, ResizeEdge::BottomRight),
            (cx, cy + 599, ResizeEdge::BottomLeft), (cx + 799, cy + 599, ResizeEdge::BottomRight),
        ] {
            assert!(!w.hit_content(x, y), "scale={scale}: the client owns ({x}, {y}) past the curve");
            assert_eq!(w.hit_resize_edge(x, y), Some(edge), "scale={scale} ({x}, {y})");
        }
        // The tree's content rectangle and corner squares account for every client pixel: past
        // the squares at the frame's corners, none is cut.
        let ([x0, y0, x1, y1], side) = (w.content_rect(), w.corners());
        assert_eq!((x1 - x0, y1 - y0), (800, 600));
        for (x, y) in (y0..y1).flat_map(|y| (x0..x1).map(move |x| (x, y))) {
            let corner = (x < w.x + side || x >= right - side) && (y < w.y + side || y >= bottom - side);
            assert!(w.hit_content(x, y) || corner, "scale={scale}: ({x}, {y}) is cut outside the corner squares");
        }
        // The shadow reaches well past the resize margin, and only that margin is hit.
        let (x0, y0, x1, y1) = w.bounds();
        let g = px(RESIZE_GRAB) as i32;
        assert!(x0 < w.x - g && x1 > right + g && y0 < w.y - g && y1 > bottom + g, "scale={scale}: no soft shadow to test");
        for y in (y0..y1).step_by(3) {
            for x in (x0..x1).step_by(3) {
                let near = x >= w.x - g && x < right + g && y >= w.y - g && y < bottom + g;
                let hit = w.hit_any(x, y) || w.hit_title(x, y) || w.hit_content(x, y)
                    || w.hit_close_button(x, y) || w.hit_minimize_button(x, y) || w.hit_resize_edge(x, y).is_some();
                assert!(near || !hit, "scale={scale}: the shadow at ({x}, {y}) took a click");
            }
        }
        // The controls keep the look's targets, clear of the corner's curve.
        for (bx, by, bw, bh) in [w.close_btn_rect(), w.minimize_btn_rect()] {
            assert_eq!((bw, bh), (px(look().control_size), px(look().control_size)));
            for (x, y) in [(bx, by), (bx + bw as i32 - 1, by), (bx, by + bh as i32 - 1), (bx + bw as i32 - 1, by + bh as i32 - 1)] {
                assert!(w.hit_title(x, y) && (w.hit_close_button(x, y) || w.hit_minimize_button(x, y)));
                assert!(look().contains(w.frame(), scale as i32, x, y));
            }
        }
    }
}
''')


if __name__ == "__main__":
    unittest.main()
