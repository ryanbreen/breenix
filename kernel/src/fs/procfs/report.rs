//! The text of `/proc/breenix/frames` and `/proc/breenix/kmem`, the reports
//! a suite's memory readings take (#3714). The kmem host tests compile this
//! file as it is (tools/kmem-host-tests span_vmap).

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::{self, Write};

const ENOMEM: i32 = -12;

/// A report a procfs open renders.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Report {
    Frames,
    Kmem,
}

/// Why a report was not rendered.
#[derive(Debug)]
pub enum Fail {
    /// The text did not fit.
    Text,
    /// A part of the report failed with this negative errno.
    Errno(i32),
}

impl From<fmt::Error> for Fail {
    fn from(_: fmt::Error) -> Self {
        Fail::Text
    }
}

/// What an open procfs file reads, shared by the descriptors that copy it.
#[derive(Clone)]
pub struct Content(Arc<Vec<u8>>);

impl Content {
    pub fn bytes(bytes: Vec<u8>) -> Result<Self, i32> {
        Arc::try_new(bytes).map(Content).map_err(|_| ENOMEM)
    }

    pub fn as_slice(&self) -> &[u8] {
        self.0.as_slice()
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }
}

/// Room a report's parts copy their rows into while it renders.
pub struct Scratch<'a> {
    rest: &'a mut [u8],
}

impl<'a> Scratch<'a> {
    pub fn empty() -> Scratch<'a> {
        Scratch { rest: &mut [] }
    }

    /// `n` values of `T`, each `fill`, when they fit.
    pub fn take<T: Copy>(&mut self, n: usize, fill: T) -> Option<&'a mut [T]> {
        let rest = core::mem::take(&mut self.rest);
        let skip = rest.as_ptr().align_offset(core::mem::align_of::<T>());
        let bytes = n.checked_mul(core::mem::size_of::<T>())?;
        if skip > rest.len() || bytes > rest.len() - skip {
            self.rest = rest;
            return None;
        }
        let (_, aligned) = rest.split_at_mut(skip);
        let (taken, left) = aligned.split_at_mut(bytes);
        self.rest = left;
        let values = taken.as_mut_ptr() as *mut T;
        for i in 0..n {
            // SAFETY: `taken` holds `n` aligned values of `T`, borrowed for 'a
            // and no longer reachable through `self.rest`.
            unsafe { values.add(i).write(fill) };
        }
        // SAFETY: as above; each value is initialised.
        Some(unsafe { core::slice::from_raw_parts_mut(values, n) })
    }

    /// As many values of `T`, each `fill`, as fit, up to `n`.
    pub fn take_up_to<T: Copy>(&mut self, n: usize, fill: T) -> &'a mut [T] {
        let size = core::mem::size_of::<T>().max(1);
        let skip = self.rest.as_ptr().align_offset(core::mem::align_of::<T>()).min(self.rest.len());
        let room = (self.rest.len() - skip) / size;
        self.take(n.min(room), fill).unwrap_or_default()
    }
}

/// The reports' text as a procfs open renders it.
pub struct Reports {}

impl Reports {
    pub const fn new() -> Reports {
        Reports {}
    }

    /// Reserve the reports' room, once, at boot.
    pub fn reserve(&self) -> bool {
        true
    }

    /// Render `report` with `render`, which writes its text.
    pub fn open(
        &self,
        report: Report,
        render: impl FnOnce(&mut dyn Write, &mut Scratch<'_>) -> Result<(), Fail>,
    ) -> Result<Content, i32> {
        let _ = report;
        let mut text = String::new();
        let mut scratch = Scratch::empty();
        render(&mut Growing(&mut text), &mut scratch).map_err(|fail| match fail {
            Fail::Text => ENOMEM,
            Fail::Errno(errno) => errno,
        })?;
        Content::bytes(text.into_bytes())
    }
}

/// Text grown only by fallible reservations: a refused one is a `fmt::Error`.
struct Growing<'a>(&'a mut String);

impl Write for Growing<'_> {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        self.0.try_reserve(part.len()).map_err(|_| fmt::Error)?;
        self.0.push_str(part);
        Ok(())
    }
}
