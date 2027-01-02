"""A batch's kept draws go out in one submission, before anything that could change what they sample."""
from pathlib import Path
import unittest
from suite_collection_test import run_rust
ROOT = Path(__file__).resolve().parents[1]


class BatchOrder(unittest.TestCase):
    def test_kept_draws_go_before_other_device_work(self):
        device = '\n'.join(line for line in (ROOT / 'libs/libgfx/src/device.rs').read_text().splitlines()
                           if not line.startswith('//!'))
        run_rust(self, r'''
#![allow(dead_code)] // The device's callers in libgfx are not in this fixture.
extern crate alloc;
use std::sync::Mutex;
static SENT: Mutex<Vec<(u64, Vec<u32>)>> = Mutex::new(Vec::new());
static MADE: Mutex<u64> = Mutex::new(0);
static REFUSE: Mutex<Option<i64>> = Mutex::new(None);
/// The context of any fence, and what a wait for it answers.
static FENCES: Mutex<(u64, Result<(), i64>)> = Mutex::new((0, Ok(())));
mod breengel_system {
    #[path = "@SLOT@"] pub mod slot;
    pub mod process {
        pub struct Pid; impl Pid { pub fn raw(&self) -> u64 { 1 } }
        pub fn getpid() -> Result<Pid, ()> { Ok(Pid) }
    }
    pub mod gpu {
        pub mod abi { pub mod errno { pub const EIO: i64 = 5; pub const EINVAL: i64 = 22; pub const ESTALE: i64 = 116; } }
        pub fn resource_destroy(_: u64) -> i64 { 0 }
    }
}
mod bgl {
    pub mod paint { pub mod block { pub const SHAPE: usize = 20; } }
    #[derive(Clone, Copy, Debug, PartialEq)] pub struct Fence(pub usize);
    impl Fence {
        pub fn context(self) -> u64 { super::FENCES.lock().unwrap().0 }
        pub fn wait(self, _: u64) -> Result<(), i64> { super::FENCES.lock().unwrap().1 }
    }
    pub struct Context { pub id: u64, target: u64, words: Vec<u32> }
    impl Context {
        pub fn handle(&self) -> u64 { self.id }
        pub fn for_pipelines(_: u32) -> Result<Self, i64> {
            let mut made = super::MADE.lock().unwrap();
            *made += 1;
            Ok(Context { id: *made, target: 0, words: Vec::new() })
        }
        pub fn begin(&mut self, target: u64, _: u32, _: u32) { self.target = target; self.words.push(0); }
        pub fn set_origin(&mut self, _: [i32; 2]) {}
        pub fn set_clip(&mut self, _: [i32; 4]) {}
        pub fn round_clips(&mut self, _: &[[u32; paint::block::SHAPE]]) {}
        pub fn put(&mut self, word: u32) { self.words.push(word); }
        pub fn append(&mut self, words: &[u32]) { self.words.extend_from_slice(words); }
        pub fn commands(&self) -> &[u32] { &self.words }
        pub fn discard(&mut self) { self.words.clear(); }
        pub fn submit(&mut self) -> Result<Fence, i64> {
            if let Some(e) = super::REFUSE.lock().unwrap().take() { return Err(e); }
            let mut sent = super::SENT.lock().unwrap();
            sent.push((self.target, self.words.drain(..).filter(|&w| w != 0).collect()));
            Ok(Fence(sent.len()))
        }
    }
}
mod surface {
    pub fn count_submission() {}
    pub fn send_batch(segments: &[Vec<u32>], submit: &mut impl FnMut(&[u32]) -> Result<(), i64>) -> Result<(), i64> {
        submit(&segments.concat())
    }
}
@DEVICE@
fn shape(target: u64, word: u32) { keep(target, 8, 8, [0, 0], [0, 0, 8, 8], &[], |c| c.put(word)).unwrap(); }
fn sent() -> Vec<(u64, Vec<u32>)> { std::mem::take(&mut *SENT.lock().unwrap()) }

#[test]
fn batch_order() {
    // Shapes and samples of one target wait together, through reads of the device.
    shape(1, 10);
    assert_eq!(aside(|d| Ok(d.context.id)), Ok(1));
    shape(1, 11);
    assert!(sent().is_empty());
    // Drawing a glyph into the atlas goes after the draws that sampled it.
    with(|d| { d.context.begin(9, 8, 8); d.context.put(90); d.context.submit() }).unwrap();
    assert_eq!(sent(), [(1, vec![10, 11]), (9, vec![90])]);
    // So does drawing into another batched surface, and destroying a source.
    shape(1, 12);
    shape(2, 20);
    assert_eq!(sent(), [(1, vec![12])]);
    settle();
    assert_eq!(sent(), [(2, vec![20])]);
    // Each surface learns what became of its own draws, once.
    assert_eq!(finish(2), (Some(Fence(1)), None));
    assert_eq!(finish(1), (Some(Fence(1)), None));
    assert_eq!(finish(1), (None, None));
    // A refusal belongs to the surface whose draws were refused, and the next one still draws.
    shape(1, 13);
    *REFUSE.lock().unwrap() = Some(-22);
    shape(2, 21);
    assert_eq!((finish(1), finish(2)), ((None, Some(-22)), (Some(Fence(1)), None)));
    assert_eq!(sent(), [(2, vec![21])]);
    // After a lost context the work that found it draws in a new one.
    shape(1, 14);
    *REFUSE.lock().unwrap() = Some(-5);
    assert_eq!(with(|d| Ok(d.context.id)), Ok(2));
    assert_eq!(finish(1), (None, Some(-5)));
    // So does the work after a wait that found it. A fence of the context before it is stale,
    // and takes nothing from the new one.
    assert_eq!(losses(), 1);
    *FENCES.lock().unwrap() = (2, Err(-116));
    assert_eq!(wait(bgl::Fence(0)), Err(-116));
    assert_eq!((with(|d| Ok(d.context.id)), losses()), (Ok(3), 2));
    *FENCES.lock().unwrap() = (2, Err(-22));
    assert_eq!(wait(bgl::Fence(0)), Err(-116));
    assert_eq!((with(|d| Ok(d.context.id)), losses()), (Ok(3), 2));
    // A long batch is sent in parts, in order.
    for word in 1..=KEPT_DRAWS as u32 + 1 { shape(1, word); }
    assert_eq!(finish(1).1, None);
    let parts = sent();
    assert_eq!(parts.iter().map(|p| p.1.len()).collect::<Vec<_>>(), [KEPT_DRAWS, 1]);
    assert_eq!(parts.concat_words(), (1..=KEPT_DRAWS as u32 + 1).collect::<Vec<_>>());
}
trait Words { fn concat_words(&self) -> Vec<u32>; }
impl Words for Vec<(u64, Vec<u32>)> { fn concat_words(&self) -> Vec<u32> { self.iter().flat_map(|p| p.1.clone()).collect() } }
'''.replace('@DEVICE@', device).replace('@SLOT@', str(ROOT / 'libs/system/src/shared/slot.rs')))


if __name__ == '__main__':
    unittest.main()
