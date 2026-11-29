//! Append to syscall staging that has already reserved its full write.

use alloc::vec::Vec;

/// Append without invoking the global OOM handler. The caller has reserved
/// capacity on the same owned buffer, before starting the operation.
pub(super) fn push_reserved<T>(buffer: &mut Vec<T>, value: T) {
    let length = buffer.len();
    buffer.spare_capacity_mut()[0].write(value);
    // SAFETY: the first spare element is initialized, and indexing checked
    // the capacity before it was written.
    unsafe { buffer.set_len(length + 1) };
}

/// Copy bytes into a buffer after the caller has reserved their space.
pub(super) fn append_bytes(buffer: &mut Vec<u8>, bytes: &[u8]) {
    let length = buffer.len();
    let spare = &mut buffer.spare_capacity_mut()[..bytes.len()];
    // SAFETY: the bounded spare slice is writable and disjoint from bytes,
    // which cannot borrow the mutably borrowed buffer.
    unsafe {
        core::ptr::copy_nonoverlapping(bytes.as_ptr(), spare.as_mut_ptr().cast(), bytes.len());
        buffer.set_len(length + bytes.len());
    }
}

pub(super) fn zero_extend(buffer: &mut Vec<u8>, additional: usize) {
    let length = buffer.len();
    let spare = &mut buffer.spare_capacity_mut()[..additional];
    // SAFETY: the spare slice covers all bytes initialized by the write.
    unsafe {
        spare.as_mut_ptr().write_bytes(0, additional);
        buffer.set_len(length + additional);
    }
}
