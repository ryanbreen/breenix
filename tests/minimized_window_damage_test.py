#!/usr/bin/env python3
"""#4597: a minimized window is damage once, and not in every later snapshot.

A snapshot damages each window whose place differs from where it was last composed. A
minimized window is no source of a composite, so its old place has to be forgotten by the
composite that uncovers it. When it was not, every snapshot had damage and bwm composed about
240 times a second on a desktop where nothing changed.

This compiles the damage loop of `snapshot` and the success arm of `finish`, both taken from
kernel/src/window/scene.rs unchanged, against a stand-in registry.
"""
from pathlib import Path
import subprocess
import sys
import tempfile

ROOT = Path(__file__).resolve().parents[1]


def block(source, marker):
    start = source.index(marker)
    depth, pos = 1, source.index("{", start) + 1
    while depth:
        depth += (source[pos] == "{") - (source[pos] == "}")
        pos += 1
    return source[start:pos]


scene = (ROOT / "kernel/src/window/scene.rs").read_text()
present = (ROOT / "kernel/src/window/present.rs").read_text()
snapshot, finish = block(scene, "pub fn snapshot("), block(scene, "fn finish(")
damage = block(snapshot, "for w in reg.windows.values() {")
composed = finish[finish.index("for (e, &pixels)"):finish.index("let n = frame.reservation.uncovered")]
composed = composed[len(block(composed, "for (e, &pixels)")):]

HARNESS = r'''
#![allow(dead_code)]
use std::collections::BTreeMap;
mod breengel_abi {
    #[path = "@@ABI@@"] mod abi;
    pub use abi::*;
}
use breengel_abi::Rect;
mod test_control { pub fn reserve(_: u32, _: u64) -> Option<()> { None } }
fn bounds(rects: &[Rect]) -> Rect { rects[0] }
enum Damage { Full, Rects(Vec<Rect>) }
@@PENDING@@
struct Present { pending: PresentDamage, shown: Option<Rect>, shown_z: u32 }
struct Window { id: u64, z: u32, pixel_gen: u64, at: Option<Rect>, present: Present }
impl Window { fn screen_rect(&self) -> Option<Rect> { self.at } }
struct Registry { windows: BTreeMap<u64, Window> }
struct Key { id: u64, pixel_gen: u64, rect: Rect, z: u32 }
struct Source { key: Key }
struct Reservation { sources: Vec<Source> }
struct Frame { reservation: Reservation }

fn snapshot(reg: &Registry) -> (Frame, Vec<Rect>) {
    let (sizing, mut ignored, mut damage) = (false, Vec::<()>::new(), Vec::new());
    @@DAMAGE@@
    let sources = reg.windows.values().filter_map(|w| Some(Source {
        key: Key { id: w.id, pixel_gen: w.pixel_gen, rect: w.at?, z: w.z } })).collect();
    (Frame { reservation: Reservation { sources } }, damage)
}
fn finish(reg: &mut Registry, frame: Frame) {
    @@COMPOSED@@
}
fn compose(reg: &mut Registry) -> Vec<Rect> {
    let (frame, damage) = snapshot(reg);
    finish(reg, frame);
    damage
}
const A: Rect = Rect::new(10, 10, 300, 200);
const B: Rect = Rect::new(200, 100, 300, 200);
fn two() -> Registry {
    let window = |id, at| (id, Window { id, z: id as u32, pixel_gen: 1, at: Some(at),
        present: Present { pending: PresentDamage::new(), shown: None, shown_z: 0 } });
    let mut reg = Registry { windows: [window(1, A), window(2, B)].into() };
    assert_eq!(compose(&mut reg), [A, B]);
    assert_eq!(compose(&mut reg), []);
    reg
}

#[test]
fn a_minimized_window_is_damage_once() {
    let mut reg = two();
    reg.windows.get_mut(&1).unwrap().at = None;
    assert_eq!(compose(&mut reg), [A], "the place it left is painted");
    for _ in 0..3 { assert_eq!(compose(&mut reg), [], "nothing changed since"); }
    reg.windows.get_mut(&1).unwrap().at = Some(A);
    assert_eq!(compose(&mut reg), [A], "a restored window is painted whole");
    assert_eq!(compose(&mut reg), []);
}

#[test]
fn a_window_minimized_during_a_composite_is_painted_over_by_the_next() {
    let mut reg = two();
    let (frame, _) = snapshot(&reg);
    reg.windows.get_mut(&2).unwrap().at = None;
    finish(&mut reg, frame);
    assert_eq!(compose(&mut reg), [B]);
    assert_eq!(compose(&mut reg), []);
}
'''

pending = (present[present.index("pub(super) struct PresentDamage"):present.index("/// A window's presentation state.")]
           .replace("super::bounds", "bounds").replace("pub(super) ", ""))
harness = (HARNESS.replace("@@ABI@@", str(ROOT / "libs/breengel-abi/src/lib.rs"))
           .replace("@@PENDING@@", pending)
           .replace("@@DAMAGE@@", damage)
           .replace("@@COMPOSED@@", composed))
with tempfile.TemporaryDirectory(prefix="breenix-minimized-") as tmp:
    test, binary = Path(tmp) / "minimized.rs", Path(tmp) / "minimized"
    test.write_text(harness)
    built = subprocess.run(["rustc", "--edition=2021", "--test", str(test), "-o", str(binary)], cwd=ROOT)
    sys.exit(built.returncode or subprocess.run([str(binary)]).returncode)
