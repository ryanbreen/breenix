// Exercise the production VT state machine with host scheduler/device stubs.
use std::sync::atomic::AtomicBool;

pub mod process {
    pub struct ProcessId;
    impl ProcessId {
        pub fn new(_: u64) -> Self {
            Self
        }
    }
}
pub mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (0, 0)
    }
}
pub mod per_cpu {
    pub fn in_irq_context() -> bool {
        false
    }
}
pub mod task {
    pub mod thread {
        pub enum ThreadState {
            BlockedOnIO,
        }
    }
    pub mod scheduler {
        pub fn yield_current() {}
    }
    pub mod waitqueue {
        #[derive(PartialEq)]
        pub enum PrepareOutcome {
            Mismatch,
        }
        pub struct WaitQueue;
        impl WaitQueue {
            pub const fn new() -> Self {
                Self
            }
            pub fn notify_all(&self) {}
            pub fn leave(&self) {}
            pub fn begin_wait_if(
                &self,
                _: super::thread::ThreadState,
                _: Option<u64>,
                _: impl FnOnce() -> bool,
            ) -> PrepareOutcome {
                PrepareOutcome::Mismatch
            }
        }
    }
}
pub mod ipc {
    pub mod stdin {
        use crate::task::waitqueue::WaitQueue;

        pub fn input_queue(_: usize) -> &'static WaitQueue {
            static QUEUE: WaitQueue = WaitQueue::new();
            &QUEUE
        }
    }
}
pub mod syscall {
    pub mod display {
        use std::sync::atomic::AtomicU64;
        pub static DISPLAY_OWNER_PID: AtomicU64 = AtomicU64::new(u64::MAX);
        pub static DISPLAY_OWNER_GROUP: AtomicU64 = AtomicU64::new(u64::MAX);
    }
    pub mod signal {
        pub fn signal_process_from_kernel(_: crate::process::ProcessId, _: u32) {}
    }
    pub mod blocking_io {
        pub fn wait_prepared(
            _: &crate::task::waitqueue::WaitQueue,
            _: crate::task::waitqueue::PrepareOutcome,
        ) -> Result<(), i32> {
            Ok(())
        }
    }
}

pub mod gpu {
    pub fn vt_resumed() {
        panic!("GPU frame restoration is outside the host VT state tests")
    }
}
pub mod drivers {
    pub mod xhci {
        pub fn lock_state_changed() {}
    }
}
pub mod keys {
    pub fn set_lights(_: usize, _: u64) {}
}

// The full production module includes device-facing APIs unused by these state tests.
#[allow(dead_code)]
#[path = "../../../kernel/src/console/vt.rs"]
mod vt;
pub static REDRAW: AtomicBool = AtomicBool::new(false);
pub static DISPLAY_TAKEN: AtomicBool = AtomicBool::new(false);
pub struct Console {
    vts: [vt::Vt; vt::VT_COUNT],
    sw: vt::Switching,
}
pub fn with_grid<R>(f: impl FnOnce(&mut Console) -> R) -> Option<R> {
    static CONSOLE: std::sync::Mutex<Console> = std::sync::Mutex::new(Console {
        vts: [const { vt::Vt::new() }; vt::VT_COUNT],
        sw: vt::Switching::new(),
    });
    Some(f(&mut CONSOLE.lock().unwrap()))
}
pub fn wait_until_not_presenting() {}
pub fn ask_repaint() { REDRAW.store(true, std::sync::atomic::Ordering::Release); }
pub fn nudge() {}

#[test]
fn own_vt_font_changes_must_preserve_the_shared_layout() {
    use raster::{Font, Layout, Typeface};
    use std::sync::Arc;

    let mut tty = vt::Vt::new();
    let mut layout = Layout {
        width: 1920, height: 1080, stride_bytes: 7680, bytes_per_pixel: 4,
        reserved: 255, bgr: true, font: Font::for_display(1920, 1080),
        limit: None,
        suite_panel: false,
    };
    let bitmap = Arc::new(Typeface::load(256, 1, vec![0x81; 256 * 32]).unwrap());
    let builtin = vt::share_face(Typeface::default()).unwrap();
    let next = Some(bitmap.clone());
    assert_eq!(tty.set_local_face(layout, true, &None, &next), Err(1));
    assert!(tty.face.is_none() && !tty.grid.bitmap);

    // Once root selects this layout, a matching bitmap is local, but a reset is not.
    layout.font = bitmap.font(layout.width, layout.height);
    tty.set_local_face(layout, true, &None, &next).unwrap();
    let saved = tty.face.clone();
    assert_eq!(tty.set_local_face(layout, true, &saved, &builtin), Err(1));
    assert!(tty.grid.bitmap && Arc::ptr_eq(tty.face.as_ref().unwrap(), &bitmap));
    // A map copied before the load must not restore the previous face.
    assert_eq!(tty.set_local_face(layout, false, &None, &builtin), Err(16));
}

#[test]
fn kd_clearing_the_builtin_map_releases_the_face() {
    use raster::{Font, Layout, Typeface};
    let mut tty = vt::Vt::new();
    let layout = Layout {
        width: 1280, height: 1024, stride_bytes: 5120, bytes_per_pixel: 4,
        reserved: 255, bgr: true, font: Font::for_display(1280, 1024),
        limit: None,
        suite_panel: false,
    };
    let builtin = vt::share_face(Typeface::default()).unwrap();
    tty.set_local_face(layout, false, &None, &builtin).unwrap();
    assert!(tty.face.is_none());
}

#[test]
fn kd_changes_update_the_pending_frame_obligation() {
    let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
    let mut sw = vt::Switching::new();
    let mut t = vt::Terminals {
        vts: &mut vts,
        sw: &mut sw,
    };
    let mut e = vt::Effects::default();
    t.set_mode(1, 9, vt::VT_PROCESS, 10, 12).unwrap();
    t.request(1, vt::Source::Ioctl, &mut e).unwrap();
    t.set_kd(1, 9, true, &mut e).unwrap();
    t.reldisp(1, 9, vt::VT_ACKACQ, &mut e).unwrap();
    assert!(t.active(1), "graphics no longer owes a text frame");

    t.request(0, vt::Source::Ioctl, &mut e).unwrap();
    t.reldisp(1, 9, 1, &mut e).unwrap();
    t.drawn(t.sw.epoch, &mut e);
    t.checked(0, &mut e);
    t.request(1, vt::Source::Ioctl, &mut e).unwrap();
    let obsolete_epoch = t.sw.epoch;
    t.set_kd(1, 9, false, &mut e).unwrap();
    t.reldisp(1, 9, vt::VT_ACKACQ, &mut e).unwrap();
    t.drawn(obsolete_epoch, &mut e);
    assert!(!t.active(1), "text must wait for a fresh frame");
    t.drawn(t.sw.epoch, &mut e);
    assert!(t.active(1));
}

#[test]
fn ks2_switch_lock_is_root_only_and_cancels_a_pending_release() {
    let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
    let mut sw = vt::Switching::new();
    let mut t = vt::Terminals { vts: &mut vts, sw: &mut sw };
    let mut e = vt::Effects::default();
    t.set_mode(0, 9, vt::VT_PROCESS, 10, 12).unwrap();
    assert_eq!(t.lock_switch(false, true, &mut e), Err(1));
    t.request(1, vt::Source::Ioctl, &mut e).unwrap();
    t.lock_switch(true, true, &mut e).unwrap();
    assert!(t.reldisp(0, 9, 1, &mut e).is_err());
    assert_eq!(t.lock_switch(false, false, &mut e), Err(1));
    assert_eq!(t.request(1, vt::Source::Ioctl, &mut e), Err(16));
    assert_eq!(t.sw.fg, 0);
    t.lock_switch(true, false, &mut e).unwrap();
    t.request(1, vt::Source::Ioctl, &mut e).unwrap();
    t.reldisp(0, 9, 1, &mut e).unwrap();
    assert_eq!(t.sw.fg, 1);
}

#[test]
fn only_the_display_owner_can_consent_to_switching() {
    let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
    let mut sw = vt::Switching::new();
    let mut t = vt::Terminals {
        vts: &mut vts,
        sw: &mut sw,
    };
    let mut e = vt::Effects::default();
    // An unrelated VT_PROCESS registration predates the display takeover.
    t.set_mode(0, 8, vt::VT_PROCESS, 10, 12).unwrap();
    t.take_display(9, 0, &mut e).unwrap();
    assert_eq!(t.request(1, vt::Source::Ioctl, &mut e), Err(16));
    assert_eq!(t.sw.fg, 0);
    t.set_mode(0, 8, vt::VT_AUTO, 0, 0).unwrap();
    assert_eq!(t.set_mode(0, 8, vt::VT_PROCESS, 10, 12), Err(16));
    t.set_mode(0, 9, vt::VT_PROCESS, 10, 12).unwrap();
    t.request(1, vt::Source::Ioctl, &mut e).unwrap();
    t.reldisp(0, 9, 0, &mut e).unwrap();
    assert_eq!(t.sw.fg, 0);
}

#[test]
fn late_ack_allows_release_before_readback() {
    let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
    let mut sw = vt::Switching::new();
    let mut t = vt::Terminals {
        vts: &mut vts,
        sw: &mut sw,
    };
    let mut e = vt::Effects::default();
    t.set_mode(1, 9, vt::VT_PROCESS, 10, 12).unwrap();
    t.request(1, vt::Source::Ioctl, &mut e).unwrap();
    t.request(2, vt::Source::Ioctl, &mut e).unwrap();
    t.drawn(t.sw.epoch, &mut e);
    t.reldisp(1, 9, vt::VT_ACKACQ, &mut e).unwrap();
    assert!(t.active(1));
    // Contract 4.4: release starts now; acquisition waits for read-back.
    t.request(3, vt::Source::Ioctl, &mut e).unwrap();
    assert_eq!(t.sw.fg, 1);
    t.reldisp(1, 9, 1, &mut e).unwrap();
    assert_eq!(t.sw.fg, 1);
    t.checked(1, &mut e);
    assert_eq!(t.sw.fg, 3);
}

#[test]
fn latest_activation_replaces_the_request_queued_during_acquisition() {
    for release_before_readback in [false, true] {
        let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
        let mut sw = vt::Switching::new();
        let mut t = vt::Terminals {
            vts: &mut vts,
            sw: &mut sw,
        };
        let mut e = vt::Effects::default();
        t.set_mode(1, 9, vt::VT_PROCESS, 10, 12).unwrap();
        t.request(1, vt::Source::Ioctl, &mut e).unwrap(); // tty2 acquiring
        t.request(2, vt::Source::Ioctl, &mut e).unwrap(); // tty3 queued
        t.drawn(t.sw.epoch, &mut e);
        t.reldisp(1, 9, vt::VT_ACKACQ, &mut e).unwrap();
        t.request(3, vt::Source::Ioctl, &mut e).unwrap(); // tty4 supersedes tty3
        if release_before_readback {
            t.reldisp(1, 9, 1, &mut e).unwrap();
        }
        assert_eq!(t.sw.fg, 1, "read-back still holds tty2");
        t.checked(1, &mut e);
        if !release_before_readback {
            t.reldisp(1, 9, 1, &mut e).unwrap();
        }
        assert_eq!(t.sw.fg, 3, "the latest destination is tty4");
        t.drawn(t.sw.epoch, &mut e);
        t.checked(3, &mut e);
        assert!(t.active(3), "tty3 must not replay after tty4's read-back");
    }
}

#[test]
fn preinstalled_history_survives_the_first_process_write() {
    let before = with_grid(|console| {
        let g = &mut console.vts[0].grid;
        g.set_storage(vec![grid::BLANK; 24].leak(), vec![grid::BLANK; 24].leak());
        g.set_size(8, 3);
        g.set_history(vec![grid::BLANK; grid::HISTORY_LINES * 8].leak());
        g.write(b"first\r\nsecond\r\nthird\r\nfourth");
        g.scroll_view(1);
        g.view_row(0).to_vec()
    })
    .unwrap();
    vt::ensure_history(0);
    with_grid(|console| {
        let g = &console.vts[0].grid;
        assert_eq!(g.view(), 1);
        assert_eq!(g.view_row(0), before);
    })
    .unwrap();
}

#[test]
fn cursor_presentations_follow_current_ownership_and_drain_before_text() {
    assert!(vt::Presentation::begin_cursor().is_none());
    vt::take_display(77, 1).unwrap();
    assert!(vt::Presentation::begin_cursor().is_none(), "takeover must quiesce first");
    syscall::display::DISPLAY_OWNER_GROUP.store(77, std::sync::atomic::Ordering::Release);
    syscall::display::DISPLAY_OWNER_PID.store(77, std::sync::atomic::Ordering::Release);
    let pass = vt::Presentation::begin_cursor().expect("foreground owner permits cursor");
    vt::give_back_display();
    assert!(vt::Presentation::begin_cursor().is_none());
    assert!(vt::wait_for_presentations(), "text must wait for the admitted cursor pass");
    drop(pass);
    assert!(!vt::wait_for_presentations());

    vt::take_display(77, 1).unwrap();
    with_grid(|console| {
        let mut t = vt::Terminals { vts: &mut console.vts, sw: &mut console.sw };
        let mut e = vt::Effects::default();
        t.set_mode(0, 77, vt::VT_PROCESS, 10, 12).unwrap();
        t.request(1, vt::Source::Ioctl, &mut e).unwrap();
        t.reldisp(0, 77, 1, &mut e).unwrap();
    });
    assert!(vt::Presentation::begin_cursor().is_none(), "background owner cannot draw cursor");
    assert!(vt::Presentation::begin(true).is_none(), "background compositor cannot present");
    assert!(vt::process_exited(77));
    assert!(vt::Presentation::begin_cursor().is_none(), "exited owner cannot draw cursor");
}

#[test]
fn nested_display_giveback_restores_released_vt_custody() {
    for exit in [false, true] {
        let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
        let mut sw = vt::Switching::new();
        let mut t = vt::Terminals { vts: &mut vts, sw: &mut sw };
        let mut e = vt::Effects::default();
        t.take_display_nested(9, 0, &mut e).unwrap();
        t.set_mode(0, 9, vt::VT_PROCESS, 10, 12).unwrap();
        t.request(1, vt::Source::Ioctl, &mut e).unwrap();
        t.reldisp(0, 9, 1, &mut e).unwrap();
        t.drawn(t.sw.epoch, &mut e);
        t.checked(1, &mut e);
        t.take_display_nested(10, 1, &mut e).unwrap();
        if exit { assert!(t.exited(10, &mut e)); }
        else { t.give_back_display(&mut e); }
        assert!(t.kd_graphics(0), "saved owner keeps KD_GRAPHICS");
        assert!(!t.kd_graphics(1), "departed owner's VT returns to text");
        assert!(vt::presentation_suspended(), "restored owner is offscreen");
        // A third party cannot seize the restored owner's VT protocol.
        assert_eq!(t.set_mode(0, 11, vt::VT_PROCESS, 10, 12), Err(16));
        t.give_back_display(&mut e);
        assert!(!t.kd_graphics(0));
    }
}

#[test]
fn nested_display_restore_completes_graphics_acquisition_without_a_text_frame() {
    let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
    let mut sw = vt::Switching::new();
    let mut t = vt::Terminals { vts: &mut vts, sw: &mut sw };
    let mut e = vt::Effects::default();
    t.take_display_nested(9, 0, &mut e).unwrap();
    t.set_mode(0, 9, vt::VT_PROCESS, 10, 12).unwrap();
    t.request(1, vt::Source::Ioctl, &mut e).unwrap();
    t.reldisp(0, 9, 1, &mut e).unwrap();
    t.drawn(t.sw.epoch, &mut e);
    t.checked(1, &mut e);
    t.request(0, vt::Source::Ioctl, &mut e).unwrap();
    t.take_display_nested(10, 0, &mut e).unwrap();
    t.give_back_display(&mut e);
    t.reldisp(0, 9, vt::VT_ACKACQ, &mut e).unwrap();
    assert!(t.active(0), "restored graphics owner must not wait for a text frame");
}

/// TIOCLINUX blanking (K71): subcode 15 names the blanked terminal, the
/// render thread's frame carries the blank, and only a switch or `KD_TEXT`
/// on the foreground ends it (TIOCLINUX(2const)).
#[test]
fn k71_a_blank_lasts_until_a_switch_or_foreground_kd_text() {
    let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
    let mut sw = vt::Switching::new();
    let mut t = vt::Terminals { vts: &mut vts, sw: &mut sw };
    let mut e = vt::Effects::default();
    assert_eq!(t.blanked(), 0);
    t.set_blank(true).unwrap();
    assert_eq!(t.blanked(), 1);
    assert!(vt::frame(&t).blank);
    t.set_kd(1, 9, false, &mut e).unwrap();
    assert_eq!(t.blanked(), 1, "a background terminal's KD_TEXT leaves the blank");
    t.set_kd(0, 9, false, &mut e).unwrap();
    assert_eq!(t.blanked(), 0, "the foreground's KD_TEXT unblanks it");
    assert!(!vt::frame(&t).blank);

    t.set_blank(true).unwrap();
    t.request(1, vt::Source::Ioctl, &mut e).unwrap();
    assert_eq!((t.sw.fg, t.blanked()), (1, 0), "a switch unblanks");
    t.set_blank(true).unwrap();
    assert_eq!(t.blanked(), 2);
    t.set_blank(false).unwrap();
    assert_eq!(t.blanked(), 0);
}

/// TIOCLINUX blanking (K71) follows display ownership: the kernel does not
/// draw a graphics-mode foreground, so a blank there is refused (EBUSY) and
/// subcode 15 reports 0, a terminal entering graphics mode loses its blank, and the
/// text mode its owner's exit restores is drawn unblanked.
#[test]
fn k71_blanking_follows_display_ownership() {
    let mut vts = [const { vt::Vt::new() }; vt::VT_COUNT];
    let mut sw = vt::Switching::new();
    let mut t = vt::Terminals { vts: &mut vts, sw: &mut sw };
    let mut e = vt::Effects::default();
    t.set_kd(0, 9, true, &mut e).unwrap();
    assert_eq!(t.set_blank(true), Err(16), "EBUSY");
    assert_eq!(t.blanked(), 0, "a blank over a graphics-mode foreground is reported");
    t.exited(9, &mut e);
    assert_eq!(t.blanked(), 0, "the owner's exit restored a blanked text mode");
    assert!(!vt::frame(&t).blank);

    t.set_blank(true).unwrap();
    assert_eq!(t.blanked(), 1);
    t.set_kd(0, 9, true, &mut e).unwrap();
    assert_eq!(t.blanked(), 0, "a blank outlived the foreground entering graphics mode");
    t.exited(9, &mut e);
    assert_eq!(t.blanked(), 0);
    assert!(!vt::frame(&t).blank, "the restored text mode is drawn blanked");
}
