"""A timing read error must not undo a successful COMPOSITE's client state."""
import unittest

from ui_host_check import run
from gt710_gr_live_unwind_test import item
import gt710_receipt_timing_test as timing


class CompletedFrameTiming(unittest.TestCase):
    run_fixture = timing.ReceiptTiming.run_fixture

    def test_success_advances_the_frame_despite_unavailable_timing(self):
        self.assertEqual(run("bwm_composition", test_args=("completed_frames_advance_when_the_timing_read_fails",)), 0)

    def test_missing_schedule_does_not_reject_a_completed_present(self):
        source = timing.source('kernel/src/gpu/compose.rs')
        start = source.index('    let (period,lead)=dev::presentation_schedule()')
        tail = source[start:source.index('\n}', start)]
        self.run_fixture(r'''
const EIO:i64=-5;
mod dev {pub fn presentation_schedule()->Option<(u64,u64)>{None}}
mod window {pub mod pacing {pub fn publish(serial:u64,at:u64,p:u64,work:u64,lead:u64){assert_eq!((serial,at,p,work,lead),(7,100,0,10,0));}}}
struct Frame {serial:u64}
struct Answer {answer:u64,pixels:u64}
struct Composed {pixels:u64,per_window:u64,presented_ns:u64}
#[test]fn completed_present(){
 let frame=Frame{serial:7};let presented_ns=100;let accepted_ns:u64=90;let began_ns=80;
 let mut a=Answer{answer:0,pixels:0};let answer=4;let scene_work=(123,456);
 let result=(||->Result<Composed,i64>{TAIL})();
 let r=result.expect("completed present rejected for missing timing hint");
 assert_eq!((r.pixels,r.per_window,r.presented_ns),(123,456,100));
 assert_eq!((a.answer,a.pixels),(4,123));
}
'''.replace('TAIL',tail).replace('const EIO:i64=-5;', 'const EIO:i64=-5;' if 'EIO' in tail else ''))


if __name__ == '__main__':
    unittest.main()
