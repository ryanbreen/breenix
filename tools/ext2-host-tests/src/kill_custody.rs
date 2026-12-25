// The kernel's kill custody (`task::thread::KillCustody`) for a host thread in
// a syscall. Included in each harness's `task::thread`.
std::thread_local! {
    /// A kill left pending on this thread.
    pub static KILLED: core::cell::Cell<bool> = const { core::cell::Cell::new(false) };
    /// The sections it is in: one, its syscall's.
    static SECTIONS: core::cell::Cell<usize> = const { core::cell::Cell::new(1) };
}

pub struct KillCustody;

impl KillCustody {
    pub fn try_enter() -> Option<Self> {
        SECTIONS.set(SECTIONS.get() + 1);
        Some(Self)
    }
}

impl Drop for KillCustody {
    fn drop(&mut self) {
        SECTIONS.set(SECTIONS.get() - 1);
    }
}

/// Whether the kill ends this thread's wait for its turn on a disk.
pub fn kill_ends_wait() -> bool {
    KILLED.get() && SECTIONS.get() <= 1
}
