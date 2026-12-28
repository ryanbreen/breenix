//! The caller's bytes for a write to a file: copied for a small request, and
//! held where they are for a large one, so that no request needs a kernel
//! buffer of its size (#3044).

use super::errno::ENOMEM;
use super::iovec_range::{vector_range, IoVec};
use super::userptr::read_user_bytes;
use crate::fs::vfs::WriteBytes;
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
    fn bytes(&self) -> WriteBytes<'_> {
        match self {
            Self::Copied(bytes) => bytes.as_slice().into(),
            Self::Held(pages) => WriteBytes::new(pages, pages.len()),
        }
    }
}

/// The bytes `range` of the request `vectors`. With `allow_prefix`, a buffer
/// that cannot be read ends the bytes before it, if there are any.
pub(super) fn take(vectors: &[IoVec], range: Range<usize>, allow_prefix: bool) -> Result<UserBytes, u64> {
    let space = if range.len() > COPIED { crate::memory::address_space::current() } else { None };
    let Some(space) = space else {
        return gather(vectors, range, allow_prefix).map(UserBytes::Copied);
    };
    let mut pages = HeldPages::new(vectors.len())?;
    for (address, span) in vector_range(vectors, range) {
        match pages.hold(&space, address, span.len()) {
            Ok(()) => {}
            Err(_) if allow_prefix && pages.len() != 0 => break,
            Err(error) => return Err(error),
        }
    }
    Ok(UserBytes::Held(pages))
}

/// `take` into a kernel buffer, whatever the size.
pub(super) fn gather(vectors: &[IoVec], range: Range<usize>, allow_prefix: bool) -> Result<Vec<u8>, u64> {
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

/// Write a request of `length` bytes: `store` the bytes that `take` gives. One
/// call of `store` is one write to the filesystem, and gets all of a request
/// but one that is too large to hold at once (`most_held`). The second argument
/// of `store` says whether its bytes are the first. As write(2) reports a
/// transfer that an error cuts short, the bytes before it count.
pub(super) fn write(
    length: usize,
    mut take: impl FnMut(Range<usize>) -> Result<UserBytes, u64>,
    mut store: impl FnMut(WriteBytes<'_>, bool) -> Result<u64, u64>,
) -> Result<u64, u64> {
    let mut done = 0;
    loop {
        let wanted = if length <= COPIED { length } else { (length - done).min(most_held()) };
        let stored = take(done..done + wanted)
            .and_then(|taken| store(taken.bytes(), done == 0));
        match stored {
            Ok(stored) => done += stored as usize,
            Err(error) if done == 0 => return Err(error),
            Err(_) => return Ok(done as u64),
        }
        if done == length || stored != Ok(wanted as u64) {
            return Ok(done as u64);
        }
    }
}
