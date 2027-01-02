//! Dispatch the real client events and record the metadata at the syscall boundary.
extern crate breengel_system as real_system;
extern crate libbreenix as real_breenix;
extern crate libgfx as real_gfx;
extern crate self as breengel_system;
extern crate self as libgfx;

use std::cell::RefCell;

pub use breengel::{clock, font, pace, timer, tree};
use input::abi::derived_serial;
pub use real_breenix::{errno, error, input, io, time, types};
pub use real_gfx::ttf_font;
use window::abi::{self, Plain};

#[allow(dead_code)] // The imported client modules also expose unrelated window actions.
#[path = "../../../libs/breengel/src/window.rs"]
mod app_window;
/// A window selects the session's look from bwm.conf before it is created; the host has no
/// bwm.conf, whose appearance never changes here, and the events this test orders do not depend
/// on the look.
mod look {
    pub(crate) fn apply() {}
    pub(crate) fn appearance(_dark: bool) {}
}
/// A window names itself to the clipboard before it delivers events; no field here uses it.
mod clipboard {
    pub(crate) fn speak_for(_: u64) {}
}
#[path = "../../../userspace/programs/src/wm_suite/client_input.rs"]
mod client_input;
#[path = "../../../libs/breengel/src/cover.rs"]
mod cover;
pub use event::buttons;
#[allow(dead_code)]
#[path = "../../../libs/breengel/src/event.rs"]
mod event;
#[path = "../../../libs/breengel/src/tree_commit.rs"]
mod tree_commit;

#[derive(Default)]
struct Device {
    events: Vec<abi::WindowEvent>,
    commits: Vec<u64>,
}

thread_local! {
    static DEVICE: RefCell<Device> = RefCell::new(Device::default());
}

mod surface {
    pub use super::real_gfx::surface::{Format, SurfaceError};

    pub struct Surface;
    impl Surface {
        pub fn validate_layout(
            w: usize,
            h: usize,
            stride: usize,
            format: Format,
        ) -> Result<(), SurfaceError> {
            super::real_gfx::surface::Surface::validate_layout(w, h, stride, format).map(|_| ())
        }

        pub fn from_window_target(id: u64, _: usize, _: usize) -> Result<Self, SurfaceError> {
            assert_eq!(id, 12);
            Ok(Self)
        }

        pub fn error(&self) -> Option<i64> {
            None
        }
        pub fn wait(&self) -> Result<(), i64> {
            Ok(())
        }
    }
}

mod window {
    use super::{error::Error, DEVICE};
    use abi::Plain;
    pub use super::real_system::window::{leave, more, next_frame_ns, scale, set_caret, set_fine_scroll, set_full_screen, stay};
    pub use breengel_abi as abi;

    pub struct Trees;
    impl Trees {
        pub fn of(window: &abi::Create) -> Result<Self, Error> {
            assert_eq!(window.id, 1);
            Ok(Self)
        }
        pub fn readers(&self) -> u64 {
            0
        }
        pub fn page_len(&self) -> usize {
            0
        }
        pub fn page(&mut self, _: u32) -> &mut [u8] {
            &mut []
        }
    }

    pub fn create(
        width: u32,
        height: u32,
        buffers: u32,
        tree_kib: u32,
    ) -> Result<abi::Create, Error> {
        Ok(abi::Create {
            id: 1,
            buffer: [12, 13, 0],
            width,
            height,
            buffers,
            tree_kib,
            ..abi::Create::ZERO
        })
    }

    pub fn register(id: u64, _: &[u8]) -> Result<u64, Error> {
        assert_eq!(id, 1);
        Ok(0)
    }

    pub fn destroy(id: u64) -> Result<u64, Error> {
        assert_eq!(id, 1);
        Ok(0)
    }

    pub fn set_title(_: u64, _: &[u8]) -> Result<u64, Error> {
        panic!("no title change in this test");
    }

    pub fn resize(_: u64, _: u32, _: u32) -> Result<abi::Resize, Error> {
        panic!("no window resize in this test");
    }

    pub fn list(_: &mut [abi::WinInfo]) -> Result<usize, Error> {
        panic!("no animation in this test");
    }

    pub fn with_id(_: u32, _: u64) -> Result<u64, Error> {
        panic!("no event descriptor in this test");
    }

    pub fn read_events(
        id: u64,
        out: &mut [abi::WindowEvent],
        _: bool,
        _: u64,
    ) -> Result<usize, Error> {
        assert_eq!(id, 1);
        let events = DEVICE.with_borrow_mut(|device| std::mem::take(&mut device.events));
        out[..events.len()].copy_from_slice(&events);
        Ok(events.len())
    }

    pub fn acquire(id: u64, _: u64) -> Result<abi::Acquire, Error> {
        assert_eq!(id, 1);
        let base = DEVICE.with_borrow(|device| device.commits.len() as u64);
        Ok(abi::Acquire {
            id,
            buffer: 0,
            base,
            ..abi::Acquire::ZERO
        })
    }

    pub fn commit(
        id: u64,
        buffer: u32,
        _: &[abi::Rect],
        meta: Option<&abi::Meta>,
    ) -> Result<abi::Commit, Error> {
        assert_eq!((id, buffer), (1, 0));
        let commit_id = commit_no_change(id, meta)?;
        Ok(abi::Commit {
            commit_id,
            pixel_gen: 1,
            ..abi::Commit::ZERO
        })
    }

    pub fn commit_no_change(id: u64, meta: Option<&abi::Meta>) -> Result<u64, Error> {
        assert_eq!(id, 1);
        let serial = meta
            .expect("client commit publishes its watermark")
            .processed_serial;
        Ok(DEVICE.with_borrow_mut(|device| {
            device.commits.push(serial);
            device.commits.len() as u64
        }))
    }

    pub fn read_meta(id: u64) -> Result<(u64, abi::Meta), Error> {
        assert_eq!(id, 1);
        Ok(DEVICE.with_borrow(|device| (device.commits.len() as u64, abi::Meta::ZERO)))
    }
}

fn raw(serial: u64) -> abi::WindowEvent {
    abi::WindowEvent {
        serial,
        kind: abi::event_kind::POINTER_MOVE,
        ..abi::WindowEvent::ZERO
    }
}

fn queue(serials: &[u64]) {
    DEVICE.with_borrow_mut(|device| device.events.extend(serials.iter().copied().map(raw)));
}

#[test]
fn input_progress_follows_source_order_and_waits_for_redraw() {
    use app_window::{Committed, Handled, Window};
    let derived = derived_serial(10, 1).unwrap();
    let mut client_events = Vec::new();
    let mut processed = 0;
    for serial in [10, derived, 11, 12, derived, 1 << 63] {
        client_input::record(&mut client_events, &mut processed, raw(serial));
        if client_events.len() >= 4 {
            assert_eq!(
                processed, 12,
                "derived/release serial poisoned the suite watermark"
            );
        }
    }

    let mut win = Window::new_without_fonts(b"watermark", 240, 160).unwrap();
    queue(&[10, derived, 11, 12, derived, 1 << 63]);
    assert_eq!(win.dispatch(|_| Handled::NoChange).unwrap(), 6);
    let unchanged = win.commit_no_change().unwrap();
    assert_eq!(
        unchanged.processed_serial, 12,
        "derived/release serial poisoned metadata-only progress"
    );
    win.acquire(0).unwrap();
    let pixels = win.commit(&[]).unwrap();
    assert_eq!(
        pixels.processed_serial, 12,
        "derived/release serial poisoned acquired progress"
    );

    DEVICE.with_borrow_mut(|device| *device = Device::default());
    let mut win = Window::new_without_fonts(b"redraw barrier", 240, 160).unwrap();
    let redraw = derived_serial(11, 1).unwrap();
    queue(&[derived, 11, redraw]);
    assert_eq!(
        win.dispatch(|event| if event.serial == redraw {
            Handled::Redraw
        } else {
            Handled::NoChange
        })
        .unwrap(),
        3
    );
    win.acquire(0).unwrap();
    queue(&[12]);
    assert_eq!(win.dispatch(|_| Handled::NoChange).unwrap(), 1);
    assert_eq!(
        win.commit_no_change().unwrap().processed_serial,
        11,
        "metadata crossed the Redraw barrier"
    );
    assert_eq!(
        win.commit(&[]).unwrap(),
        Committed {
            commit_id: 2,
            pixel_gen: 1,
            processed_serial: redraw
        }
    );
    assert_eq!(
        win.commit_no_change().unwrap(),
        Committed {
            commit_id: 3,
            pixel_gen: 1,
            processed_serial: 12
        }
    );
    DEVICE.with_borrow(|device| assert_eq!(device.commits, [11, redraw, 12]));
}
