static SOURCE: std::sync::Mutex<Context> = std::sync::Mutex::new(Context {
    event: Event {
        serial: 0,
        time_ns: 0,
        device: 0,
        kind: 0,
        code: 0,
        value: 0,
        flags: 0,
    },
    derived: 0,
    accounted: false,
});
struct Context {
    event: Event,
    derived: u32,
    accounted: bool,
}
// Published only after the kernel accepts a source's WM_HANDLED disposition.
static HANDLED: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
pub(super) fn handled_serial() -> u64 {
    HANDLED.load(std::sync::atomic::Ordering::Relaxed)
}
fn dispose(serial: u64, derived: u32, window: u64, disposition: u32, reason: u32) {
    if serial == 0 {
        return;
    }
    let d = core_input::Disposition {
        serial,
        window,
        disposition,
        reason,
        derived,
        reserved: 0,
    };
    match READER.get().expect("input reader").dispose(&d) {
        Ok(()) => {
            if derived == 0 && disposition == outcome::WM_HANDLED {
                HANDLED.fetch_max(serial, std::sync::atomic::Ordering::Relaxed);
            }
        }
        // Pressure recovery can terminate a source row before bwm drains it.
        Err(libbreenix::error::Error::Os(libbreenix::errno::Errno::EALREADY)) => {}
        Err(e) => eprintln!("[bwm] input disposition {}: {}", serial, e),
    }
}

pub(super) fn begin(event: Event) {
    *SOURCE.lock().unwrap() = Context {
        event,
        derived: 0,
        accounted: false,
    };
}
pub(super) fn reject(why: u32) {
    let mut context = SOURCE.lock().unwrap();
    dispose(context.event.serial, 0, 0, outcome::REJECTED, why);
    context.accounted = true;
}
pub(super) fn finish() {
    let mut context = SOURCE.lock().unwrap();
    if !context.accounted {
        dispose(
            context.event.serial,
            0,
            0,
            outcome::WM_HANDLED,
            reason::NONE,
        );
    }
    context.event = Event::default();
}

/// Account for a device repeat before ordinary delivery, preserving the UI deadline.
pub(super) fn suppress_device_repeat(
    event: Event, timing: &mut super::timing::Timing, focus: impl FnOnce() -> Option<u64>,
) -> bool {
    if event.kind == kind::KEY && event.value == 2
        && !timing.key(event, focus(), false, libbreenix::ui_clock::now_ns())
    {
        finish();
        return true;
    }
    false
}
