extern crate libbreenix as breenix_sys;
extern crate self as breenix_suite;
extern crate self as libbreenix;

pub use breenix_sys::{gpu, memory};
pub use libuitest::input::*;
pub use libuitest::{app, desktop, desktop_snapshot, messages, tree, Session};

pub mod suite {
    pub mod control {
        pub enum Wait {
            InputDelivery,
            TreeCapture,
        }
        pub struct Watchdog;
        impl Watchdog {
            pub fn new(_: Wait) -> Result<Self, String> {
                Ok(Self)
            }
        }
    }
}

pub mod time {
    pub fn sleep_ms(_: u64) -> Result<(), String> {
        Err("polled after terminal source outcome".into())
    }
}

#[path = "../../../libs/libuitest/src/devices.rs"]
mod devices;
use devices::{InputState, RawInput};

// Host builds inject the syscall boundaries while running the full guest modules.
#[allow(dead_code)]
#[path = "../../../libs/libuitest/src/pointer_live.rs"]
mod pointer_live;
#[allow(dead_code)]
#[path = "../../../libs/libuitest/src/devices_runtime.rs"]
mod runtime;
use std::sync::Mutex;
#[derive(Default)]
struct State {
    owner: u32,
    composites: u64,
    next: u32,
    fail_grab: bool,
    caps: Vec<Vec<input::Capability>>,
    effects: Vec<String>,
}
static STATE: Mutex<State> = Mutex::new(State {
    owner: 0,
    composites: 0,
    next: 0,
    fail_grab: false,
    caps: Vec::new(),
    effects: Vec::new(),
});
static FIXTURE: Mutex<()> = Mutex::new(());
pub use breenix_sys::{errno, error};
pub mod ui_clock {
    pub fn now_ns() -> u64 {
        0
    }
}
pub mod window {
    pub use breenix_sys::window::{abi, call, capture_tree, list, read_meta};
    pub unsafe fn raw_call(_: u32, ptr: *mut u8, _: usize) -> i64 {
        let s = super::STATE.lock().unwrap();
        if s.owner == 0 {
            return -(super::errno::Errno::ENOENT as i64);
        }
        *ptr.cast::<abi::CompositorStatus>() = abi::CompositorStatus {
            owner: s.owner,
            composites: s.composites,
            ..Default::default()
        };
        0
    }
}
pub mod input {
    use super::{errno::Errno, error::Error, STATE};
    pub use crate::breenix_sys::input::{axis, disposition, key, kind, Event};
    use std::cell::Cell;
    #[derive(Clone, Debug)]
    pub struct Capability {
        pub kind: u16,
        pub code: u16,
        pub minimum: i32,
        pub maximum: i32,
    }
    #[derive(Default)]
    pub struct Disposition {
        pub serial: u64,
        pub disposition: u32,
        pub window: u64,
        pub reason: u32,
    }
    pub struct Record {
        pub event: Event,
    }
    pub struct Batch<'a> {
        pub events: Vec<(u16, u16, i32)>,
        storage: &'a mut [u8],
        payload: usize,
    }
    impl<'a> Batch<'a> {
        pub fn new(storage: &'a mut [u8]) -> Self {
            Self {
                events: Vec::new(),
                storage,
                payload: 0,
            }
        }
        pub fn event(&mut self, k: u16, c: u16, v: i32, _: u64) -> Result<&mut Self, Error> {
            self.events.push((k, c, v));
            Ok(self)
        }
        pub fn text(&mut self, text: &str, _: u64) -> Result<&mut Self, Error> {
            self.payload += text.len();
            self.events.push((6, 0, text.len() as i32));
            Ok(self)
        }
        pub fn finish(&mut self, _: u64) -> Result<&mut Self, Error> {
            assert_eq!(
                self.storage.len(),
                (self.events.len() + 1) * 32 + self.payload
            );
            Ok(self)
        }
    }
    pub struct Injector(u32);
    impl Injector {
        pub fn create(caps: &[Capability], clock: bool) -> Result<Self, Error> {
            assert!(clock);
            let mut s = STATE.lock().unwrap();
            s.next += 1;
            s.caps.push(caps.to_vec());
            Ok(Self(s.next))
        }
        pub fn id(&self) -> u32 {
            self.0
        }
        pub fn inject(&self, b: &Batch<'_>) -> Result<(), Error> {
            let mut s = STATE.lock().unwrap();
            for (k, c, v) in &b.events {
                s.effects.push(format!("write {} {k} {c} {v}", self.0));
            }
            Ok(())
        }
    }
    impl Drop for Injector {
        fn drop(&mut self) {
            STATE
                .lock()
                .unwrap()
                .effects
                .push(format!("close {}", self.0));
        }
    }
    pub struct Reader {
        attempted_grab: Cell<bool>,
    }
    impl Reader {
        pub fn open(nonblocking: bool) -> Result<Self, Error> {
            assert!(nonblocking);
            Ok(Self { attempted_grab: Cell::new(false) })
        }
        pub fn grab(&self, ids: &[u32]) -> Result<(), Error> {
            self.attempted_grab.set(true);
            let mut s = STATE.lock().unwrap();
            s.effects.push(format!("grab {ids:?}"));
            if s.fail_grab {
                Err(Error::Os(Errno::EAGAIN))
            } else {
                Ok(())
            }
        }
        pub fn read(
            &self,
            _: &mut [u8],
        ) -> Result<std::vec::IntoIter<Result<Record, Error>>, Error> {
            Err(Error::Os(Errno::EAGAIN))
        }
        pub fn dispose(&self, _: &Disposition) -> Result<(), Error> {
            Ok(())
        }
        pub fn outcome(&self, serial: u64) -> Result<Option<Disposition>, Error> {
            assert_eq!(serial, 17);
            Ok(Some(Disposition {
                serial,
                disposition: disposition::WM_HANDLED,
                window: 0,
                reason: 0,
            }))
        }
    }
    impl Drop for Reader {
        fn drop(&mut self) {
            // Track teardown of grab attempts, including a failed grab. The
            // temporary reader used for an outcome query has no grab to close.
            if self.attempted_grab.get() {
                STATE.lock().unwrap().effects.push("ungrab".into());
            }
        }
    }
}

fn owner(owner: u32, composites: u64) {
    let mut s = STATE.lock().unwrap();
    s.owner = owner;
    s.composites = composites;
}
#[test]
fn production_backend() {
    let _fixture = FIXTURE.lock().unwrap();
    use runtime::Devices;
    let mut pair = Devices::create().unwrap();
    assert!(!pair.text("λ🙂").unwrap());
    assert_eq!(pair.ids(), [1, 2]);
    assert_eq!(pair.environment(), b"BREENIX_INPUT_DEVICES=1,2");
    {
        let s = STATE.lock().unwrap();
        assert_eq!(s.caps.len(), 2);
        assert_eq!(
            s.caps[0]
                .iter()
                .map(|c| (c.kind, c.code))
                .collect::<Vec<_>>(),
            (1..=255)
                .map(|c| (1, c))
                .chain([(6, 0)])
                .collect::<Vec<_>>()
        );
        assert_eq!(
            s.caps[1]
                .iter()
                .map(|c| (c.kind, c.code))
                .collect::<Vec<_>>(),
            [(1, 272), (1, 273), (1, 274), (2, 0), (2, 1), (2, 8), (2, 6)]
        );
    }
    let key = RawInput {
        kind: 1,
        code: 42,
        value: 1,
    };
    owner(7, 0);
    pair.observe(Some(7), false).unwrap();
    assert!(!pair.inject(key).unwrap());
    assert!(!pair.motion(7, -9).unwrap());
    owner(7, 1);
    pair.observe(Some(7), false).unwrap();
    assert!(pair.inject(key).unwrap());
    assert!(pair.motion(7, -9).unwrap());
    assert!(pair.text("λ🙂").unwrap());
    owner(0, 0);
    assert!(!pair.inject(key).unwrap());
    owner(8, 0);
    pair.observe(Some(7), true).unwrap();
    assert!(!pair.inject(key).unwrap());
    STATE.lock().unwrap().fail_grab = true;
    assert!(pair.recover(8).is_err());
    assert!(!pair.inject(key).unwrap());
    STATE.lock().unwrap().fail_grab = false;
    pair.recover(8).unwrap();
    assert!(pair
        .inject(RawInput {
            kind: 1,
            code: 272,
            value: 1
        })
        .unwrap());
    assert!(pair
        .inject(RawInput {
            kind: 2,
            code: 8,
            value: -2
        })
        .unwrap());
    pair.destroy().unwrap();
    let s = STATE.lock().unwrap();
    assert_eq!(
        s.effects,
        [
            "write 1 1 42 1",
            "write 2 2 0 7",
            "write 2 2 1 -9",
            "write 1 6 0 6",
            "grab [1, 2]",
            "ungrab",
            "grab [1, 2]",
            "write 2 1 272 1",
            "write 2 2 8 -2",
            "write 1 1 42 0",
            "write 2 1 272 0",
            "close 1",
            "close 2",
            "ungrab"
        ]
    );
}

#[test]
fn terminal_source_does_not_wait_for_future_settle_ack() {
    let _fixture = FIXTURE.lock().unwrap();
    let before = STATE.lock().unwrap().effects.len();
    assert_eq!(pointer_live::wait_pointer_idle(17), Ok(()));
    assert_eq!(STATE.lock().unwrap().effects.len(), before);
}
