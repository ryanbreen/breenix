//! The caller's bytes for a write to a file: copied for a small request, and
//! held where they are for a large one, so that no request needs a kernel
//! buffer of its size (#3044). One call is one write to the filesystem.

use super::errno::ENOMEM;
use super::iovec_range::{vector_range, IoVec};
use super::userptr::read_user_bytes;
use crate::fs::vfs::{VNode, WriteBytes};
use crate::memory::address_space::AddressSpace;
use crate::memory::oom::with_memory;
use crate::memory::user_source::{most_held, HeldPages};
use alloc::vec::Vec;
use core::ops::Range;

/// The largest request that is copied.
pub(super) const COPIED: usize = super::handlers::regular_read::CHUNK;

pub(super) enum UserBytes {
    Copied(Vec<u8>),
    Held(HeldPages),
}

impl UserBytes {
    pub(super) fn bytes(&self) -> WriteBytes<'_> {
        match self {
            Self::Copied(bytes) => bytes.as_slice().into(),
            Self::Held(pages) => WriteBytes::new(pages, pages.len()),
        }
    }
}

/// The first `length` bytes of the request `vectors`, for a write to `file`. Of
/// a request that is too large to hold at once (`most_held`) it is the first
/// part, whose count write(2) then returns: in several writes, another process's
/// could come between. With `allow_prefix`, a buffer that cannot be read ends
/// the bytes before it, if there are any.
///
/// It waits for memory, with none of the pages held.
pub(super) fn take(file: &VNode, vectors: &[IoVec], length: usize, allow_prefix: bool) -> Result<UserBytes, u64> {
    let space = if length > COPIED { crate::memory::address_space::current() } else { None };
    let Some(space) = space else {
        return gather(vectors, 0..length, allow_prefix).map(UserBytes::Copied);
    };
    with_memory(|| hold(&space, file, vectors, length, allow_prefix))
}

fn hold(
    space: &AddressSpace, file: &VNode, vectors: &[IoVec], length: usize, allow_prefix: bool,
) -> Result<UserBytes, u64> {
    let mut pages = HeldPages::new(vectors.len())?;
    for (address, span) in vector_range(vectors, 0..length.min(most_held())) {
        match pages.hold(space, file, address, span.len()) {
            Ok(()) => {}
            Err(_) if allow_prefix && pages.len() != 0 => break,
            Err(error) => return Err(error),
        }
    }
    Ok(UserBytes::Held(pages))
}

/// `take` into a kernel buffer, whatever the size.
pub(super) fn gather(vectors: &[IoVec], range: Range<usize>, allow_prefix: bool) -> Result<Vec<u8>, u64> {
    with_memory(|| gather_once(vectors, range.clone(), allow_prefix))
}

fn gather_once(vectors: &[IoVec], range: Range<usize>, allow_prefix: bool) -> Result<Vec<u8>, u64> {
    let mut data = Vec::new();
    if !allow_prefix {
        data.try_reserve_exact(range.len()).map_err(|_| ENOMEM as u64)?;
    }
    for (addr, span) in vector_range(vectors, range) {
        data.try_reserve(span.len()).map_err(|_| ENOMEM as u64)?;
        super::staging::zero_extend(&mut data, span.len());
        let start = span.start;
        let output = &mut data[span];
        if let Err(error) = read_user_bytes(output.as_mut_ptr(), addr, output.len()) {
            if allow_prefix && start != 0 {
                data.truncate(start);
                break;
            }
            return Err(error);
        }
    }
    Ok(data)
}
