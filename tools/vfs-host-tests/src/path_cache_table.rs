//! The path cache's table in a host check. Each test, which is a thread, has its own,
//! and the threads that it starts use that of the cache they were given. In the kernel's one
//! table, the tests that ran at once took each other's ways and dropped each other's
//! fills, so that now and then one that expects a hit failed.
use super::{ClosedSlots, Sets, NO_CLOSED};

#[derive(Clone, Copy)]
pub(super) struct Table(&'static (Sets, ClosedSlots));

impl PartialEq for Table {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::eq(self.0, other.0)
    }
}

impl Eq for Table {}

impl Table {
    pub(super) fn initialized() -> Self {
        std::thread_local! {
            static OWN: Table = Table(alloc::boxed::Box::leak(alloc::boxed::Box::new((Sets::new(), NO_CLOSED))));
        }
        OWN.with(|own| *own)
    }

    pub(super) fn current() -> Self {
        Self::initialized()
    }

    pub(super) fn sets(self) -> Option<&'static Sets> {
        Some(&self.0.0)
    }

    pub(super) fn closed(self) -> &'static ClosedSlots {
        &self.0.1
    }
}
