//! Work that an interrupt posts and that runs after it.

/// The kinds of work that can be posted.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeferredKind {
    Timer,
    NetRx,
    UsbWake,
    Probe,
}

impl DeferredKind {
    pub fn as_nr(&self) -> u32 {
        todo!()
    }
}

pub type DeferredHandler = fn(DeferredKind);

#[cfg(any(feature = "testing", feature = "boot_tests"))]
pub(crate) static WORKER_PROBE_DISPATCHES: crate::tracing::counter::TraceCounter =
    crate::tracing::counter::TraceCounter::new(
        "WORKER_PROBE_DISPATCHES",
        "Probe callbacks run by a worker thread",
    );

pub(crate) fn current_cpu() -> usize {
    todo!()
}

pub fn set_deferred_handler(kind: DeferredKind, handler: DeferredHandler) {
    todo!()
}

pub fn post_deferred(kind: DeferredKind) {
    todo!()
}

pub fn deferred_pending(kind: DeferredKind) -> bool {
    todo!()
}

pub fn run_deferred() -> bool {
    todo!()
}

pub fn init_deferred_work() {
    todo!()
}

pub fn start_deferred_workers() {
    todo!()
}

pub fn is_initialized() -> bool {
    todo!()
}
