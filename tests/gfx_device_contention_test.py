"""An eligible graphics-lock holder must run before a waiter exhausts a timeslice."""
from pathlib import Path
import unittest
from gt710_gr_live_unwind_test import item
from suite_collection_test import run_rust
ROOT=Path(__file__).resolve().parents[1]
class Contention(unittest.TestCase):
    def test_waiter_schedules_holder_and_preserves_fork_ownership(self):
        source=(ROOT/'libs/system/src/shared/slot.rs').read_text()
        acquire=item(source,'fn acquire(').replace('std::thread::yield_now();','yield_now();')
        run_rust(self,r'''
use std::sync::atomic::{AtomicU64,AtomicUsize,Ordering};
static OWNER:AtomicU64=AtomicU64::new(85);
static YIELDS:AtomicUsize=AtomicUsize::new(0);
fn yield_now(){YIELDS.fetch_add(1,Ordering::Relaxed);OWNER.store(84,Ordering::Release);}
@ACQUIRE@
#[test]fn held_across_a_device_wait(){
 assert_eq!(acquire(&OWNER,42),84);assert_eq!(OWNER.load(Ordering::Acquire),85);assert_eq!(YIELDS.load(Ordering::Relaxed),1);
 OWNER.store(84,Ordering::Release);assert_eq!(acquire(&OWNER,42),84);assert_eq!(YIELDS.load(Ordering::Relaxed),1);
 // A fork abandons a foreign held owner without waiting for a vanished thread.
 OWNER.store(85,Ordering::Release);assert_eq!(acquire(&OWNER,43),85);assert_eq!(OWNER.load(Ordering::Acquire),87);assert_eq!(YIELDS.load(Ordering::Relaxed),1);
}
'''.replace('@ACQUIRE@',acquire))
if __name__=='__main__':unittest.main()
