//! vfork(2): the calling thread sleeps while its child runs on its memory, and
//! goes on once the child has its own (a successful exec) or has ended.

use crate::memory::address_space::AddressSpace;
use crate::task::park::{self, WaitEnd, WaitMode};
use crate::task::waitqueue::WaitQueue;
use alloc::alloc::AllocError;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicBool, Ordering};

/// What one vfork's parent waits on.
pub struct Wait {
    /// The child is off the parent's memory.
    done: AtomicBool,
    queue: WaitQueue,
}

/// The child's hold on its parent's memory, kept in the row of each of its
/// threads: the parent goes on when the last of them execs, ends, or goes away
/// for any other reason. Dropping it is safe under PROCESS_MANAGER.
#[derive(Clone)]
pub struct Hold(Arc<Held>);

struct Held {
    wait: Arc<Wait>,
    /// The child of a vfork child runs on the same memory, and may outlive its
    /// parent there: it holds what its parent holds.
    outer: Option<Hold>,
}

/// A wait and the hold that ends it, with the room the parent needs to sleep:
/// once the child is published, its parent can always wait for it.
pub fn begin() -> Result<(Arc<Wait>, Hold), AllocError> {
    let wait = Arc::try_new(Wait { done: AtomicBool::new(false), queue: WaitQueue::new() })?;
    if !wait.queue.try_reserve_waiters(1) {
        return Err(AllocError);
    }
    let hold = Hold(Arc::try_new(Held { wait: wait.clone(), outer: None })?);
    Ok((wait, hold))
}

impl Hold {
    /// The hold of a child whose parent has `outer`, before it is published.
    pub fn within(mut self, outer: Option<&Hold>) -> Self {
        Arc::get_mut(&mut self.0).expect("a new hold has one owner").outer = outer.cloned();
        self
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.wait.done.store(true, Ordering::Release);
        self.wait.queue.notify_all_deferred();
        // One at a time, not each in the drop of the one before: a chain of
        // vforks may be longer than the kernel stack is deep.
        let mut outer = self.outer.take();
        while let Some(Hold(held)) = outer {
            outer = Arc::into_inner(held).and_then(|mut held| held.outer.take());
        }
    }
}

impl Wait {
    fn done(&self) -> bool {
        self.done.load(Ordering::Acquire)
    }

    /// Sleep until the child is off `space`, this process's memory. Only a kill
    /// ends the wait early, and it ends the caller at its return to user mode.
    pub fn wait(&self, space: Option<&AddressSpace>) {
        while !self.done() {
            match park::wait(&self.queue, || self.done(), None, WaitMode::Killable) {
                Ok(WaitEnd::Killed) | Err(_) => return,
                Ok(_) => {}
            }
        }
        // A thread of the child killed from another CPU may be in user mode
        // there, on this memory, until that CPU switches away.
        let Some(space) = space else {
            return;
        };
        while !park::kill_pending()
            && crate::task::scheduler::with_scheduler(|scheduler| scheduler.ended_thread_runs_on(space)).unwrap_or(false)
        {
            core::hint::spin_loop();
        }
    }
}
