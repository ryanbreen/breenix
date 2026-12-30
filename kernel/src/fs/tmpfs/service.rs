//! The thread that does what a closing handle or a mapping may not do where
//! it is dropped (`Tmpfs::service`). It starts with the first tmpfs.
use super::Tmpfs;
use crate::fs::errno::Errno;
use alloc::sync::Arc;

#[cfg(test)]
pub(super) fn request() {}

#[cfg(test)]
pub(super) fn register(_: &Arc<Tmpfs>) -> Result<(), Errno> {
    Ok(())
}

#[cfg(not(test))]
pub(super) use kernel::{register, request};

#[cfg(not(test))]
mod kernel {
    use super::*;
    use crate::sync::SleepLock;
    use crate::syscall::errno::ENOMEM;
    use crate::task::{
        first_use::FirstUse,
        kthread::{service, KthreadHandle},
        park::{self, WaitMode},
        waitqueue::WaitQueue,
    };
    use alloc::{sync::Weak, vec::Vec};
    use core::sync::atomic::{AtomicBool, Ordering};

    static PENDING: AtomicBool = AtomicBool::new(false);
    static WORK: WaitQueue = WaitQueue::new();
    static MOUNTED: spin::Once<SleepLock<Vec<Weak<Tmpfs>>>> = spin::Once::new();

    /// How long a pass that ran out of memory waits before the next.
    const RETRY_NS: u64 = 100_000_000;

    /// Ask for a pass. A handle can be dropped under the process manager's
    /// lock, so the wake goes through the deferred path.
    pub fn request() {
        PENDING.store(true, Ordering::Release);
        WORK.notify_all_deferred();
    }

    pub fn register(fs: &Arc<Tmpfs>) -> Result<(), Errno> {
        static THREAD: FirstUse<KthreadHandle> = FirstUse::new();
        THREAD.start(|| service(serve, "tmpfs")).map_err(|_| Errno(ENOMEM))?;
        let mut mounted = MOUNTED.call_once(|| SleepLock::new(Vec::new())).lock();
        mounted.retain(|fs| fs.strong_count() != 0);
        mounted.try_reserve(1).map_err(|_| Errno(ENOMEM))?;
        mounted.push(Arc::downgrade(fs));
        Ok(())
    }

    /// The filesystem at `at`, held for its pass only.
    fn mounted(at: usize) -> Option<Option<Arc<Tmpfs>>> {
        MOUNTED.get()?.lock().get(at).map(Weak::upgrade)
    }

    fn serve() {
        loop {
            let _ = park::wait(&WORK, || PENDING.load(Ordering::Acquire), None, WaitMode::Uninterruptible);
            PENDING.store(false, Ordering::Release);
            let mut retry = false;
            let mut at = 0;
            while let Some(fs) = mounted(at) {
                at += 1;
                let Some(fs) = fs else { continue };
                match fs.service() {
                    Ok(false) => {}
                    Ok(true) => PENDING.store(true, Ordering::Release),
                    Err(_) => retry = true,
                }
            }
            if retry {
                let (seconds, nanos) = crate::time::get_monotonic_time_ns();
                let now = (seconds as u64).saturating_mul(1_000_000_000).saturating_add(nanos as u64);
                let _ = park::wait(&WORK, || false, Some(now.saturating_add(RETRY_NS)), WaitMode::Uninterruptible);
                PENDING.store(true, Ordering::Release);
            }
        }
    }
}
