"""window-manager desktop-control: each bar must be told from the wallpaper under it.

The case once took a bar's middle pixel as drawn when it was not black, and the wallpaper alone
passed (review of PR #4252). This runs the case's bar check on bwm's own wallpaper, with each
bar drawn as bwm tints it, without it, and with a black tint, in the look BREENIX_LOOK names.
"""
from pathlib import Path
import unittest
from gt710_gr_live_unwind_test import item
from bwm_look_source import LOOK
from suite_collection_test import run_rust

ROOT = Path(__file__).resolve().parents[1]

HARNESS = r'''
#![allow(dead_code)]
LOOK
CHECK
fn word([r, g, b]: look::Rgb) -> u32 { 0xff00_0000 | u32::from(r) << 16 | u32::from(g) << 8 | u32::from(b) }

/// bwm's wallpaper with its grid, and each bar tinted over it as bwm's fill_bar does.
struct Screen { s: usize, w: i64, h: i64, bars: [Option<look::Rgb>; 2] }
impl Screen {
    fn new(s: usize, bars: [Option<look::Rgb>; 2]) -> Self { Self { s, w: 1280 * s as i64, h: 800 * s as i64, bars } }
    fn top(&self) -> i64 { (look().taskbar_height * self.s) as i64 }
    fn bottom(&self) -> i64 { (look().appbar_height * self.s) as i64 }
    fn pixel(&self, x: i32, y: i32) -> Result<u32, String> {
        let wallpaper = &look().wallpaper;
        let row = wallpaper.row(y as usize, self.h as usize);
        let step = wallpaper.grid * self.s;
        let under = if x as usize % step == 0 || y as usize % step == 0 { wallpaper.line(row) } else { row };
        let tint = if i64::from(y) < self.top() { self.bars[0] }
            else if i64::from(y) >= self.h - self.bottom() { self.bars[1] } else { None };
        Ok(word(tint.map_or(under, |tint| look::over(tint, look().bar_alpha, under))))
    }
    fn check(&self) -> [Result<(), String>; 2] {
        [bar_drawn(|x, y| self.pixel(x, y), [0, 0, self.w, self.top()], true),
         bar_drawn(|x, y| self.pixel(x, y), [0, self.h - self.bottom(), self.w, self.bottom()], false)]
    }
}

#[test]
fn bars_are_told_from_the_wallpaper() {
    let (taskbar, appbar) = (Some(look().taskbar), Some(look().appbar));
    for s in [1, 2] {
        let [top, bottom] = Screen::new(s, [taskbar, appbar]).check();
        top.unwrap();
        bottom.unwrap();
        let [top, bottom] = Screen::new(s, [None, None]).check();
        assert!(top.is_err() && bottom.is_err(), "scale {s}: the wallpaper alone passed as bars");
        let [top, bottom] = Screen::new(s, [taskbar, None]).check();
        assert!(top.is_ok() && bottom.is_err(), "scale {s}: a missing app bar passed");
        let black = Some([0, 0, 0]);
        let [top, bottom] = Screen::new(s, [black, black]).check();
        top.unwrap();
        bottom.unwrap();
    }
}
'''


class DesktopControlBars(unittest.TestCase):
    def test_bars_are_told_from_the_wallpaper(self):
        cases = (ROOT / "userspace/programs/src/wm_suite/cases.rs").read_text()
        check = item(cases, "fn bar_drawn(")
        run_rust(self, HARNESS.replace("LOOK", LOOK).replace("CHECK", check))


if __name__ == "__main__":
    unittest.main()
