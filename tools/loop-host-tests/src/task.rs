//! The kernel's kill custody (`task::thread::KillCustody`) for host threads: a
//! word for each thread, which a test claims as a SIGKILL's sender does.

pub mod park {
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
}

pub mod thread {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const CLAIMED: usize = 1 << 63;

    std::thread_local! {
        static WORD: Arc<AtomicUsize> = Arc::default();
    }

    pub struct KillCustody(Arc<AtomicUsize>);

    impl KillCustody {
        pub fn try_enter() -> Option<Self> {
            let word = custody_word();
            let open = |count: usize| (count & CLAIMED == 0).then_some(count + 1);
            word.fetch_update(Ordering::SeqCst, Ordering::SeqCst, open).ok()?;
            Some(Self(word))
        }
    }

    impl Drop for KillCustody {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    /// The calling thread's.
    pub fn custody_word() -> Arc<AtomicUsize> {
        WORD.with(Arc::clone)
    }

    /// Whether a kill takes the thread where it is. It waits for a thread that
    /// is inside a section.
    pub fn claim_for_kill(word: &AtomicUsize) -> bool {
        word.compare_exchange(0, CLAIMED, Ordering::SeqCst, Ordering::SeqCst).is_ok()
    }
}
