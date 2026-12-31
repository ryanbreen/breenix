//! The thread that brings changes to the disk, frees removed files that were
//! closed, and does what mappings may not do where they are dropped
//! (`Fat::service`). It starts with the first FAT filesystem.
use super::Fat;
use crate::fs::errno::Errno;
use crate::sync::SleepLock;
use crate::syscall::errno::ENOMEM;
use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicBool, Ordering};

struct Mounted {
    fs: Weak<Fat>,
    /// After an unmount that left files open: the last of these may close
    /// where the device must not be given back.
    kept: Option<Arc<Fat>>,
    /// A pass of it runs.
    busy: Arc<AtomicBool>,
}

/// The filesystems that get passes. The lock is held to look at the list, never
/// through a pass: one that waits for its disk stops no other.
pub struct Rounds(SleepLock<Vec<Mounted>>);

impl Rounds {
    pub fn new() -> Self {
        Self(SleepLock::new(Vec::new()))
    }

    pub fn register(&self, fs: &Arc<Fat>) -> Result<(), Errno> {
        let busy = Arc::try_new(AtomicBool::new(false)).map_err(|_| Errno(ENOMEM))?;
        let mut mounted = self.0.lock();
        mounted.retain(|mounted| mounted.fs.strong_count() != 0);
        mounted.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        mounted.push(Mounted { fs: Arc::downgrade(fs), kept: None, busy });
        Ok(())
    }

    /// Give no more passes to a filesystem that was unmounted, unless a file of
    /// it is still open. If a pass of it runs, `wait` waits for its end, so that
    /// the last to hold the device is the caller.
    pub fn forget(&self, fs: &Fat, wait: impl FnOnce(&AtomicBool)) {
        let held = fs.is_held();
        let busy = {
            let mut mounted = self.0.lock();
            let Some(at) = mounted.iter().position(|other| core::ptr::eq(other.fs.as_ptr(), fs)) else { return };
            if held {
                mounted[at].kept = mounted[at].fs.upgrade();
                return;
            }
            mounted.swap_remove(at).busy
        };
        wait(&busy);
    }

    /// The pass of filesystem number `at`: None behind the last, and otherwise
    /// whether another round is needed. One is when the list changed, as another
    /// filesystem may have come to a number that had its pass.
    pub fn pass(&self, at: usize) -> Option<bool> {
        let (fs, kept, busy) = {
            let mounted = self.0.lock();
            let entry = mounted.get(at)?;
            let Some(fs) = entry.fs.upgrade() else { return Some(false) };
            entry.busy.store(true, Ordering::Release);
            (fs, entry.kept.is_some(), entry.busy.clone())
        };
        let more = fs.service() != Ok(false);
        let last = if kept && !fs.is_held() {
            let mut mounted = self.0.lock();
            let at = mounted.iter().position(|other| core::ptr::eq(other.fs.as_ptr(), &*fs));
            at.map(|at| mounted.swap_remove(at))
        } else {
            None
        };
        drop(fs);
        busy.store(false, Ordering::Release);
        Some(more || last.is_some())
    }
}

#[cfg(test)]
pub(super) fn request() {}

#[cfg(test)]
pub(super) fn register(_: &Arc<Fat>) -> Result<(), Errno> {
    Ok(())
}

#[cfg(test)]
pub(super) fn forget(_: &Fat) {}

#[cfg(not(test))]
pub(super) use kernel::{forget, register, request};

#[cfg(not(test))]
mod kernel {
    use super::*;
    use crate::task::{
        first_use::FirstUse,
        kthread::{service, KthreadHandle},
        park::{self, WaitMode},
        waitqueue::WaitQueue,
    };

    static PENDING: AtomicBool = AtomicBool::new(false);
    static WORK: WaitQueue = WaitQueue::new();
    /// A pass ended.
    static DONE: WaitQueue = WaitQueue::new();
    static ROUNDS: spin::Once<Rounds> = spin::Once::new();

    /// What a request waits for others that it is done with: this long can a
    /// change be only in memory.
    const DELAY_NS: u64 = 1_000_000_000;

    /// Ask for a pass. A handle can be dropped under the process manager's
    /// lock, so the wake goes through the deferred path.
    pub fn request() {
        if !PENDING.swap(true, Ordering::AcqRel) {
            WORK.notify_all_deferred();
        }
    }

    pub fn register(fs: &Arc<Fat>) -> Result<(), Errno> {
        static THREAD: FirstUse<KthreadHandle> = FirstUse::new();
        THREAD.start(|| service(serve, "vfat")).map_err(|_| Errno(ENOMEM))?;
        ROUNDS.call_once(Rounds::new).register(fs)?;
        request();
        Ok(())
    }

    pub fn forget(fs: &Fat) {
        if let Some(rounds) = ROUNDS.get() {
            rounds.forget(fs, |busy| {
                let _ = park::wait(&DONE, || !busy.load(Ordering::Acquire), None, WaitMode::Uninterruptible);
            });
            request();
        }
    }

    fn serve() {
        loop {
            let _ = park::wait(&WORK, || PENDING.load(Ordering::Acquire), None, WaitMode::Uninterruptible);
            let (seconds, nanos) = crate::time::get_monotonic_time_ns();
            let now = (seconds as u64).saturating_mul(1_000_000_000).saturating_add(nanos as u64);
            let _ = park::wait(&WORK, || false, Some(now.saturating_add(DELAY_NS)), WaitMode::Uninterruptible);
            PENDING.store(false, Ordering::Release);
            let mut at = 0;
            while let Some(more) = ROUNDS.get().and_then(|rounds| rounds.pass(at)) {
                DONE.notify_all();
                if more {
                    PENDING.store(true, Ordering::Release);
                }
                at += 1;
            }
        }
    }
}
