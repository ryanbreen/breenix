//! Vectored I/O, including explicit-offset transfers on regular files.

use super::errno;
use super::handlers;
use super::iovec_range::{positioned_offset, snapshot_vectors, vector_range, IoVec, UIO_MAXIOV};
use super::user_bytes::{self, gather};
use super::userptr::{copy_from_user, write_user_prefix};
use super::SyscallResult;
use crate::fs::notify::{rules::{IN_ACCESS, IN_MODIFY}, transferred};
use alloc::vec::Vec;
use crate::fs::devfs::{disk_file::DiskFile, DeviceType};
use crate::fs::ufs::file::UfsFile;
use crate::ipc::fd::{status_flags::{O_APPEND, O_NONBLOCK}, FileDescriptor, RegularFile};
use crate::ipc::fd_flags::{O_DSYNC, O_SYNC};
use crate::ipc::object::{IpcFile, WriteAt};
use crate::ipc::FdKind;
use crate::memory::oom::with_memory;

/// The flags of preadv2(2).
const RWF_HIPRI: u32 = 1;
const RWF_DSYNC: u32 = 2;
const RWF_SYNC: u32 = 4;
const RWF_NOWAIT: u32 = 8;
const RWF_APPEND: u32 = 0x10;
const RWF_NOAPPEND: u32 = 0x20;

/// writev(fd, iov, iovcnt) - Write data from multiple buffers
///
/// Writes data described by the array of iovec structures to the file descriptor.
/// Returns total bytes written or negative errno on error.
pub fn sys_writev(fd: u64, iov_ptr: u64, iovcnt: u64) -> SyscallResult {
    let iovcnt = u64::from(iovcnt as u32);
    if iovcnt == 0 {
        return transfer_result(handlers::validate_fd_for_degenerate_transfer(fd as i32, true).map(|()| 0));
    }
    // Snapshot the vector metadata once so the atomicity decision and copies
    // describe the same request even if another userspace thread edits it.
    let (vectors, length) = match user_vectors(iov_ptr, iovcnt) {
        Ok((vectors, length)) => (vectors, length as u64),
        Err(error) => return SyscallResult::Err(error),
    };
    if length == 0 {
        return transfer_result(handlers::validate_fd_for_degenerate_transfer(fd as i32, true).map(|()| 0));
    }
    match super::metadata::io_entry(fd as i32) {
        Ok(entry) => transferred(&entry, write_vectors(fd, Some(&entry), vectors, length), IN_MODIFY),
        Err(error) if error != errno::ESRCH as u64 => SyscallResult::Err(error),
        Err(_) => write_vectors(fd, None, vectors, length),
    }
}

/// Write the `length` bytes of `vectors` to the open file `entry`, which `fd` named when
/// the call began; without one, to the console of a thread that has no process.
fn write_vectors(fd: u64, entry: Option<&FileDescriptor>, vectors: Vec<IoVec>, length: u64) -> SyscallResult {
    if let Some(entry) = entry {
        if let FdKind::RegularFile(file) = &entry.kind {
            return transfer_result(write_file_vectors(entry, file, &vectors, length as usize));
        }
        if let Some(disk) = open_disk(entry) {
            return transfer_result(write_disk_vectors(entry, disk, &vectors, length as usize));
        }
        if let FdKind::Ipc(object) = &entry.kind {
            if let Some(file) = object.as_any().downcast_ref::<UfsFile>() {
                return transfer_result(write_served_vectors(entry, file, &vectors, length as usize));
            }
            if object.goes_on() {
                return transfer_result(write_memory_vectors(entry, object.as_ref(), &vectors, length as usize));
            }
            if object.as_any().is::<crate::net::tunnel::File>() || object.as_any().is::<crate::drivers::hidraw::File>() {
                return transfer_result(write_packet_vectors(entry, object.as_ref(), &vectors, length as usize));
            }
        }
    }
    if length > 0 && length <= crate::ipc::pipe::PIPE_BUF as u64 {
        // Hold only an owned endpoint snapshot across user copies and waiting.
        let endpoint = entry.and_then(|entry| {
            match &entry.kind {
                crate::ipc::FdKind::PipeWrite(buffer)
                | crate::ipc::FdKind::FifoWrite(_, buffer, _)
                | crate::ipc::FdKind::FifoReadWrite(_, buffer, _) => Some((
                    buffer.clone(),
                    entry.status_flags() & crate::ipc::fd::status_flags::O_NONBLOCK != 0,
                    match &entry.kind {
                        crate::ipc::FdKind::FifoWrite(_, _, fifo) | crate::ipc::FdKind::FifoReadWrite(_, _, fifo) => Some(fifo.clone()),
                        _ => None,
                    },
                )),
                _ => None,
            }
        });
        if let Some((buffer, nonblocking, fifo)) = endpoint {
            // Gather before taking the pipe lock. One adapter call preserves
            // aggregate PIPE_BUF atomicity without faulting on userspace under
            // the buffer lock or retaining a lock across a prepared wait.
            let mut gathered = match handlers::room(length as usize) {
                Ok(room) => room,
                Err(error) => return SyscallResult::Err(error),
            };
            for vector in &vectors {
                for offset in 0..vector.iov_len {
                    let Some(address) = vector.iov_base.checked_add(offset) else {
                        return SyscallResult::Err(errno::EFAULT as u64);
                    };
                    match copy_from_user(address as *const u8) {
                        Ok(byte) => super::staging::push_reserved(&mut gathered, byte),
                        Err(error) => return SyscallResult::Err(error),
                    }
                }
            }
            let result = super::blocking_io::write_pipe(&buffer, &gathered, gathered.len(), nonblocking);
            if matches!(result, SyscallResult::Ok(n) if n > 0) { if let Some(fifo) = fifo { super::fs::touch_fifo(&fifo, false); } }
            return result;
        }
    }

    let mut total: u64 = 0;
    for iov in &vectors {
        if iov.iov_len == 0 {
            continue;
        }

        match handlers::write_vector(entry, fd, iov.iov_base, iov.iov_len, total == 0) {
            SyscallResult::Ok(n) => {
                total += n;
                // Short write: stop early (like Linux)
                if n < iov.iov_len {
                    break;
                }
            }
            SyscallResult::Err(e) => {
                // If we've already written some data, return partial count
                if total > 0 {
                    break;
                }
                return SyscallResult::Err(e);
            }
        }
    }
    SyscallResult::Ok(total)
}

pub(super) fn user_vectors(ptr: u64, count: u64) -> Result<(Vec<IoVec>, usize), u64> {
    with_memory(|| snapshot_vectors(ptr, count, |addr| copy_from_user(addr as *const IoVec)))
}

pub(super) fn scatter(vectors: &[IoVec], data: &[u8]) -> Result<u64, u64> {
    match scatter_at(vectors, 0, data) {
        0 if !data.is_empty() => Err(errno::EFAULT as u64),
        copied => Ok(copied as u64),
    }
}

/// Copy `data` to the place `at` of the buffers: how much of it they took.
pub(super) fn scatter_at(vectors: &[IoVec], at: usize, data: &[u8]) -> usize {
    for (addr, span) in vector_range(vectors, at..at + data.len()) {
        let bytes = &data[span.clone()];
        let copied = write_user_prefix(addr, bytes.as_ptr(), bytes.len());
        if copied < bytes.len() {
            return span.start + copied;
        }
    }
    data.len()
}

/// Read the file at `position` into the buffers, as one read of it. What the
/// buffers took before one that cannot be written counts. It waits for memory while
/// nothing was read.
fn read_into_vectors(
    fs: &dyn crate::fs::vfs::FileSystem,
    node: &crate::fs::vfs::VNode,
    position: u64,
    vectors: &[IoVec],
    len: usize,
    atime: bool,
) -> Result<u64, u64> {
    with_memory(|| read_into_vectors_once(fs, node, position, vectors, len, atime))
}

fn read_into_vectors_once(
    fs: &dyn crate::fs::vfs::FileSystem,
    node: &crate::fs::vfs::VNode,
    position: u64,
    vectors: &[IoVec],
    len: usize,
    atime: bool,
) -> Result<u64, u64> {
    use super::handlers::regular_read::{self, Failure};
    let size = fs.getattr(node.ino).map_err(u64::from)?.size;
    let len = (len as u64).min(size.saturating_sub(position)) as usize;
    regular_read::read_whole(
        position,
        len,
        crate::memory::user_source::most_held(),
        |_, _, _| None,
        |offset, pieces| fs.read_pieces(node, offset, pieces, atime),
        |at, bytes| scatter_at(vectors, at, bytes),
    )
    .map(|read| read as u64)
    .map_err(Failure::errno)
}

fn write_file_vectors(
    entry: &FileDescriptor,
    file: &RegularFile,
    vectors: &[IoVec],
    len: usize,
) -> Result<u64, u64> {
    if !entry.writable() {
        return Err(errno::EBADF as u64);
    }
    let cred = crate::fs::permissions::Credentials::current(false)?;
    let limit = super::resource::current_fsize();
    // The complete-vector prefix is written if a later user buffer faults.
    handlers::write_user_file(
        file,
        &entry.open_description(),
        cred.clears_set_id(),
        limit,
        vectors,
        len,
        true,
    )
}

fn read_file_vectors(
    entry: &FileDescriptor,
    file: &RegularFile,
    ptr: u64,
    count: u64,
) -> Result<u64, u64> {
    let (vectors, len) = user_vectors(ptr, count)?;
    if len == 0 {
        return Ok(0);
    }
    if !entry.readable() {
        return Err(errno::EBADF as u64);
    }
    // Keep the cursor through scatter so a fault commits only the bytes
    // delivered to this request.
    let mut position = file.position.enter()?;
    let atime = entry.updates_atime();
    let (fs, node) = (file.open.fs.as_ref(), &file.open.node);
    let len = super::direct_io::begin_read(entry.status_flags(), fs, node, *position, len as u64)? as usize;
    let copied = read_into_vectors(fs, node, *position, &vectors, len, atime)?;
    *position += copied;
    Ok(copied)
}

fn open_disk(entry: &FileDescriptor) -> Option<&DiskFile> {
    match &entry.kind {
        FdKind::Ipc(object) => object.as_any().downcast_ref(),
        _ => None,
    }
}

fn write_disk_vectors(entry: &FileDescriptor, disk: &DiskFile, vectors: &[IoVec], len: usize) -> Result<u64, u64> {
    if !entry.writable() {
        return Err(errno::EBADF as u64);
    }
    disk.write_synced(&gather(vectors, 0..disk.write_buffer_size(len), false)?, entry.status_flags())
}

/// One packet of all the buffers to a tunnel device.
fn write_packet_vectors(entry: &FileDescriptor, object: &dyn IpcFile, vectors: &[IoVec], len: usize) -> Result<u64, u64> {
    if !entry.writable() {
        return Err(errno::EBADF as u64);
    }
    let nonblocking = entry.status_flags() & O_NONBLOCK != 0;
    object.write_with_status(&gather(vectors, 0..object.write_buffer_size(len), false)?, false, nonblocking)
}

/// One write of all the buffers to a file that a process serves. A buffer that
/// cannot be read ends the bytes before it.
fn write_served_vectors(entry: &FileDescriptor, file: &UfsFile, vectors: &[IoVec], len: usize) -> Result<u64, u64> {
    if !entry.writable() {
        return Err(errno::EBADF as u64);
    }
    file.write_call(len, entry.status_flags(), &mut |part| gather(vectors, part, true))
}

fn read_disk_vectors(entry: &FileDescriptor, disk: &DiskFile, ptr: u64, count: u64) -> Result<u64, u64> {
    let (vectors, len) = user_vectors(ptr, count)?;
    if !entry.readable() {
        return Err(errno::EBADF as u64);
    }
    disk.read_vectors(len, &mut |bytes| super::device_io::deliver(&vectors, bytes).map(|_| ()))
}

/// One record of `device` for the whole call (readv(2)): the buffers after the first
/// would each wait for a record of their own.
fn read_record_vectors(entry: &FileDescriptor, device: DeviceType, ptr: u64, count: u64) -> Result<u64, u64> {
    let (vectors, len) = user_vectors(ptr, count)?;
    if !entry.readable() {
        return Err(errno::EBADF as u64);
    }
    if len == 0 {
        return Ok(0);
    }
    super::device_io::Target::Device(device).read(entry, 0, &vectors, len)
}

/// The records of a timer, a counter, or a set of signals, over all of the buffers.
fn read_ipc_records(entry: &FileDescriptor, object: &dyn IpcFile, ptr: u64, count: u64) -> Result<u64, u64> {
    let (vectors, len) = user_vectors(ptr, count)?;
    if !entry.readable() {
        return Err(errno::EBADF as u64);
    }
    if len == 0 {
        return Ok(0);
    }
    let mut done = 0;
    object.read_records(len, entry.status_flags() & O_NONBLOCK != 0, &mut |bytes| {
        let copied = scatter_at(&vectors, done, bytes);
        done += copied;
        if copied == bytes.len() { Ok(()) } else { Err(errno::EFAULT as u64) }
    })
}

pub fn sys_preadv(fd: i32, ptr: u64, count: i32, offset: i64) -> SyscallResult {
    transfer_at(fd, ptr, count, offset, false)
}

pub fn sys_pwritev(fd: i32, ptr: u64, count: i32, offset: i64) -> SyscallResult {
    transfer_at(fd, ptr, count, offset, true)
}

/// preadv2(2), and with `write` pwritev2(2), whose flags hold for this one call. An
/// `offset` of -1 is the file's position.
pub fn sys_transfer2(fd: i32, ptr: u64, count: u32, offset: i64, flags: u32, write: bool) -> SyscallResult {
    transfer_result(super::metadata::io_entry(fd).and_then(|entry| transfer2(&entry, ptr, count, offset, flags, write)))
}

/// `sys_transfer2` for the open file `entry`, whatever its number stands for by now.
pub(super) fn transfer2(
    entry: &FileDescriptor, ptr: u64, count: u32, offset: i64, flags: u32, write: bool,
) -> Result<u64, u64> {
    let result = transfer_flagged(entry, ptr, count, offset, flags, write);
    transferred(entry, transfer_result(result), if write { IN_MODIFY } else { IN_ACCESS });
    result
}

fn transfer_flagged(
    entry: &FileDescriptor, ptr: u64, count: u32, offset: i64, flags: u32, write: bool,
) -> Result<u64, u64> {
    if offset < -1 {
        return Err(errno::EINVAL as u64);
    }
    if count == 0 {
        return handlers::allows_empty_transfer(entry, write).map(|()| 0);
    }
    let known = RWF_HIPRI | RWF_DSYNC | RWF_SYNC | RWF_NOWAIT | RWF_APPEND | RWF_NOAPPEND;
    let file = open_file(entry);
    // A file does not say whether its bytes are in memory, so none is read without a wait.
    if flags & !known != 0 || flags & RWF_NOWAIT != 0 && file {
        return Err(errno::EOPNOTSUPP as u64);
    }
    if flags & (RWF_APPEND | RWF_NOAPPEND) == RWF_APPEND | RWF_NOAPPEND {
        return Err(errno::EINVAL as u64);
    }
    let mut status = entry.status_flags();
    if flags & RWF_NOWAIT != 0 {
        status |= O_NONBLOCK;
    }
    if write {
        for (flag, on) in [(RWF_DSYNC, O_DSYNC), (RWF_SYNC, O_SYNC), (RWF_APPEND, O_APPEND)] {
            if flags & flag != 0 {
                status |= on;
            }
        }
        if flags & RWF_NOAPPEND != 0 {
            status &= !O_APPEND;
        }
    }
    let changed = if status != entry.status_flags() { Some(entry.with_status(status)?) } else { None };
    let entry = changed.as_ref().unwrap_or(entry);
    if offset >= 0 {
        // O_APPEND holds with an offset too: only RWF_NOAPPEND takes it away. A disk has
        // no end that a write could move.
        return if write && status & O_APPEND != 0 && file {
            if open_disk(entry).is_none() {
                append_vectors(entry, ptr, u64::from(count))
            } else if flags & RWF_APPEND != 0 {
                Err(errno::EOPNOTSUPP as u64)
            } else {
                transfer_open(entry, ptr, count.min(i32::MAX as u32) as i32, offset as u64, write)
            }
        } else {
            transfer_open(entry, ptr, count.min(i32::MAX as u32) as i32, offset as u64, write)
        };
    }
    // The number is for a thread without a process.
    let fd = u64::MAX;
    let result = if write {
        let (vectors, length) = user_vectors(ptr, u64::from(count))?;
        write_vectors(fd, Some(entry), vectors, length as u64)
    } else {
        if u64::from(count) > UIO_MAXIOV {
            return Err(errno::EINVAL as u64);
        }
        match read_vectors(entry, ptr, u64::from(count)) {
            Some(result) => return result,
            None => read_each_vector(fd, Some(entry), ptr, u64::from(count)),
        }
    };
    match result {
        SyscallResult::Ok(moved) => Ok(moved),
        SyscallResult::Err(error) => Err(error),
    }
}

/// One write of the buffers at the end of `entry`, a file with O_APPEND, whose position
/// stays where it is.
fn append_vectors(entry: &FileDescriptor, ptr: u64, count: u64) -> Result<u64, u64> {
    if !entry.writable() {
        return Err(errno::EBADF as u64);
    }
    let (vectors, len) = user_vectors(ptr, count)?;
    if len == 0 {
        return Ok(0);
    }
    match &entry.kind {
        FdKind::RegularFile(file) => handlers::append_user_file(file, &entry.open_description(), &vectors, len),
        FdKind::Ipc(object) => match object.as_any().downcast_ref::<UfsFile>() {
            Some(file) => file.append_call(len, entry.status_flags(), &mut |part| gather(&vectors, part, true)),
            None => object.write_whole(len, WriteAt::Append, &mut |part| gather(&vectors, part, false)),
        },
        _ => Err(errno::EINVAL as u64),
    }
}

/// Whether `entry` is open on a file with contents of its own: on a disk, of a process,
/// or in memory.
fn open_file(entry: &FileDescriptor) -> bool {
    match &entry.kind {
        FdKind::RegularFile(_) => true,
        FdKind::Ipc(object) => object.goes_on() || object.as_any().is::<UfsFile>() || object.as_any().is::<DiskFile>(),
        _ => false,
    }
}

pub(super) fn transfer_result(result: Result<u64, u64>) -> SyscallResult {
    match result {
        Ok(count) => SyscallResult::Ok(count),
        Err(error) => SyscallResult::Err(error),
    }
}

fn transfer_at(fd: i32, ptr: u64, count: i32, offset: i64, write: bool) -> SyscallResult {
    let open = positioned_offset(offset, count).and_then(|offset| Ok((offset, super::metadata::io_entry(fd)?)));
    match open {
        Ok((offset, entry)) => {
            let result = transfer_result(transfer_open(&entry, ptr, count, offset, write));
            transferred(&entry, result, if write { IN_MODIFY } else { IN_ACCESS })
        }
        Err(error) => SyscallResult::Err(error),
    }
}

fn transfer_open(entry: &FileDescriptor, ptr: u64, count: i32, offset: u64, write: bool) -> Result<u64, u64> {
    if let Some(device) = super::device_io::Target::of(entry) {
        device.access(offset as i64, if write { entry.writable() } else { entry.readable() })?;
        let (vectors, len) = user_vectors(ptr, count as u64)?;
        return if len == 0 {
            Ok(0)
        } else if write {
            device.write(entry, offset, len, |part| gather(&vectors, part, false))
        } else {
            device.read(entry, offset, &vectors, len)
        };
    }
    if let (FdKind::ProcfsFile(file), false) = (&entry.kind, write) {
        if !entry.readable() {
            return Err(errno::EBADF as u64);
        }
        let (vectors, len) = user_vectors(ptr, count as u64)?;
        return handlers::pread_generated(file, offset as usize, len, |at, chunk| {
            if scatter_at(&vectors, at, chunk) == chunk.len() { Ok(()) } else { Err(()) }
        });
    }
    let open = match &entry.kind {
        FdKind::RegularFile(file) => Some((file.open.fs.clone(), file.open.node.clone())),
        _ => None,
    };
    let userspace = match &entry.kind {
        FdKind::Ipc(object) => object.as_any().downcast_ref::<UfsFile>(),
        _ => None,
    };
    if open.is_none() && userspace.is_none() {
        return Err(match entry.kind {
            FdKind::Directory(_) | FdKind::ProcfsDirectory { .. } => errno::EISDIR,
            _ => errno::ESPIPE,
        } as u64);
    }
    if (write && !entry.writable()) || (!write && !entry.readable()) {
        return Err(errno::EBADF as u64);
    }
    let (vectors, len) = user_vectors(ptr, count as u64)?;
    if len == 0 {
        return Ok(0);
    }
    // A write decides once whether it is direct and synced.
    let status = entry.status_flags();
    if let Some(file) = userspace {
        return if write {
            file.pwritev_once(offset, len, |allowed| gather(&vectors, 0..allowed, false))
                .and_then(|bytes| super::synced::flushed(status, bytes, |_| file.sync_written()))
        } else {
            scatter(&vectors, &file.preadv_once(offset, len)?)
        };
    }
    let (fs, node) = open.expect("regular file selected above");
    // The backend sees one contiguous explicit-offset operation, even when
    // userspace supplied several buffers or opened the file with O_APPEND.
    if write {
        super::direct_io::asked(status, offset, len as u64)?;
        let cred = crate::fs::permissions::Credentials::current(false)?;
        handlers::write_positional_file(
            fs.as_ref(),
            &node,
            offset,
            len,
            super::resource::current_fsize(),
            cred.clears_set_id(),
            |length| user_bytes::take(&node, &vectors, length, false),
        )
        .and_then(|bytes| super::synced::file(status, fs.as_ref(), &node, offset, bytes))
    } else {
        let len = super::direct_io::begin_read(status, fs.as_ref(), &node, offset, len as u64)? as usize;
        read_into_vectors(fs.as_ref(), &node, offset, &vectors, len, entry.updates_atime())
    }
}

/// One write of all the buffers, and one read into them (readv(2)), of a file in memory.
fn write_memory_vectors(
    entry: &FileDescriptor, object: &dyn IpcFile, vectors: &[IoVec], len: usize,
) -> Result<u64, u64> {
    if !entry.writable() {
        return Err(errno::EBADF as u64);
    }
    let at = if entry.status_flags() & O_APPEND != 0 { WriteAt::End } else { WriteAt::Position };
    object.write_whole(len, at, &mut |part| gather(vectors, part, false))
}

fn read_memory_vectors(entry: &FileDescriptor, object: &dyn IpcFile, ptr: u64, count: u64) -> Result<u64, u64> {
    let (vectors, len) = user_vectors(ptr, count)?;
    if !entry.readable() {
        return Err(errno::EBADF as u64);
    }
    if len == 0 {
        return Ok(0);
    }
    object.read_whole(len, &mut |at, bytes| scatter_at(&vectors, at, bytes))
}

/// readv(fd, iov, iovcnt) - Read data into multiple buffers
///
/// Reads data from the file descriptor into the buffers described by the
/// array of iovec structures. Returns total bytes read or negative errno.
pub fn sys_readv(fd: u64, iov_ptr: u64, iovcnt: u64) -> SyscallResult {
    let iovcnt = u64::from(iovcnt as u32);
    if iovcnt == 0 {
        return transfer_result(handlers::validate_fd_for_degenerate_transfer(fd as i32, false).map(|()| 0));
    }
    if iovcnt > UIO_MAXIOV {
        return SyscallResult::Err(errno::EINVAL as u64);
    }
    if iov_ptr == 0 {
        return SyscallResult::Err(errno::EFAULT as u64);
    }
    match super::metadata::io_entry(fd as i32) {
        Ok(entry) => {
            let result = match read_vectors(&entry, iov_ptr, iovcnt) {
                Some(result) => transfer_result(result),
                None => read_each_vector(fd, Some(&entry), iov_ptr, iovcnt),
            };
            transferred(&entry, result, IN_ACCESS)
        }
        Err(error) if error != errno::ESRCH as u64 => SyscallResult::Err(error),
        Err(_) => read_each_vector(fd, None, iov_ptr, iovcnt),
    }
}

/// Read the open file `entry`, which `fd` named when the call began, a buffer at a time.
fn read_each_vector(fd: u64, entry: Option<&FileDescriptor>, iov_ptr: u64, iovcnt: u64) -> SyscallResult {
    let mut total: u64 = 0;
    for i in 0..iovcnt {
        let iov_addr = iov_ptr + i * core::mem::size_of::<IoVec>() as u64;
        let iov: IoVec = match copy_from_user(iov_addr as *const IoVec) {
            Ok(v) => v,
            Err(e) => return SyscallResult::Err(e as u64),
        };

        if iov.iov_len == 0 {
            continue;
        }

        match handlers::read_vector(entry, fd, iov.iov_base, iov.iov_len, total == 0) {
            SyscallResult::Ok(n) => {
                total += n;
                // Short read or EOF: stop early (like Linux)
                if n < iov.iov_len {
                    break;
                }
            }
            SyscallResult::Err(e) => {
                // If we've already read some data, return partial count
                if total > 0 {
                    break;
                }
                return SyscallResult::Err(e);
            }
        }
    }
    SyscallResult::Ok(total)
}

/// One read into all the buffers, for an open file that has one; None for one that is
/// read a buffer at a time.
fn read_vectors(entry: &FileDescriptor, ptr: u64, count: u64) -> Option<Result<u64, u64>> {
    if let Some(disk) = open_disk(entry) {
        return Some(read_disk_vectors(entry, disk, ptr, count));
    }
    match &entry.kind {
        FdKind::RegularFile(file) => Some(read_file_vectors(entry, file, ptr, count)),
        FdKind::Ipc(object) if object.has_records() => Some(read_ipc_records(entry, object.as_ref(), ptr, count)),
        FdKind::Ipc(object) if object.goes_on() => Some(read_memory_vectors(entry, object.as_ref(), ptr, count)),
        FdKind::Device(device @ (DeviceType::Kmsg | DeviceType::Rtc)) => {
            Some(read_record_vectors(entry, *device, ptr, count))
        }
        _ => None,
    }
}

crate::syscall::plain_data::plain_data! {
    IoVec { iov_base, iov_len }
}
