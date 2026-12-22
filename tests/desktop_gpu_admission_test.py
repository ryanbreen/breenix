"""Exercise desktop terminal ordering against the shared GPU admission state."""
from pathlib import Path
import subprocess
import tempfile
import unittest

from gt710_gr_live_unwind_test import item

ROOT = Path(__file__).resolve().parents[1]


class DesktopAdmission(unittest.TestCase):
    def test_terminal_waits_for_admission_and_refuses_timeout(self):
        source = (ROOT / 'userspace/programs/src/init.rs').read_text()
        desktop = item(source, 'fn run_desktop_mode(')
        # init starts no terminal: bdm's login screen is the desktop, and init reports it
        # started only once a frame is presented.
        self.assertNotIn('spawn(', desktop)
        self.assertLess(desktop.index('desktop_gpu_ready()'), desktop.index('desktop services started'))
        helper = item(source, 'fn desktop_gpu_ready(')
        fixture = r'''
use std::sync::atomic::{AtomicUsize, Ordering};
static CALLS: AtomicUsize = AtomicUsize::new(0);
static SLEEPS: AtomicUsize = AtomicUsize::new(0);
static ADMIT_AT: AtomicUsize = AtomicUsize::new(3);
static STATUS_CALLS: AtomicUsize = AtomicUsize::new(0);
static PRESENT_AT: AtomicUsize = AtomicUsize::new(1);
mod libbreenix {
    pub mod gpu {
        pub mod abi { pub mod status { pub const ADMITTED: u32 = 1; } }
        pub struct Caps { pub status: u32 }
        pub fn caps() -> (i64, Caps) {
            let n = crate::CALLS.fetch_add(1, crate::Ordering::SeqCst) + 1;
            (0, Caps { status: u32::from(n >= crate::ADMIT_AT.load(crate::Ordering::SeqCst)) })
        }
    }
    pub mod window {
        pub mod abi {
            pub mod op { pub const COMPOSITOR_STATUS: u32 = 1; }
            #[derive(Default)]
            pub struct CompositorStatus { pub presented: u64 }
        }
        pub fn call(op: u32, status: &mut abi::CompositorStatus) -> Result<(), ()> {
            use crate::{ADMIT_AT, CALLS, Ordering, PRESENT_AT, STATUS_CALLS};
            assert_eq!(op, abi::op::COMPOSITOR_STATUS);
            let calls = CALLS.load(Ordering::SeqCst);
            assert!(calls >= ADMIT_AT.load(Ordering::SeqCst), "GPU has not admitted");
            let check = STATUS_CALLS.fetch_add(1, Ordering::SeqCst) + 1;
            if check == 1 {
                assert_eq!(calls, ADMIT_AT.load(Ordering::SeqCst));
            }
            status.presented = u64::from(check >= PRESENT_AT.load(Ordering::SeqCst));
            Ok(())
        }
    }
    pub mod time {
        pub fn sleep_ms(ms: u64) -> Result<(), ()> {
            assert_eq!(ms, 100);
            crate::SLEEPS.fetch_add(1, crate::Ordering::SeqCst); Ok(())
        }
    }
}
// HELPER
#[test]
fn pending_device_is_not_terminal_readiness() {
    assert!(desktop_gpu_ready());
    assert_eq!(CALLS.swap(0, Ordering::SeqCst), 3);
    assert_eq!(SLEEPS.swap(0, Ordering::SeqCst), 2);
    assert_eq!(STATUS_CALLS.swap(0, Ordering::SeqCst), 1);

    PRESENT_AT.store(3, Ordering::SeqCst);
    assert!(desktop_gpu_ready());
    assert_eq!(CALLS.swap(0, Ordering::SeqCst), 5);
    assert_eq!(SLEEPS.swap(0, Ordering::SeqCst), 4);
    assert_eq!(STATUS_CALLS.swap(0, Ordering::SeqCst), 3);

    ADMIT_AT.store(usize::MAX, Ordering::SeqCst);
    assert!(!desktop_gpu_ready());
    assert_eq!(SLEEPS.load(Ordering::SeqCst), 50);
    assert_eq!(STATUS_CALLS.load(Ordering::SeqCst), 0);
}
'''.replace('// HELPER', helper)
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp)
            (path / 'admission.rs').write_text(fixture)
            subprocess.run(['rustc', '--edition=2021', '--test', str(path / 'admission.rs'),
                            '-o', str(path / 'admission')], check=True, cwd=ROOT)
            subprocess.run([str(path / 'admission')], check=True)


if __name__ == '__main__':
    unittest.main()
