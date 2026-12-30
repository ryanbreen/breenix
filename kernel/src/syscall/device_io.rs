//! Character device transfers, shared by read(2), pread(2), pwrite(2) and their
//! vector forms. Do not log here: a line per read would keep a reader of
//! /dev/kmsg permanently ready on debug builds.

use super::handlers::{copy_from_user, regular_read, zeros};
use super::iovec::{scatter, scatter_at};
use super::iovec_range::{vector_prefix, IoVec};
use super::{errno, SyscallResult};
use crate::fs::devfs::{self, DeviceType};
use crate::ipc::fd::{status_flags::O_NONBLOCK, FileDescriptor};
use crate::ipc::{object::{IpcFile, WriteAt}, shmem::{whole, PIECE}};
use crate::ipc::FdKind;

/// The device behind a descriptor that pread(2) or pwrite(2) names. Some devices
/// are only a type; those with state for each open are objects.
pub(super) enum Target<'a> {
    Device(DeviceType),
    Object(&'a dyn IpcFile),
}

impl<'a> Target<'a> {
    pub(super) fn of(entry: &'a FileDescriptor) -> Option<Self> {
        match &entry.kind {
            FdKind::Device(device) => Some(Self::Device(*device)),
            FdKind::Ipc(object) if object.takes_offset() => Some(Self::Object(object.as_ref())),
            _ => None,
        }
    }

    pub(super) fn access(&self, offset: i64, permitted: bool) -> Result<(), u64> {
        match self {
            Self::Device(device) => device.positional_access(offset, permitted).map_err(|e| e as u64),
            Self::Object(_) if offset < 0 => Err(errno::EINVAL as u64),
            Self::Object(_) if !permitted => Err(errno::EBADF as u64),
            Self::Object(_) => Ok(()),
        }
    }

    /// One read of up to `len` bytes, the length of `vectors` together, once
    /// `access` has allowed it. A record or a limit belongs to the call (readv(2)).
    pub(super) fn read(
        &self, entry: &FileDescriptor, offset: u64, vectors: &[IoVec], len: usize,
    ) -> Result<u64, u64> {
        match self {
            Self::Device(device) => read_device(entry, *device, vectors, len),
            Self::Object(object) => {
                let nonblocking = entry.status_flags() & O_NONBLOCK != 0;
                let piece = |part: core::ops::Range<usize>| {
                    object.read_at(part.len(), offset + part.start as u64, nonblocking, &mut |bytes| {
                        if scatter_at(vectors, part.start, bytes) == bytes.len() { Ok(()) } else { Err(errno::EFAULT as u64) }
                    })
                };
                if object.goes_on() { whole(len, PIECE, piece) } else { piece(0..len) }
            }
        }
    }

    /// Write once `access` has allowed it. `gather` copies in as much as the
    /// device takes from one call.
    pub(super) fn write(
        &self,
        entry: &FileDescriptor,
        offset: u64,
        count: usize,
        gather: impl Fn(core::ops::Range<usize>) -> Result<alloc::vec::Vec<u8>, u64>,
    ) -> Result<u64, u64> {
        match self {
            Self::Device(device) => write(*device, &gather(0..count)?),
            Self::Object(object) => {
                if object.goes_on() {
                    return object.write_whole(count, WriteAt::Offset(offset), &mut |part| gather(part));
                }
                let status = entry.status_flags();
                let written = object.write_at(offset, &gather(0..object.write_buffer_size(count))?)?;
                // Of the objects here, only a disk has anything to flush.
                match object.as_any().downcast_ref::<devfs::disk_file::DiskFile>() {
                    Some(disk) => super::synced::flushed(status, written, |_| disk.sync()),
                    None => Ok(written),
                }
            }
        }
    }

    pub(super) fn pread(&self, entry: &FileDescriptor, offset: i64, buf: u64, count: u64) -> Result<u64, u64> {
        self.access(offset, entry.readable())?;
        if count == 0 { return Ok(0); }
        self.read(entry, offset as u64, &[IoVec { iov_base: buf, iov_len: count }], count as usize)
    }

    pub(super) fn pwrite(&self, entry: &FileDescriptor, offset: i64, buf: u64, count: u64) -> Result<u64, u64> {
        self.access(offset, entry.writable())?;
        if count == 0 { return Ok(0); }
        self.write(entry, offset as u64, count as usize, |part| copy_from_user(buf + part.start as u64, part.len()))
    }
}

/// Read from a device that is not a terminal, from a descriptor snapshot: no
/// lock is held while the device waits or the user's memory faults.
pub(super) fn read(entry: &FileDescriptor, device: DeviceType, buf: u64, count: u64) -> Result<u64, u64> {
    read_device(entry, device, &[IoVec { iov_base: buf, iov_len: count }], count as usize)
}

fn read_device(entry: &FileDescriptor, device: DeviceType, vectors: &[IoVec], len: usize) -> Result<u64, u64> {
    if let Some(limit) = device.random_limit(len as u64) {
        return read_random(device, vectors, limit as usize);
    }
    match device {
        DeviceType::Null => return Ok(0),
        DeviceType::Kmsg => return read_kmsg(entry, vectors, len),
        DeviceType::Rtc => return read_rtc(entry, vectors, len),
        _ => {}
    }
    let mut bytes = zeros(len)?;
    let n = devfs::device_read(device, &mut bytes).map_err(|error| (-error) as u64)?;
    deliver(vectors, &bytes[..n])
}

/// Put `bytes` in the caller's buffers. A short copy is EFAULT, so a record is not cut.
pub(super) fn deliver(vectors: &[IoVec], bytes: &[u8]) -> Result<u64, u64> {
    match scatter(vectors, bytes)? {
        copied if copied == bytes.len() as u64 => Ok(copied),
        _ => Err(errno::EFAULT as u64),
    }
}

/// `limit` random bytes, written to each buffer in turn.
fn read_random(device: DeviceType, vectors: &[IoVec], limit: usize) -> Result<u64, u64> {
    let mut total = 0;
    for (address, span) in vector_prefix(vectors, limit) {
        match super::random::read_device(address, span.len() as u64, device == DeviceType::Random) {
            SyscallResult::Ok(n) => {
                total += n;
                if n < span.len() as u64 { break; }
            }
            SyscallResult::Err(error) if total == 0 => return Err(error),
            SyscallResult::Err(_) => break,
        }
    }
    Ok(total)
}

fn read_kmsg(entry: &FileDescriptor, vectors: &[IoVec], len: usize) -> Result<u64, u64> {
    use devfs::kmsg;
    let thread = crate::task::scheduler::current_thread_id().ok_or(errno::ESRCH as u64)?;
    let nonblocking = entry.status_flags() & O_NONBLOCK != 0;
    // Poll's wait, which a signal ends: a record published wakes it.
    let mut wait = watching(thread, entry)?;
    // A single record fits in the existing read staging budget.
    let mut bytes = zeros(len.min(regular_read::CHUNK))?;
    let description = entry.open_description();
    let cursor = &description.stream_cursor;
    let n = kmsg::read_with_status(cursor, &mut bytes, nonblocking, || {
        wait.park(u64::MAX, || kmsg::ready(cursor))
    })?;
    deliver(vectors, &bytes[..n])
}

/// Poll's wait for `entry` to have something to read.
fn watching(thread: u64, entry: &FileDescriptor) -> Result<super::multiplex::WaitSet, u64> {
    crate::memory::oom::with_memory(|| {
        let mut wait = super::multiplex::WaitSet::new(thread);
        wait.watch(entry, crate::ipc::poll::events::POLLIN, None)?;
        Ok(wait)
    })
}

/// rtc(4): the interrupts since the last read, as an unsigned long or, for a
/// shorter buffer, an unsigned int. With RTC_UIE_ON and the alarm both off there is
/// none to wait for.
fn read_rtc(entry: &FileDescriptor, vectors: &[IoVec], len: usize) -> Result<u64, u64> {
    use crate::time::rtc_tick;
    let description = entry.open_description();
    let (seconds, alarms) = (&description.stream_cursor, &description.alarms_told);
    if len < 4 {
        return Err(errno::EINVAL as u64);
    }
    let thread = crate::task::scheduler::current_thread_id().ok_or(errno::ESRCH as u64)?;
    // The clock interrupts nothing, so wait as poll does, with a look at it at times.
    let mut wait = watching(thread, entry)?;
    let nonblocking = entry.status_flags() & O_NONBLOCK != 0;
    let interrupts = rtc_tick::read(seconds, alarms, nonblocking, || {
        wait.park(u64::MAX, || rtc_tick::ready(seconds, alarms))
    })?;
    deliver(vectors, &interrupts.to_le_bytes()[..if len < 8 { 4 } else { 8 }])
}

/// Write to a device that is not a terminal.
pub(super) fn write(device: DeviceType, bytes: &[u8]) -> Result<u64, u64> {
    devfs::device_write(device, bytes).map(|n| n as u64).map_err(|error| error as u64)
}
