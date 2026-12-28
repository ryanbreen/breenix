// The kernel's `task::park` for host threads: which of them move pages to swap
// and back.

std::thread_local! {
    static PAGING: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}

/// The kernel's guard for a thread that moves pages to swap and back.
pub struct Paging;

impl Paging {
    pub fn new() -> Self {
        PAGING.set(PAGING.get() + 1);
        Self
    }
}

impl Drop for Paging {
    fn drop(&mut self) {
        PAGING.set(PAGING.get() - 1);
    }
}

pub fn paging() -> bool {
    PAGING.get() != 0
}
