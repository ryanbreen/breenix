//! copy_file_range(2), splice(2), tee(2), and vmsplice(2): bytes between open files
//! without a trip through the program. Files take `sendfile::between`, the way of
//! sendfile(2). Here is what a pipe adds to it: it is waited for first, with nothing
//! held, and its bytes leave it only once they are where they belong, so that a
//! transfer that stops early loses none.
//!
//! What is not possible here answers EINVAL or EXDEV, as on Linux, and programs then
//! go on with read(2) and write(2).

use super::blocking_io::{wait_for_data, wait_for_room};
use super::errno::{EAGAIN, EBADF, EFAULT, EINVAL, EISDIR, EOVERFLOW, EPIPE, ESPIPE, EXDEV};
use super::handlers::{regular_read::CHUNK, zeros};
use super::iovec::{scatter_at, transfer_result, user_vectors};
use super::sendfile::{appends, between, into_pipe, is_directory, told, Input};
use super::userptr::{copy_from_user, copy_to_user};
use super::SyscallResult;
use crate::fs::devfs::DeviceType;
use crate::ipc::fd::{status_flags::O_NONBLOCK, FileDescriptor};
use crate::ipc::pipe::{Pipe, WriteAttempt};
use crate::ipc::FdKind;
use alloc::sync::Arc;

/// splice(2): SPLICE_F_MOVE, SPLICE_F_MORE, and SPLICE_F_GIFT are hints.
const SPLICE_F_NONBLOCK: u32 = 2;
const KNOWN: u32 = 0xf;

pub fn sys_copy_file_range(
    in_fd: i32, off_in: u64, out_fd: i32, off_out: u64, count: u64, flags: u32,
) -> SyscallResult {
    told(out_fd, in_fd, |output, input| {
        if flags != 0 {
            return Err(EINVAL as u64);
        }
        if is_directory(&input.kind) || is_directory(&output.kind) {
            return Err(EISDIR as u64);
        }
        let from = regular(input)?;
        let into = regular(output)?;
        if !input.readable() || !output.writable() || appends(output) {
            return Err(EBADF as u64);
        }
        if !one_kind(from, into)? {
            return Err(EXDEV as u64);
        }
        let given = given(off_in)?;
        let put = self::given(off_out)?;
        let moved = between(output, false, put, from, input.updates_atime(), given, count, |start, put, len| {
            for place in [start, put] {
                place.checked_add(count).ok_or(EOVERFLOW as u64)?;
                if (place as i64) < 0 {
                    return Err(EINVAL as u64);
                }
            }
            // copy_file_range(2): "the source and target ranges overlap".
            let overlap = start < put.saturating_add(len) && put < start.saturating_add(len);
            if overlap && one_file(from, into) { Err(EINVAL as u64) } else { Ok(()) }
        })?;
        put_back(off_in, moved.start + moved.sent)?;
        put_back(off_out, moved.into + moved.sent)?;
        Ok(moved.sent)
    })
}

/// The regular file that a descriptor is open on. One that the kernel or a process
/// makes up is on a filesystem of its own.
fn regular(entry: &FileDescriptor) -> Result<Input<'_>, u64> {
    if let Some(file) = Input::of(&entry.kind) {
        return Ok(file);
    }
    Err(match &entry.kind {
        FdKind::ProcfsFile(_) => EXDEV,
        FdKind::Ipc(object) if object.as_any().is::<crate::fs::ufs::file::UfsFile>() => EXDEV,
        _ => EINVAL,
    } as u64)
}

/// Whether two files are on filesystems of one kind.
fn one_kind(from: Input, into: Input) -> Result<bool, u64> {
    Ok(match (from, into) {
        (Input::Disk(from), Input::Disk(into)) => {
            Arc::ptr_eq(&from.open.fs, &into.open.fs)
                || from.open.fs.kind().map_err(u64::from)? == into.open.fs.kind().map_err(u64::from)?
        }
        (Input::Memory(_), Input::Memory(_)) => true,
        _ => false,
    })
}

fn one_file(from: Input, into: Input) -> bool {
    match (from, into) {
        (Input::Disk(from), Input::Disk(into)) => {
            Arc::ptr_eq(&from.open.fs, &into.open.fs) && from.open.node.ino == into.open.node.ino
        }
        (Input::Memory(from), Input::Memory(into)) => Arc::ptr_eq(from.object(), into.object()),
        _ => false,
    }
}

/// The offset at `address` in the caller's memory, or None for a null pointer.
fn given(address: u64) -> Result<Option<u64>, u64> {
    if address == 0 { Ok(None) } else { copy_from_user(address as *const u64).map(Some) }
}

fn put_back(address: u64, offset: u64) -> Result<(), u64> {
    if address == 0 { Ok(()) } else { copy_to_user(address as *mut u64, &offset) }
}

pub fn sys_splice(in_fd: i32, off_in: u64, out_fd: i32, off_out: u64, count: u64, flags: u32) -> SyscallResult {
    if count == 0 {
        return SyscallResult::Ok(0);
    }
    if flags & !KNOWN != 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    told(out_fd, in_fd, |output, input| {
        if !input.readable() || !output.writable() {
            return Err(EBADF as u64);
        }
        let (from, to) = (read_end(&input.kind), write_end(&output.kind));
        if from.is_some() && off_in != 0 || to.is_some() && off_out != 0 {
            return Err(ESPIPE as u64);
        }
        let from_waits = flags & SPLICE_F_NONBLOCK == 0 && waits(input);
        let to_waits = flags & SPLICE_F_NONBLOCK == 0 && waits(output);
        let moved = match (from, to) {
            (Some(from), Some(to)) => {
                let moved = between_pipes(from, to, count, from_waits && to_waits, true)?;
                touch(output, false, moved);
                moved
            }
            (Some(from), None) => pipe_to_file(from, output, off_out, count, from_waits)?,
            (None, Some(to)) => file_to_pipe(input, off_in, output, to, count, from_waits, to_waits)?,
            (None, None) => return Err(EINVAL as u64),
        };
        touch(input, true, moved);
        Ok(moved)
    })
}

pub fn sys_tee(in_fd: i32, out_fd: i32, count: u64, flags: u32) -> SyscallResult {
    if flags & !KNOWN != 0 {
        return SyscallResult::Err(EINVAL as u64);
    }
    told(out_fd, in_fd, |output, input| {
        if !input.readable() || !output.writable() {
            return Err(EBADF as u64);
        }
        let (from, to) = read_end(&input.kind).zip(write_end(&output.kind)).ok_or(EINVAL as u64)?;
        let wait = flags & SPLICE_F_NONBLOCK == 0 && waits(input) && waits(output);
        let copied = between_pipes(from, to, count, wait, false)?;
        touch(input, true, copied);
        touch(output, false, copied);
        Ok(copied)
    })
}

/// The bytes are copied, to or from the program's memory, whatever SPLICE_F_GIFT says.
pub fn sys_vmsplice(fd: i32, vectors: u64, count: u64, flags: u32) -> SyscallResult {
    transfer_result(super::metadata::io_entry(fd).and_then(|entry| {
        if flags & !KNOWN != 0 {
            return Err(EINVAL as u64);
        }
        let wait = flags & SPLICE_F_NONBLOCK == 0 && waits(&entry);
        let write = write_end(&entry.kind).filter(|_| entry.writable());
        let read = read_end(&entry.kind).filter(|_| entry.readable());
        let moved = match (write, read) {
            (Some(pipe), _) => memory_to_pipe(pipe, vectors, count, wait)?,
            (None, Some(pipe)) => pipe_to_memory(pipe, vectors, count, wait)?,
            (None, None) => return Err(EBADF as u64),
        };
        touch(&entry, write.is_none(), moved);
        Ok(moved)
    }))
}

fn read_end(kind: &FdKind) -> Option<&Pipe> {
    match kind {
        FdKind::PipeRead(pipe) | FdKind::FifoRead(_, pipe, _) | FdKind::FifoReadWrite(_, pipe, _) => Some(pipe),
        _ => None,
    }
}

fn write_end(kind: &FdKind) -> Option<&Pipe> {
    match kind {
        FdKind::PipeWrite(pipe) | FdKind::FifoWrite(_, pipe, _) | FdKind::FifoReadWrite(_, pipe, _) => Some(pipe),
        _ => None,
    }
}

fn waits(entry: &FileDescriptor) -> bool {
    entry.status_flags() & O_NONBLOCK == 0
}

/// `moved` bytes went out of a FIFO, or into it: its times say so.
fn touch(entry: &FileDescriptor, read: bool, moved: u64) {
    match &entry.kind {
        FdKind::FifoRead(_, _, fifo) | FdKind::FifoWrite(_, _, fifo) | FdKind::FifoReadWrite(_, _, fifo) if moved > 0 => {
            super::fs::touch_fifo(fifo, read);
        }
        _ => {}
    }
}

/// Be the pipe's one reader, whose bytes nobody else takes meanwhile.
macro_rules! reading {
    ($held:ident, $pipe:expr) => {
        let reading = $pipe.lock().reading.clone();
        let $held = reading.enter()?;
    };
}

/// splice(2) and tee(2) from one pipe to another: what the first has and the second
/// has room for. `take` says whether the bytes leave the first one.
fn between_pipes(from: &Pipe, to: &Pipe, count: u64, wait: bool, take: bool) -> Result<u64, u64> {
    if Arc::ptr_eq(from, to) {
        return Err(EINVAL as u64);
    }
    if count == 0 {
        return Ok(0);
    }
    let mut buffer = zeros(count.min(CHUNK as u64) as usize)?;
    loop {
        // Room comes first, also for a pipe at its end.
        wait_for_room(to, !wait).map_err(error)?;
        if wait_for_data(from, !wait).map_err(error)? == 0 {
            return Ok(0);
        }
        reading!(_held, from);
        let mut moved = 0;
        while moved < count && (moved == 0 || !super::fatal_signal_pending()) {
            let want = (count - moved).min(buffer.len() as u64) as usize;
            let found = from.lock().peek_at(if take { 0 } else { moved as usize }, &mut buffer[..want]);
            let put = to.lock().try_write(&buffer[..found], false);
            let put = match put {
                Ok(put) => put,
                Err(WriteAttempt::BrokenPipe) if moved == 0 => {
                    super::signal::raise_sigpipe();
                    return Err(EPIPE as u64);
                }
                Err(_) => break,
            };
            if take {
                from.lock().consume(put);
            }
            moved += put as u64;
            if put < want {
                break;
            }
        }
        if moved > 0 {
            return Ok(moved);
        }
        // Another reader or writer was faster: wait again.
    }
}

fn error(error: i32) -> u64 {
    error as u64
}

/// What a pipe has, to a file, a socket, or a device.
fn pipe_to_file(from: &Pipe, output: &FileDescriptor, offset: u64, count: u64, wait: bool) -> Result<u64, u64> {
    let put = given(offset)?;
    if appends(output) || put.is_some_and(|put| (put as i64) < 0) {
        return Err(EINVAL as u64);
    }
    if put.is_some() && matches!(output.kind, FdKind::Socket(_)) {
        return Err(EINVAL as u64);
    }
    loop {
        if wait_for_data(from, !wait).map_err(error)? == 0 {
            return Ok(0);
        }
        reading!(_held, from);
        let ready = from.lock().available() as u64;
        if ready == 0 {
            continue;
        }
        let bytes = |at: u64, piece: &mut [u8]| from.lock().peek_at(at as usize, piece);
        let input = Input::Bytes(ready, &bytes);
        let moved = between(output, !waits(output), put, input, false, Some(0), count, |_, _, _| Ok(()))?;
        from.lock().consume(moved.sent as usize);
        put_back(offset, moved.into + moved.sent)?;
        return Ok(moved.sent);
    }
}

/// From a file, a socket, or /dev/zero, what a pipe has room for.
fn file_to_pipe(
    input: &FileDescriptor, offset: u64, output: &FileDescriptor, to: &Pipe, count: u64, from_waits: bool,
    to_waits: bool,
) -> Result<u64, u64> {
    let given = given(offset)?;
    if given.is_some_and(|start| (start as i64) < 0) {
        return Err(EINVAL as u64);
    }
    let zeros = |_: u64, piece: &mut [u8]| {
        piece.fill(0);
        piece.len()
    };
    let file = match &input.kind {
        FdKind::Socket(_) if given.is_some() => return Err(EINVAL as u64),
        FdKind::Socket(socket) => {
            let received = socket_to_pipe(socket, to, count, from_waits, to_waits)?;
            touch(output, false, received);
            return Ok(received);
        }
        FdKind::Device(DeviceType::Zero) => Input::Bytes(u64::MAX, &zeros),
        kind => Input::of(kind).ok_or(EINVAL as u64)?,
    };
    let start = given.or(matches!(file, Input::Bytes(..)).then_some(0));
    let moved = into_pipe(output, !to_waits, file, input.updates_atime(), start, count)?;
    put_back(offset, moved.start + moved.sent)?;
    Ok(moved.sent)
}

/// What a stream socket has received. A piece that the pipe has no room for after all
/// stays in the socket.
fn socket_to_pipe(
    socket: &Arc<crate::socket::object::Socket>, to: &Pipe, count: u64, from_waits: bool, to_waits: bool,
) -> Result<u64, u64> {
    loop {
        let room = wait_for_room(to, !to_waits).map_err(error)? as u64;
        let mut refused = None;
        let received = super::socket::socket_receive_into(socket, count.min(room) as usize, !from_waits, &mut |bytes| {
            match to.lock().try_write(bytes, true) {
                Ok(_) => Ok(()),
                Err(attempt) => {
                    refused = Some(attempt);
                    Err(EAGAIN)
                }
            }
        });
        match (received, refused) {
            (Ok(received), _) => return Ok(received as u64),
            (Err(_), Some(WriteAttempt::WouldBlock)) if to_waits => {}
            (Err(_), Some(WriteAttempt::BrokenPipe)) => {
                super::signal::raise_sigpipe();
                return Err(EPIPE as u64);
            }
            (Err(errno), _) => return Err(error(errno)),
        }
    }
}

/// vmsplice(2) into a pipe: once it has room, what it has room for. The program may be
/// the one that takes the bytes out, after the call.
fn memory_to_pipe(pipe: &Pipe, vectors: u64, count: u64, wait: bool) -> Result<u64, u64> {
    let (vectors, length) = user_vectors(vectors, count)?;
    let mut sent = 0;
    while sent == 0 && length > 0 {
        wait_for_room(pipe, !wait).map_err(error)?;
        while sent < length {
            let piece = match super::user_bytes::gather(&vectors, sent..length.min(sent + CHUNK), true) {
                Ok(piece) => piece,
                Err(error) if sent == 0 => return Err(error),
                Err(_) => break,
            };
            let put = pipe.lock().try_write(&piece, false);
            match put {
                Ok(put) => {
                    sent += put;
                    if put < piece.len() {
                        break;
                    }
                }
                Err(WriteAttempt::BrokenPipe) if sent == 0 => {
                    super::signal::raise_sigpipe();
                    return Err(EPIPE as u64);
                }
                // Without a byte, another writer was faster: wait again.
                Err(_) => break,
            }
        }
    }
    Ok(sent as u64)
}

/// vmsplice(2) out of a pipe: what it has, as readv(2) takes it.
fn pipe_to_memory(pipe: &Pipe, vectors: u64, count: u64, wait: bool) -> Result<u64, u64> {
    let (vectors, length) = user_vectors(vectors, count)?;
    if length == 0 {
        return Ok(0);
    }
    let mut buffer = zeros(length.min(CHUNK))?;
    loop {
        if wait_for_data(pipe, !wait).map_err(error)? == 0 {
            return Ok(0);
        }
        reading!(_held, pipe);
        let mut taken = 0;
        while taken < length && (taken == 0 || !super::fatal_signal_pending()) {
            let want = (length - taken).min(buffer.len());
            let found = pipe.lock().peek_at(0, &mut buffer[..want]);
            let copied = scatter_at(&vectors, taken, &buffer[..found]);
            if copied == 0 && found > 0 && taken == 0 {
                return Err(EFAULT as u64);
            }
            pipe.lock().consume(copied);
            taken += copied;
            if copied < want {
                break;
            }
        }
        if taken > 0 {
            return Ok(taken as u64);
        }
    }
}
