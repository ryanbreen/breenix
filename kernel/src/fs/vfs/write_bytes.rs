//! The bytes of a write (`FileSystem::write_from`): a kernel buffer, or the
//! caller's own pages, held where they are (`memory::user_source`). A backend
//! copies them piece by piece under its own exclusion, so one write stays one
//! write however large it is, and the kernel needs no buffer of its size.

/// Bytes that a backend can copy at any time, also under its spin locks:
/// `copy_to` neither sleeps, nor faults, nor takes a lock.
pub trait WriteSource {
    /// Copy the bytes from `at` on to fill `out`. The caller stays within the
    /// source.
    fn copy_to(&self, at: usize, out: &mut [u8]);
}

#[derive(Clone, Copy)]
enum Place<'a> {
    Kernel(&'a [u8]),
    Source { source: &'a dyn WriteSource, start: usize, len: usize },
}

/// A run of the bytes to write.
#[derive(Clone, Copy)]
pub struct WriteBytes<'a>(Place<'a>);

impl<'a> WriteBytes<'a> {
    /// The first `len` bytes of `source`.
    pub fn new(source: &'a dyn WriteSource, len: usize) -> Self {
        Self(Place::Source { source, start: 0, len })
    }

    pub fn len(&self) -> usize {
        match self.0 {
            Place::Kernel(bytes) => bytes.len(),
            Place::Source { len, .. } => len,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// The bytes themselves, if they lie in one kernel buffer.
    pub fn as_slice(&self) -> Option<&'a [u8]> {
        match self.0 {
            Place::Kernel(bytes) => Some(bytes),
            Place::Source { .. } => None,
        }
    }

    /// The bytes `range` of these.
    pub fn slice(&self, range: core::ops::Range<usize>) -> Self {
        Self(match self.0 {
            Place::Kernel(bytes) => Place::Kernel(&bytes[range]),
            Place::Source { source, start, len } => {
                assert!(range.start <= range.end && range.end <= len, "a range past the bytes of a write");
                Place::Source { source, start: start + range.start, len: range.len() }
            }
        })
    }

    /// Copy the bytes from `at` on to fill `out`.
    pub fn copy_to(&self, at: usize, out: &mut [u8]) {
        match self.0 {
            Place::Kernel(bytes) => out.copy_from_slice(&bytes[at..at + out.len()]),
            Place::Source { source, start, len } => {
                assert!(at <= len && out.len() <= len - at, "a copy past the bytes of a write");
                source.copy_to(start + at, out);
            }
        }
    }
}

impl<'a> From<&'a [u8]> for WriteBytes<'a> {
    fn from(bytes: &'a [u8]) -> Self {
        Self(Place::Kernel(bytes))
    }
}
