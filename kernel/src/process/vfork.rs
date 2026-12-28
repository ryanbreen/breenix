//! vfork(2): the calling thread sleeps while its child runs on its memory, and
//! goes on once the child has its own (a successful exec) or has ended.

use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::waitqueue::WaitQueue;
use alloc::alloc::AllocError;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU8, Ordering};

const RUNNING: u8 = 0;
const HAS_EXEC: u8 = 1;
const ENDED: u8 = 2;

/// What one vfork's parent waits on.
pub struct Wait {
    child: AtomicU8,
    queue: WaitQueue,
}

/// The child's hold on its parent's memory, kept in its row. Dropping it says
/// that the child ended, so a row that goes away for any reason lets the
/// parent go on.
pub struct Hold(Arc<Wait>);

/// A wait and the hold that ends it, with the room the parent needs to sleep:
/// once the child is published, its parent can always wait for it.
pub fn begin() -> Result<(Arc<Wait>, Hold), AllocError> {
    let wait = Arc::try_new(Wait { child: AtomicU8::new(RUNNING), queue: WaitQueue::new() })?;
    if !wait.queue.try_reserve_waiters(1) {
        return Err(AllocError);
    }
    let hold = Hold(wait.clone());
    Ok((wait, hold))
}

impl Hold {
    /// The child runs a program of its own now. Safe under PROCESS_MANAGER, as
    /// dropping the hold is.
    pub fn exec(self) {
        self.0.child.store(HAS_EXEC, Ordering::Release);
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        let _ = self.0.child.compare_exchange(RUNNING, ENDED, Ordering::AcqRel, Ordering::Acquire);
        self.0.queue.notify_all_deferred();
    }
}

impl Wait {
    fn child(&self) -> u8 {
        self.child.load(Ordering::Acquire)
    }

    /// Sleep until thread `child` is off this process's memory. Only a kill
    /// ends the wait early, and it ends the caller at its return to user mode.
    pub fn wait(&self, child: u64) {
        while self.child() == RUNNING {
            match park::wait(&self.queue, || self.child() != RUNNING, None, WaitMode::Killable) {
                Ok(WaitEnd::Killed) | Err(_) => return,
                Ok(_) => {}
            }
        }
        // A child killed from another CPU may be in user mode there, on the
        // caller's stack, until that CPU switches away.
        while self.child() == ENDED
            && !park::kill_pending()
            && crate::task::scheduler::with_scheduler(|scheduler| scheduler.is_current_on_any_cpu(child))
                .unwrap_or(false)
        {
            core::hint::spin_loop();
        }
    }
}
