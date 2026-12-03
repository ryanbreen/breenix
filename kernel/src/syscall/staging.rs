//! Fallible packing and reserved appends for syscall staging buffers.

use alloc::{collections::TryReserveError, vec::Vec};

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

const DIRENT64_HEADER_SIZE: usize = 19;
const SMALL_REPLY_CAPACITY: usize = 256;
const DIRECTORY_REPLY_PAGE: usize = 4096;

pub(super) fn dirent64_len(name_len: usize) -> usize {
    (DIRENT64_HEADER_SIZE + name_len + 1 + 7) & !7
}

/// Append one native-endian dirent64 record, including a NUL-terminated
/// name and alignment padding. The caller has checked that the record fits.
pub(super) fn append_dirent64(
    records: &mut Vec<u8>,
    ino: u64,
    next: i64,
    d_type: u8,
    name: &[u8],
    reply_limit: usize,
) -> Result<(), TryReserveError> {
    let reclen = dirent64_len(name.len());
    let len = records.len();
    let capacity = records.capacity();
    if reclen > capacity - len {
        // Keep short replies small. Once this reply outgrows the small
        // buffer, a bounded reservation can avoid several more grows.
        let preferred = reply_limit.min(DIRECTORY_REPLY_PAGE);
        let reserved = capacity >= SMALL_REPLY_CAPACITY
            && capacity < preferred / 2
            && reclen <= preferred - len
            && records.try_reserve_exact(preferred - len).is_ok();
        if !reserved {
            records.try_reserve(reclen)?;
        }
    }
    append_bytes(records, &ino.to_ne_bytes());
    append_bytes(records, &next.to_ne_bytes());
    append_bytes(records, &(reclen as u16).to_ne_bytes());
    push_reserved(records, d_type);
    append_bytes(records, name);
    zero_extend(records, reclen - DIRENT64_HEADER_SIZE - name.len());
    Ok(())
}
