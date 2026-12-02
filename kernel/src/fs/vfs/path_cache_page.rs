//! One directly mapped frame owned by a cache set. Reclaim can return it
//! without the kernel heap or a virtual mapping teardown.

use crate::memory::frame_allocator::{allocate_frame_leased, return_lease, FrameLease};
use core::{
    ops::{Deref, DerefMut},
    ptr::NonNull,
};

pub(super) struct Page<T> {
    value: NonNull<T>,
    lease: FrameLease,
}

// The page has unique custody of its value and can move between CPUs.
unsafe impl<T: Send> Send for Page<T> {}

impl<T> Page<T> {
    pub(super) fn try_new(value: T) -> Result<Self, ()> {
        const {
            assert!(size_of::<T>() <= 4096 && align_of::<T>() <= 4096);
        }
        let lease = allocate_frame_leased().ok_or(())?;
        let addr = crate::memory::physical_memory_offset().as_u64()
            + lease.frame().start_address().as_u64();
        // SAFETY: the lease owns this aligned, directly mapped frame.
        let ptr = unsafe { NonNull::new_unchecked(addr as *mut T) };
        unsafe { ptr.as_ptr().write(value) };
        Ok(Self { value: ptr, lease })
    }
}

impl<T> Deref for Page<T> {
    type Target = T;

    fn deref(&self) -> &T {
        // SAFETY: the frame retains the initialized value until Drop.
        unsafe { self.value.as_ref() }
    }
}

impl<T> DerefMut for Page<T> {
    fn deref_mut(&mut self) -> &mut T {
        // SAFETY: this owner holds the only mutable reference.
        unsafe { self.value.as_mut() }
    }
}

impl<T> Drop for Page<T> {
    fn drop(&mut self) {
        // SAFETY: the page owns this live value, which must be dropped
        // before its frame returns to the allocator.
        unsafe { self.value.as_ptr().drop_in_place() };
        return_lease(self.lease);
    }
}
