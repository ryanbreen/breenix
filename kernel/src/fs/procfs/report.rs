//! The text of `/proc/breenix/frames` and `/proc/breenix/kmem`, the reports
//! a suite's memory readings take (#3714). The kmem host tests compile this
//! file as it is (tools/kmem-host-tests span_vmap).
//!
//! A report takes no block from the heap it measures, before, during or
//! after its walk. Its room is reserved once, at boot (`Reports::reserve_room`),
//! so it is in the baseline of every reading: per report, `SLOTS` slots, each
//! a text buffer and a scratch area its parts copy their rows into. An open
//! claims a free slot, which is the report's lock: the render writes into the
//! slot's room alone. The descriptors of that open share the slot
//! (`Content::Report`), read it in bounded chunks, and free it when the last
//! of them is closed. An open that finds every slot it may claim held is
//! EBUSY; a slot is held from an open to the close of its last descriptor. claim-lint:ok: tools/kmem-host-tests/tests/span_vmap.rs a_report_read_after_a_reading_release_leaves_the_allocator_as_it_was.
//! The last slot of each report is root's: an unprivileged open claims only
//! the others, so descriptors an unprivileged process keeps open cannot refuse
//! root's readings (the suites' memory records). claim-lint:ok: tools/kmem-host-tests/tests/span_vmap.rs descriptors_an_unprivileged_process_holds_leave_root_a_report_slot.

use alloc::sync::Arc;
use alloc::vec::Vec;
use core::fmt::{self, Write};
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering};

const ENOMEM: i32 = -12;
const EBUSY: i32 = -16;
const EOVERFLOW: i32 = -75;

/// Slots per report: concurrent opens of one report, before EBUSY. The last
/// is claimed only by a privileged open.
pub const SLOTS: usize = 3;
/// A frames slot's text and scratch bytes. The frames text was under 64 KiB
/// on both targets (breengel windows/capture-across-destroy reads it into a
/// 64 KiB buffer); the scratch holds the census's per-site counts and the
/// other parts' rows (`Scratch::take_up_to` caps those).
pub const FRAMES_TEXT: usize = 128 << 10;
pub const FRAMES_SCRATCH: usize = 96 << 10;
/// A kmem slot's text but its per-CPU arenas' rows: about 130 lines of at
/// most 96 bytes. `Reports::reserve_room` adds room for the arenas' rows, whose
/// count the firmware's CPU count sets.
pub const KMEM_TEXT: usize = 32 << 10;

/// The most bytes one read copies at a time.
pub const READ_CHUNK: usize = 4096;

/// A report a procfs open renders.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Report {
    Frames,
    Kmem,
}

impl Report {
    fn index(self) -> usize {
        match self {
            Report::Frames => 0,
            Report::Kmem => 1,
        }
    }

}

/// Why a report was not rendered.
#[derive(Debug)]
pub enum Fail {
    /// The text did not fit its slot.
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
pub enum Content {
    Bytes(Arc<Vec<u8>>),
    /// A report's slot, held until the last descriptor is closed.
    Report(Held),
}

impl Content {
    pub fn bytes(bytes: Vec<u8>) -> Result<Self, i32> {
        Arc::try_new(bytes).map(Content::Bytes).map_err(|_| ENOMEM)
    }

    pub fn as_slice(&self) -> &[u8] {
        match self {
            Content::Bytes(bytes) => bytes.as_slice(),
            Content::Report(held) => held.text(),
        }
    }

    pub fn len(&self) -> usize {
        self.as_slice().len()
    }

    /// Copy the bytes from `position` with `copy`, at most `count` of them,
    /// `READ_CHUNK` at a time: the bytes copied, or the first error.
    pub fn read_with<E>(&self, position: usize, count: usize, mut copy: impl FnMut(usize, &[u8]) -> Result<(), E>) -> Result<usize, E> {
        let bytes = self.as_slice();
        let end = bytes.len().min(position.saturating_add(count));
        let mut at = position.min(end);
        while at < end {
            let chunk = (end - at).min(READ_CHUNK);
            copy(at - position, &bytes[at..at + chunk])?;
            at += chunk;
        }
        Ok(end.saturating_sub(position))
    }
}

/// One slot: its state (`FREE`, `RENDERING`, or the descriptors holding it),
/// its text's length, and its room.
struct Slot {
    state: AtomicU32,
    len: AtomicUsize,
    text: AtomicPtr<u8>,
    scratch: AtomicPtr<u8>,
}

const FREE: u32 = 0;
const RENDERING: u32 = u32::MAX;

impl Slot {
    const fn new() -> Slot {
        Slot {
            state: AtomicU32::new(FREE),
            len: AtomicUsize::new(0),
            text: AtomicPtr::new(core::ptr::null_mut()),
            scratch: AtomicPtr::new(core::ptr::null_mut()),
        }
    }
}

/// A descriptor's hold on a rendered slot.
pub struct Held {
    slot: &'static Slot,
}

impl Held {
    fn text(&self) -> &[u8] {
        let len = self.slot.len.load(Ordering::Acquire);
        // SAFETY: the slot's text was rendered before this hold was made and
        // is not written again until the last hold is dropped.
        unsafe { core::slice::from_raw_parts(self.slot.text.load(Ordering::Acquire), len) }
    }
}

impl Clone for Held {
    fn clone(&self) -> Held {
        self.slot.state.fetch_add(1, Ordering::AcqRel);
        Held { slot: self.slot }
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        self.slot.state.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Room a report's parts copy their rows into while it renders: a slot's
/// scratch, handed out front to back and reset for each render. It is
/// `MaybeUninit` bytes, as a render leaves unwritten rows and row padding in
/// it that the next render's room starts from.
pub struct Scratch<'a> {
    rest: &'a mut [MaybeUninit<u8>],
}

impl<'a> Scratch<'a> {
    pub fn empty() -> Scratch<'a> {
        Scratch { rest: &mut [] }
    }

    /// Scratch over `room`.
    pub fn new(room: &'a mut [MaybeUninit<u8>]) -> Scratch<'a> {
        Scratch { rest: room }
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

    /// Room for up to `n` rows of `T`, as many as fit.
    pub fn rows<T: Copy>(&mut self, n: usize) -> Rows<'a, T> {
        Rows { slots: self.take_up_to(n, MaybeUninit::uninit()), len: 0 }
    }
}

/// Rows a report's part copies out under its own lock and writes after it.
pub struct Rows<'a, T: Copy> {
    slots: &'a mut [MaybeUninit<T>],
    len: usize,
}

impl<T: Copy> Rows<'_, T> {
    /// Add `row`; false when the room is full.
    pub fn push(&mut self, row: T) -> bool {
        let Some(slot) = self.slots.get_mut(self.len) else { return false };
        slot.write(row);
        self.len += 1;
        true
    }

    pub fn is_full(&self) -> bool {
        self.len == self.slots.len()
    }

    pub fn as_mut_slice(&mut self) -> &mut [T] {
        // SAFETY: the first `len` slots were written by `push`.
        unsafe { core::slice::from_raw_parts_mut(self.slots.as_mut_ptr() as *mut T, self.len) }
    }

    pub fn as_slice(&self) -> &[T] {
        // SAFETY: as `as_mut_slice`.
        unsafe { core::slice::from_raw_parts(self.slots.as_ptr() as *const T, self.len) }
    }
}

/// A slot's text buffer: a write past its end is a `fmt::Error`.
struct Fixed<'a> {
    buf: &'a mut [u8],
    len: usize,
}

impl Write for Fixed<'_> {
    fn write_str(&mut self, part: &str) -> fmt::Result {
        let end = self.len.checked_add(part.len()).filter(|&end| end <= self.buf.len()).ok_or(fmt::Error)?;
        self.buf[self.len..end].copy_from_slice(part.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// The reports' slots.
pub struct Reports {
    slots: [[Slot; SLOTS]; 2],
    /// A kmem slot's text bytes, set by `reserve_room`.
    kmem_text: AtomicUsize,
}

impl Reports {
    pub const fn new() -> Reports {
        Reports { slots: [const { [const { Slot::new() }; SLOTS] }; 2], kmem_text: AtomicUsize::new(0) }
    }

    /// A report's text and scratch bytes per slot.
    fn room(&self, report: Report) -> (usize, usize) {
        match report {
            Report::Frames => (FRAMES_TEXT, FRAMES_SCRATCH),
            Report::Kmem => (self.kmem_text.load(Ordering::Acquire), 0),
        }
    }

    /// Reserve the room of each slot, once, at boot, as one block that is not
    /// freed, with `kmem_text` bytes for each kmem slot's text: false when it
    /// cannot be had, and the reports then fail with ENOMEM.
    pub fn reserve_room(&self, kmem_text: usize) -> bool {
        self.kmem_text.store(kmem_text, Ordering::Release);
        let total: usize = [Report::Frames, Report::Kmem].iter().map(|&report| {
            let (text, scratch) = self.room(report);
            (text + scratch) * SLOTS
        }).sum();
        let mut room: Vec<u8> = Vec::new();
        if room.try_reserve_exact(total).is_err() {
            return false;
        }
        room.resize(total, 0);
        let mut rest: &'static mut [u8] = room.leak();
        for report in [Report::Frames, Report::Kmem] {
            let (text, scratch) = self.room(report);
            for slot in &self.slots[report.index()] {
                let (taken, left) = rest.split_at_mut(text);
                slot.text.store(taken.as_mut_ptr(), Ordering::Release);
                let (taken, left) = left.split_at_mut(scratch);
                slot.scratch.store(taken.as_mut_ptr(), Ordering::Release);
                rest = left;
            }
        }
        true
    }

    /// Render `report` into a free slot with `render`, which writes its text
    /// and may take rows from the scratch: the open's hold on the slot. An
    /// open that is not `privileged` may not claim the last slot.
    pub fn open(
        &'static self,
        report: Report,
        privileged: bool,
        render: impl FnOnce(&mut dyn Write, &mut Scratch<'_>) -> Result<(), Fail>,
    ) -> Result<Content, i32> {
        let (text, scratch) = self.room(report);
        let slots = &self.slots[report.index()];
        if slots[0].text.load(Ordering::Acquire).is_null() {
            return Err(ENOMEM);
        }
        let claimable = if privileged { &slots[..] } else { &slots[..SLOTS - 1] };
        let slot = claimable
            .iter()
            .find(|slot| slot.state.compare_exchange(FREE, RENDERING, Ordering::AcqRel, Ordering::Relaxed).is_ok())
            .ok_or(EBUSY)?;
        // SAFETY: `RENDERING` gives this open the slot's room alone until it
        // stores the descriptors' count; `reserve_room` made it `text + scratch`
        // bytes that `reserve_room` does not free.
        let (buf, room) = unsafe {
            (
                core::slice::from_raw_parts_mut(slot.text.load(Ordering::Acquire), text),
                core::slice::from_raw_parts_mut(slot.scratch.load(Ordering::Acquire).cast::<MaybeUninit<u8>>(), scratch),
            )
        };
        let mut out = Fixed { buf, len: 0 };
        let rendered = render(&mut out, &mut Scratch::new(room));
        match rendered {
            Ok(()) => {
                slot.len.store(out.len, Ordering::Release);
                slot.state.store(1, Ordering::Release);
                Ok(Content::Report(Held { slot }))
            }
            Err(fail) => {
                slot.state.store(FREE, Ordering::Release);
                Err(match fail {
                    Fail::Text => EOVERFLOW,
                    Fail::Errno(errno) => errno,
                })
            }
        }
    }
}
