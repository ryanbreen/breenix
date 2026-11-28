//! Force busy/ready transitions at the real readback and capture boundaries.
extern crate libbreenix as breenix_sys;
extern crate libuitest as actual_uitest;
extern crate self as libbreenix;
extern crate self as libuitest;

pub use actual_uitest::{
    capture_marker, compare, messages, phases, schema, settle, FailureClass, ScenarioOutcome,
};
use arena::{Arena, Layout, Slot, SlotRead};
pub use breenix_sys::{errno, error};
use std::sync::Mutex;
use window::abi::{self, op};
const EAGAIN: i32 = errno::Errno::EAGAIN as i32;

#[path = "../../../libs/libuitest/src/arena.rs"]
pub mod arena;
#[path = "../../../libs/libuitest/src/capture.rs"]
pub mod capture;
#[path = "../../../userspace/programs/src/suite_breengel/window_cases/scanout_readback.rs"]
mod readback;
#[path = "../../../libs/libbreenix/src/window.rs"]
pub mod window;

#[derive(Default)]
struct State {
    now: u64,
    calls: usize,
    polls: usize,
    closed: usize,
    busy: bool,
    fatal: bool,
    stall: bool,
    race: bool,
}
static DEVICE: Mutex<State> = Mutex::new(State {
    now: 0,
    calls: 0,
    polls: 0,
    closed: 0,
    busy: false,
    fatal: false,
    stall: false,
    race: false,
});

pub mod types {
    pub use breenix_sys::types::Fd;
    pub struct OwnedFd(Fd);
    impl OwnedFd {
        pub fn new(fd: Fd) -> Self {
            Self(fd)
        }
        pub fn fd(&self) -> Fd {
            self.0
        }
    }
    impl Drop for OwnedFd {
        fn drop(&mut self) {
            crate::DEVICE.lock().unwrap().closed += 1;
        }
    }
}
pub mod time {
    pub fn now_monotonic() -> Result<std::time::Duration, crate::error::Error> {
        Ok(std::time::Duration::from_nanos(
            crate::DEVICE.lock().unwrap().now,
        ))
    }
}
pub mod io {
    use crate::{error::Error, types::Fd};
    pub use breenix_sys::io::{poll_events, PollFd};

    pub fn read(fd: Fd, bytes: &mut [u8]) -> Result<usize, Error> {
        assert_eq!((fd.raw(), bytes.len()), (7, 8));
        bytes.fill(0);
        Ok(bytes.len())
    }

    pub fn poll_ns(fds: &mut [PollFd], left: Option<u64>) -> Result<usize, Error> {
        assert_eq!(fds.len(), 1);
        assert_eq!((fds[0].fd, fds[0].events), (7, poll_events::POLLIN));
        let mut device = crate::DEVICE.lock().unwrap();
        device.polls += 1;
        if device.stall {
            device.now += left.unwrap();
            return Ok(0);
        }
        assert!(
            device.busy || device.race,
            "wait must follow a transient refusal"
        );
        device.busy = false;
        device.race = false;
        device.now += 10;
        Ok(1)
    }
}
pub mod gpu {
    pub use gpu_abi as abi;
    pub struct Mode {
        pub width: u32,
        pub height: u32,
    }
    pub fn current_mode() -> Result<Mode, crate::error::Error> {
        Ok(Mode {
            width: 16,
            height: 4,
        })
    }
}
pub mod syscall {
    pub mod raw {
        pub unsafe fn syscall3(_: u64, operation: u64, ptr: u64, _: u64) -> u64 {
            let mut device = crate::DEVICE.lock().unwrap();
            let op = operation as u32;
            if op == crate::op::PRESENTATION_FD {
                return 7;
            }
            assert_eq!(op, crate::op::SCANOUT_READBACK);
            device.calls += 1;
            if device.fatal {
                return (-(crate::errno::Errno::EIO as i64)) as u64;
            }
            if device.busy {
                if device.race {
                    device.busy = false;
                }
                return (-(crate::EAGAIN as i64)) as u64;
            }

            let rb = unsafe { &mut *(ptr as *mut crate::abi::Readback) };
            assert_eq!((rb.dst_len, rb.record_len), (256, 1024));
            rb.serial = device.calls as u64;
            let bytes = unsafe { std::slice::from_raw_parts_mut(rb.record as *mut u8, 1024) };
            // One completed native composed observation, including both window rows.
            for (at, value) in [
                (0, 2u32),
                (4, 1024),
                (16, 6),
                (20, 5),
                (24, 3),
                (40, 16),
                (44, 4),
                (56, 64),
                (112, 0x60000000),
                (116, 0xa1971b0c),
                (128, 0x60000000),
                (132, 0xa0b50300),
                (152, 0xa0b50300),
                (156, 0x60000000),
                (192, 0x60000000),
                (196, 2),
            ] {
                bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
            }
            for (at, value) in [
                (8, rb.serial),
                (80, 1),
                (104, 2),
                (120, 3),
                (176, 90),
                (184, 4),
                (200, 11),
                (208, 7),
                (216, 70),
                (224, 3),
                (232, 12),
                (240, 9),
                (248, 90),
                (256, 4),
            ] {
                bytes[at..at + 8].copy_from_slice(&value.to_le_bytes());
            }
            unsafe { std::slice::from_raw_parts_mut(rb.dst as *mut u8, 256) }.fill(rb.serial as u8);
            0
        }
    }
}

fn screen_size() -> Result<(usize, usize), String> {
    Ok((16, 4))
}
fn call(op: u32, rb: &mut abi::Readback) -> i64 {
    window::call(op, rb).map_or_else(
        |error| match error {
            error::Error::Os(errno) => -(errno as i64),
        },
        |value| value as i64,
    )
}

#[test]
fn busy_capture_and_continuous_commit_ratio() {
    use window::ObservationKind::Composed;
    let root = std::env::temp_dir().join(format!("capture-busy-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let layout = Layout::for_mode(16, 4).unwrap();
    let arena = |name: &str| Arena::create(&root.join(name), layout).unwrap();

    *DEVICE.lock().unwrap() = State {
        busy: true,
        ..State::default()
    };
    let mut pixels = [0u8; 256];
    let mut record = [0u8; 1024];
    let mut rb = abi::Readback {
        dst: pixels.as_mut_ptr() as u64,
        dst_len: pixels.len() as u64,
        record: record.as_mut_ptr() as u64,
        record_len: 1024,
        ..Default::default()
    };
    assert!(
        window::readback(&mut rb).is_ok(),
        "direct readback must survive a busy present"
    );
    assert_eq!(DEVICE.lock().unwrap().polls, 1);

    *DEVICE.lock().unwrap() = State {
        busy: true,
        ..State::default()
    };
    let mut busy = arena("busy");
    capture::screen(&mut busy, "busy", Composed).unwrap();
    let SlotRead::Final { bytes, .. } = busy.read(Slot::Screen).unwrap() else {
        panic!("no published capture")
    };
    assert_eq!(bytes, vec![2; 256]);
    {
        let device = DEVICE.lock().unwrap();
        assert_eq!((device.calls, device.polls), (2, 1));
    }

    let mut checked = 0;
    for _ in 0..20 {
        DEVICE.lock().unwrap().busy = true;
        let (status, pixels, record) = readback::readback_raw().unwrap();
        if status == 0 {
            checked += 1;
            assert_eq!(
                pixels[0],
                u64::from_le_bytes(record[8..16].try_into().unwrap()) as u8
            );
        }
    }
    assert!(
        checked >= 10,
        "BreenGL 20.1 needs >=10/20 readbacks, got {checked}"
    );

    *DEVICE.lock().unwrap() = State {
        busy: true,
        race: true,
        ..State::default()
    };
    let mut race = arena("race");
    assert!(capture::screen(&mut race, "race", Composed).is_ok());

    *DEVICE.lock().unwrap() = State {
        busy: true,
        stall: true,
        ..State::default()
    };
    let mut timeout = arena("timeout");
    assert!(capture::screen(&mut timeout, "timeout", Composed).is_err());
    assert!(matches!(
        timeout.read(Slot::Screen).unwrap(),
        SlotRead::Partial(_)
    ));
    {
        let device = DEVICE.lock().unwrap();
        assert_eq!(
            (device.now, device.polls, device.closed),
            (settle::BOUND_NS, 1, 1)
        );
    }

    *DEVICE.lock().unwrap() = State {
        fatal: true,
        ..State::default()
    };
    let mut fatal = arena("fatal");
    assert!(capture::screen(&mut fatal, "fatal", Composed).is_err());
    assert!(matches!(
        fatal.read(Slot::Screen).unwrap(),
        SlotRead::Partial(_)
    ));
    {
        let device = DEVICE.lock().unwrap();
        assert_eq!((device.calls, device.polls), (1, 0));
    }

    drop((busy, race, timeout, fatal));
    std::fs::remove_dir_all(root).unwrap();
}
