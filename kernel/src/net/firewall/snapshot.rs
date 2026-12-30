//! A value that many read without a lock, and one replaces.
//!
//! A reader counts itself in on its own processor, and only then looks where the
//! value is. A writer puts the next value in place first, and gives up the old
//! one when it has seen every count at zero. New readers count on another one of
//! two counts from then on, so a busy machine does not keep the writer waiting.
//!
//! A reader that has read which count to use, and has not counted yet, may use
//! the wrong one of the two. So the writer waits for both, one after the other:
//! whoever counts after it has looked sees the new value, because all of this is
//! in one order (SeqCst).

use alloc::sync::Arc;
use core::ptr;
use core::sync::atomic::{AtomicPtr, AtomicUsize, Ordering::SeqCst};

/// The readers of one processor, away from another's.
#[repr(align(64))]
struct Readers([AtomicUsize; 2]);

pub struct Snapshot<T, const PROCESSORS: usize> {
    /// From `Arc::into_raw`, or null.
    value: AtomicPtr<T>,
    phase: AtomicUsize,
    readers: [Readers; PROCESSORS],
}

// SAFETY: it holds an `Arc<T>`, which readers on any processor use by reference
// and the writer drops, so both of what `Arc<T>` asks of `T` are asked here.
unsafe impl<T: Send + Sync, const P: usize> Send for Snapshot<T, P> {}
// SAFETY: as above.
unsafe impl<T: Send + Sync, const P: usize> Sync for Snapshot<T, P> {}

impl<T, const PROCESSORS: usize> Snapshot<T, PROCESSORS> {
    pub const fn new() -> Self {
        Self {
            value: AtomicPtr::new(ptr::null_mut()),
            phase: AtomicUsize::new(0),
            readers: [const { Readers([const { AtomicUsize::new(0) }; 2]) }; PROCESSORS],
        }
    }

    /// Run `f` with the value, if there is one, on `processor`. It must not wait
    /// for a writer. Any processor's number does, and its own is the fastest.
    pub fn read<R>(&self, processor: usize, f: impl FnOnce(&T) -> R) -> Option<R> {
        /// Counts out, also when `f` does not return.
        struct Counted<'a>(&'a AtomicUsize);
        impl Drop for Counted<'_> {
            fn drop(&mut self) {
                self.0.fetch_sub(1, SeqCst);
            }
        }
        let count = &self.readers[processor % PROCESSORS].0[self.phase.load(SeqCst)];
        count.fetch_add(1, SeqCst);
        let _counted = Counted(count);
        // SAFETY: the pointer is null or from `Arc::into_raw`, and `replace`
        // gives up that `Arc` only after it has seen this count at zero since it
        // took the pointer away.
        unsafe { self.value.load(SeqCst).as_ref() }.map(f)
    }

    /// Put `next` in the value's place, and return the old value once nobody
    /// reads it. `pause` runs between two looks. The caller sees to it that there
    /// is one writer at a time, and that none is itself a reader.
    pub fn replace(&self, next: Option<Arc<T>>, pause: &dyn Fn()) -> Option<Arc<T>> {
        let next = next.map_or(ptr::null_mut(), |next| Arc::into_raw(next).cast_mut());
        let old = self.value.swap(next, SeqCst);
        for _ in 0..2 {
            let phase = self.phase.fetch_xor(1, SeqCst);
            for readers in &self.readers {
                while readers.0[phase].load(SeqCst) != 0 {
                    pause();
                }
            }
        }
        // SAFETY: it is from `Arc::into_raw` in an earlier call, the swap took it
        // out for good, and every reader that could have loaded it is done.
        (!old.is_null()).then(|| unsafe { Arc::from_raw(old) })
    }
}

impl<T, const PROCESSORS: usize> Drop for Snapshot<T, PROCESSORS> {
    fn drop(&mut self) {
        drop(self.replace(None, &|| ()));
    }
}
