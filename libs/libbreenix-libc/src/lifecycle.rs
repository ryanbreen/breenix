//! ELF gABI §8.6 initialization and termination order, and the Itanium C++
//! ABI's DSO object destruction API (currently §3.3.6).
//!
//! The runners take their arrays, lists and final actions from the caller.
//! They do not depend on the linker, allocator, or pthread runtime.

use core::cell::UnsafeCell;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, Ordering};

pub(crate) type ArrayEntry = unsafe extern "C" fn();

pub(crate) unsafe fn run_main<T>(
    preinit: &[ArrayEntry],
    init: &[ArrayEntry],
    main: impl FnOnce() -> T,
) -> T {
    for &entry in preinit.iter().chain(init) {
        // SAFETY: the caller supplies callable entries from the two arrays.
        unsafe { entry() };
    }
    main()
}

pub(crate) unsafe fn run_exit<'a>(
    next: impl FnMut() -> Option<Handler>,
    fini: impl FnOnce() -> &'a [ArrayEntry],
    flush: impl FnOnce(),
) {
    // SAFETY: the caller supplies registered callbacks and their arguments.
    unsafe { run_handlers(next) };
    for &entry in fini().iter().rev() {
        // SAFETY: the caller supplies callable entries from the fini array.
        unsafe { entry() };
    }
    flush();
}

/// Which thread ends the process. Another one that calls exit or quick_exit
/// meanwhile waits until the process is gone. The same one, from a handler,
/// goes on with the handlers that are left, and its status counts. Debian 13
/// does both.
pub(crate) struct Ending {
    /// A thread ID, or 0.
    thread: AtomicU32,
    /// Whether the fini array has begun. An exit out of it does not run the
    /// rest, as on Debian 13, and must not run it again.
    arrays: AtomicBool,
}

impl Ending {
    pub(crate) const fn new() -> Self {
        Self { thread: AtomicU32::new(0), arrays: AtomicBool::new(false) }
    }

    /// Return once `thread` is the one that ends the process. `wait` sleeps
    /// while the word that it gets still has the value that it gets.
    pub(crate) fn begin(&self, thread: u32, wait: impl Fn(&AtomicU32, u32)) {
        while let Err(other) =
            self.thread.compare_exchange(0, thread, Ordering::Acquire, Ordering::Acquire)
        {
            if other == thread {
                return;
            }
            wait(&self.thread, other);
        }
    }

    /// True for the first caller only.
    pub(crate) fn take_arrays(&self) -> bool {
        !self.arrays.swap(true, Ordering::AcqRel)
    }

    /// In the child of a fork by thread `parent`, which is thread `child` now.
    /// When another thread was ending the process, no thread is in the child.
    pub(crate) fn after_fork(&self, parent: u32, child: u32) {
        let mine = parent != 0 && self.thread.load(Ordering::Relaxed) == parent;
        self.thread.store(if mine { child } else { 0 }, Ordering::Release);
    }
}

pub(crate) unsafe fn run_thread_exit(
    next: impl FnMut() -> Option<Handler>,
    key_destructors: impl FnOnce(),
) {
    // SAFETY: the caller supplies the exiting thread's registered callbacks.
    unsafe { run_handlers(next) };
    key_destructors();
}

pub(crate) unsafe fn run_handlers(mut next: impl FnMut() -> Option<Handler>) {
    // Pull each entry separately so a callback can change the remaining list.
    while let Some(handler) = next() {
        match handler {
            Handler::C(function) => function(),
            Handler::Cxa {
                function, argument, ..
            } => {
                // SAFETY: the callback and its argument were registered together.
                unsafe { function(argument) };
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Handler {
    C(extern "C" fn()),
    Cxa {
        function: unsafe extern "C" fn(*mut u8),
        argument: *mut u8,
        dso: *mut u8,
    },
}

impl Handler {
    fn matches(self, handle: *mut u8) -> bool {
        handle.is_null() || matches!(self, Self::Cxa { dso, .. } if dso == handle)
    }
}

pub(crate) struct HandlerNode {
    handler: Handler,
    next: AtomicPtr<HandlerNode>,
}

impl HandlerNode {
    pub(crate) const fn new(handler: Handler) -> Self {
        Self {
            handler,
            next: AtomicPtr::new(null_mut()),
        }
    }

    pub(crate) fn handler(&self) -> Handler {
        self.handler
    }
}

/// Owns each node from insertion until it is unlinked. The caller provides and
/// reclaims storage so the same list can run with either guest or host allocation.
pub(crate) struct HandlerList {
    head: AtomicPtr<HandlerNode>,
}

impl HandlerList {
    pub(crate) const fn new() -> Self {
        Self {
            head: AtomicPtr::new(null_mut()),
        }
    }

    pub(crate) fn push(&mut self, node: &'static mut HandlerNode) {
        node.next
            .store(self.head.load(Ordering::Relaxed), Ordering::Relaxed);
        self.head.store(node, Ordering::Release);
    }

    /// Unlink the newest matching registration before giving it to the caller.
    /// A single pointer store publishes the unlink, so a fork sees a complete chain.
    pub(crate) fn take(&mut self, dso: *mut u8) -> Option<&'static mut HandlerNode> {
        let mut link = &self.head;
        loop {
            let node = link.load(Ordering::Acquire);
            // SAFETY: the list owns each non-null node reachable from its head.
            let entry = unsafe { node.as_ref() }?;
            if entry.handler.matches(dso) {
                link.store(entry.next.load(Ordering::Relaxed), Ordering::Release);
                // SAFETY: the node is unlinked and the list had exclusive ownership.
                return Some(unsafe { &mut *node });
            }
            link = &entry.next;
        }
    }
}

pub(crate) struct ProcessHandlers {
    busy: AtomicBool,
    list: UnsafeCell<HandlerList>,
}

// The process lock serializes list access. User callbacks run outside the lock.
unsafe impl Sync for ProcessHandlers {}

impl ProcessHandlers {
    pub(crate) const fn new() -> Self {
        Self {
            busy: AtomicBool::new(false),
            list: UnsafeCell::new(HandlerList::new()),
        }
    }

    pub(crate) fn push(&self, node: &'static mut HandlerNode) {
        self.with_list(|list| list.push(node));
    }

    pub(crate) fn take(&self, dso: *mut u8) -> Option<&'static mut HandlerNode> {
        self.with_list(|list| list.take(dso))
    }

    fn with_list<T>(&self, op: impl FnOnce(&mut HandlerList) -> T) -> T {
        while self.busy.swap(true, Ordering::Acquire) {
            core::hint::spin_loop();
        }
        // SAFETY: the acquired lock gives exclusive access to the list.
        let result = op(unsafe { &mut *self.list.get() });
        // SAFETY: this operation acquired the lock above.
        unsafe { self.unlock() };
        result
    }

    /// The caller holds the lock, or is the only thread in a freshly forked
    /// child with an inherited copy of the list.
    pub(crate) unsafe fn unlock(&self) {
        self.busy.store(false, Ordering::Release);
    }
}
