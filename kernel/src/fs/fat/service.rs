//! The thread that brings changes to the disk, frees removed files that were
//! closed, and does what mappings may not do where they are dropped
//! (`Fat::service`). It starts with the first FAT filesystem.
use super::Fat;
use crate::fs::errno::Errno;
use alloc::sync::Arc;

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
    use crate::sync::SleepLock;
    use crate::syscall::errno::ENOMEM;
    use crate::task::{
        park::{self, WaitMode},
        waitqueue::WaitQueue,
    };
    use alloc::{sync::Weak, vec::Vec};
    use core::sync::atomic::{AtomicBool, Ordering};

    static PENDING: AtomicBool = AtomicBool::new(false);
    static WORK: WaitQueue = WaitQueue::new();
    static MOUNTED: spin::Once<SleepLock<Vec<Mounted>>> = spin::Once::new();

    struct Mounted {
        fs: Weak<Fat>,
        /// After an unmount that left files open: the last of these may close
        /// where the device must not be given back.
        kept: Option<Arc<Fat>>,
    }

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
        static START: spin::Once<bool> = spin::Once::new();
        if !*START.call_once(|| crate::task::kthread::kthread_run(serve, "vfat").is_ok()) {
            return Err(Errno(ENOMEM));
        }
        let mut mounted = MOUNTED.call_once(|| SleepLock::new(Vec::new())).lock();
        mounted.retain(|mounted| mounted.fs.strong_count() != 0);
        mounted.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        mounted.push(Mounted { fs: Arc::downgrade(fs), kept: None });
        Ok(())
    }

    /// Give no more passes to a filesystem that was unmounted. A pass that runs
    /// ends first, so that the last to hold the device is its caller, unless a
    /// file is still open.
    pub fn forget(fs: &Fat) {
        let Some(mounted) = MOUNTED.get() else { return };
        let mut mounted = mounted.lock();
        let Some(at) = mounted.iter().position(|other| core::ptr::eq(other.fs.as_ptr(), fs)) else { return };
        if fs.is_held() {
            mounted[at].kept = mounted[at].fs.upgrade();
        } else {
            mounted.swap_remove(at);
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
            loop {
                // Held through the pass, which `forget` waits for.
                let Some(mut mounted) = MOUNTED.get().map(SleepLock::lock) else { break };
                let Some(entry) = mounted.get(at) else { break };
                if entry.kept.as_ref().is_some_and(|fs| !fs.is_held()) {
                    mounted.swap_remove(at);
                    continue;
                }
                at += 1;
                if let Some(fs) = entry.fs.upgrade() {
                    if fs.service() != Ok(false) {
                        PENDING.store(true, Ordering::Release);
                    }
                }
            }
        }
    }
}
