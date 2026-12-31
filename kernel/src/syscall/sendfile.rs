//! sendfile(2): from a regular file, or one in memory (memfd_create(2)), to a
//! socket, a file, a pipe, or a device,
//! without the bytes passing through the program. A TCP socket takes them
//! straight into the frames it sends.
//!
//! `between` is the one way from an open file to another inside the kernel:
//! copy_file_range(2) and splice(2) (`splice`) take it as well.

use super::errno::{EAGAIN, EBADF, EINVAL, EIO, ESPIPE};
use super::handlers::{regular_read::CHUNK, zeros};
use super::userptr::{copy_from_user, copy_to_user};
use super::SyscallResult;
use crate::fs::notify::{rules::{IN_ACCESS, IN_MODIFY}, transferred};
use crate::ipc::fd::{status_flags, FileDescriptor, RegularFile};
use crate::ipc::object::IpcFile;
use crate::ipc::shmem::ShmFile;
use crate::ipc::sleep_mutex::{SleepGuard, SleepMutex};
use crate::ipc::FdKind;

/// sendfile(2): "sendfile() will transfer at most 0x7ffff000 (2,147,479,552)
/// bytes, returning the number of bytes actually transferred."
const MOST: u64 = 0x7fff_f000;

pub fn sys_sendfile(out_fd: i32, in_fd: i32, offset: u64, count: u64) -> SyscallResult {
    told(out_fd, in_fd, |output, input| transfer(output, input, offset as *mut i64, count))
}

/// Move bytes from one descriptor to another, and tell those who watch the
/// files and the process's counts.
pub(super) fn told(
    out_fd: i32, in_fd: i32, transfer: impl FnOnce(&FileDescriptor, &FileDescriptor) -> Result<u64, u64>,
) -> SyscallResult {
    let result = open_files(out_fd, in_fd).and_then(|(input, output)| {
        let sent = transfer(&output, &input);
        transferred(&input, super::iovec::transfer_result(sent), IN_ACCESS);
        transferred(&output, super::iovec::transfer_result(sent), IN_MODIFY);
        sent
    });
    if let Some(signals) = crate::task::thread::current_thread_signals() {
        use core::sync::atomic::Ordering::Relaxed;
        // proc_pid_io(5): the call reads and writes.
        for calls in &signals.usage.io[2..4] {
            calls.fetch_add(1, Relaxed);
        }
        for bytes in &signals.usage.io[..2] {
            bytes.fetch_add(*result.as_ref().unwrap_or(&0), Relaxed);
        }
    }
    super::iovec::transfer_result(result)
}

fn open_files(out_fd: i32, in_fd: i32) -> Result<(FileDescriptor, FileDescriptor), u64> {
    Ok((super::metadata::io_entry(in_fd)?, super::metadata::io_entry(out_fd)?))
}

/// What the bytes are read from: the file, where they start, and whether the
/// read moves the file's access time.
struct Source<'a> {
    file: Input<'a>,
    start: u64,
    atime: bool,
}

#[derive(Clone, Copy)]
pub(super) enum Input<'a> {
    Disk(&'a RegularFile),
    Memory(&'a ShmFile),
    /// This many bytes, which the function puts into a buffer from a place on: how
    /// many it put. They are in no file, so they have no position.
    Bytes(u64, &'a dyn Fn(u64, &mut [u8]) -> usize),
}

impl<'a> Input<'a> {
    /// The regular file, or the one in memory, that `kind` is open on.
    pub(super) fn of(kind: &'a FdKind) -> Option<Self> {
        match kind {
            FdKind::RegularFile(file) => Some(Self::Disk(file)),
            kind => in_memory(kind).map(Self::Memory),
        }
    }

    fn size(self) -> Result<u64, u64> {
        match self {
            Self::Disk(file) => Ok(file.open.fs.getattr(file.open.node.ino).map_err(u64::from)?.size),
            Self::Memory(file) => Ok(file.object().size()),
            Self::Bytes(size, _) => Ok(size),
        }
    }

    fn position(self) -> Option<&'a SleepMutex<u64>> {
        match self {
            Self::Disk(file) => Some(&file.position),
            Self::Memory(file) => Some(file.position()),
            Self::Bytes(..) => None,
        }
    }
}

/// The file in memory that `kind` is open on.
fn in_memory(kind: &FdKind) -> Option<&ShmFile> {
    match kind {
        FdKind::Ipc(object) => object.as_any().downcast_ref(),
        _ => None,
    }
}

impl Source<'_> {
    /// Fill `piece` from `at` bytes past the start. Fewer bytes only when the
    /// file became shorter.
    fn read(&self, at: u64, piece: &mut [u8]) -> Result<usize, i32> {
        let mut filled = 0;
        while filled < piece.len() {
            let from = at + filled as u64;
            let atime = self.atime && from == 0;
            let rest = &mut piece[filled..];
            let read = match self.file {
                Input::Disk(RegularFile { open, .. }) => crate::memory::oom::with_memory(|| {
                    open.fs.read_atime(&open.node, self.start + from, rest, atime).map_err(u64::from)
                }),
                Input::Memory(file) => file.read_at(rest.len(), self.start + from, true, &mut |bytes| {
                    rest[..bytes.len()].copy_from_slice(bytes);
                    Ok(())
                }).map(|bytes| bytes as usize),
                Input::Bytes(_, bytes) => Ok(bytes(self.start + from, rest)),
            };
            match read {
                Ok(0) => break,
                Ok(bytes) => filled += bytes,
                Err(error) => return Err(error as i32),
            }
        }
        Ok(filled)
    }
}

fn transfer(output: &FileDescriptor, input: &FileDescriptor, offset: *mut i64, count: u64) -> Result<u64, u64> {
    let given = if offset.is_null() { None } else { Some(copy_from_user(offset)?) };
    let file = match &input.kind {
        _ if !input.readable() => return Err(EBADF as u64),
        FdKind::PipeRead(_) | FdKind::FifoRead(..) | FdKind::FifoReadWrite(..) if given.is_some() => {
            return Err(ESPIPE as u64)
        }
        kind => Input::of(kind).ok_or(EINVAL as u64)?,
    };
    if !output.writable() || is_directory(&output.kind) {
        return Err(EBADF as u64);
    }
    if given.is_some_and(|at| at < 0) || (count as i64) < 0 {
        return Err(EINVAL as u64);
    }
    if appends(output) {
        return Err(EINVAL as u64);
    }
    let nonblock = output.status_flags() & status_flags::O_NONBLOCK != 0;
    let given = given.map(|at| at as u64);
    let atime = input.updates_atime();
    let moved = match &output.kind {
        FdKind::PipeWrite(_) | FdKind::FifoWrite(..) | FdKind::FifoReadWrite(..) if count != 0 => {
            into_pipe(output, nonblock, file, atime, given, count)?
        }
        _ => between(output, nonblock, None, file, atime, given, count, |_, _, _| Ok(()))?,
    };
    if given.is_some() {
        copy_to_user(offset, &((moved.start + moved.sent) as i64))?;
    }
    Ok(moved.sent)
}

/// Whether `output` is a file that puts every write at its end.
pub(super) fn appends(output: &FileDescriptor) -> bool {
    output.status_flags() & status_flags::O_APPEND != 0 && Input::of(&output.kind).is_some()
}

/// What one transfer moved, and the places that it began at.
pub(super) struct Moved {
    pub(super) sent: u64,
    pub(super) start: u64,
    pub(super) into: u64,
}

/// Put up to `count` bytes of `file` into `output`. They are taken at `given`, or
/// at the file's position, and they are put at `put`, or at the position of an
/// output that is a file; a position that was used moves past them. `allowed` gets
/// both places and the length before a byte goes. An output that would wait for
/// room fails with EAGAIN when `nonblock` is set.
#[allow(clippy::too_many_arguments)]
pub(super) fn between(
    output: &FileDescriptor, nonblock: bool, put: Option<u64>, file: Input, atime: bool, given: Option<u64>,
    count: u64, allowed: impl FnOnce(u64, u64, u64) -> Result<(), u64>,
) -> Result<Moved, u64> {
    let target = if put.is_none() { Input::of(&output.kind).and_then(Input::position) } else { None };
    let own = if given.is_none() { file.position() } else { None };
    let (mut from, mut into) = enter_both(own, target)?;
    // One description for both files has one position, which is in `into`.
    let position = from.as_deref().or(into.as_deref()).copied();
    let start = given.or(position).unwrap_or(0);
    let mut place = put;
    let place = into.as_deref_mut().or(place.as_mut());
    let begin = place.as_deref().copied().unwrap_or(0);
    let len = count.min(MOST).min(file.size()?.saturating_sub(start));
    allowed(start, begin, len)?;
    let source = Source { file, start, atime };
    let sent = send(output, place, &source, len, nonblock)?;
    if let Some(from) = &mut from {
        **from = start + sent;
    }
    Ok(Moved { sent, start, into: begin })
}

/// `between` into a pipe: once it has room, what it has room for, as on Linux. It is
/// waited for with nothing held, since who takes its bytes out may need the file's
/// position first: a splice(2) of them into the same open file does.
pub(super) fn into_pipe(
    output: &FileDescriptor, nonblock: bool, file: Input, atime: bool, given: Option<u64>, count: u64,
) -> Result<Moved, u64> {
    let (FdKind::PipeWrite(pipe) | FdKind::FifoWrite(_, pipe, _) | FdKind::FifoReadWrite(_, pipe, _)) = &output.kind
    else {
        return Err(EINVAL as u64);
    };
    loop {
        let room = super::blocking_io::wait_for_room(pipe, nonblock).map_err(|error| error as u64)? as u64;
        match between(output, true, None, file, atime, given, count.min(room), |_, _, _| Ok(())) {
            // Another writer was faster: wait again.
            Err(errno) if errno == EAGAIN as u64 && !nonblock => {}
            done => return done,
        }
    }
}

type Position<'a> = Option<SleepGuard<'a, u64>>;

/// Enter the positions of the input and the output, as read(2) and write(2) do,
/// until the bytes have gone and both have moved: another call on the same
/// description, from dup or fork, goes on where this one ends. Another thread may
/// copy the other way, so the two are entered in the order of their addresses.
fn enter_both<'a>(
    input: Option<&'a SleepMutex<u64>>, output: Option<&'a SleepMutex<u64>>,
) -> Result<(Position<'a>, Position<'a>), u64> {
    let enter = |position: Option<&'a SleepMutex<u64>>| position.map(SleepMutex::enter).transpose();
    let place = |position: Option<&'a SleepMutex<u64>>| position.map(|position| position as *const _ as usize);
    let input = input.filter(|_| place(input) != place(output));
    if place(input) < place(output) {
        let from = enter(input)?;
        Ok((from, enter(output)?))
    } else {
        let into = enter(output)?;
        Ok((enter(input)?, into))
    }
}

pub(super) fn is_directory(kind: &FdKind) -> bool {
    matches!(
        kind,
        FdKind::Directory(_) | FdKind::DevfsDirectory | FdKind::DevptsDirectory | FdKind::ProcfsDirectory { .. }
    )
}

/// Send `len` bytes of `source`, and return how many went. `position` is that
/// of an output that is a file.
fn send(
    output: &FileDescriptor, position: Option<&mut u64>, source: &Source, len: u64, nonblock: bool,
) -> Result<u64, u64> {
    match (&output.kind, position) {
        (FdKind::Socket(socket), _) => {
            let (mut gone, mut len) = (0, len);
            // A datagram socket would send an empty datagram for no bytes.
            while gone < len {
                let mut left = None;
                let sent = super::socket::socket_send_from(socket, (len - gone) as usize, nonblock, |at, piece| {
                    let at = gone + at as u64;
                    let filled = source.read(at, piece)?;
                    if filled == piece.len() {
                        return Ok(());
                    }
                    left = Some(at + filled as u64);
                    Err(EIO)
                });
                // When the file became shorter, what is left of it goes, which is less each time.
                match (sent, left) {
                    (Ok(sent), None) => return Ok(gone + sent as u64),
                    (Ok(sent), Some(left)) => (gone, len) = (gone + sent as u64, left),
                    (Err(EIO), Some(left)) => len = left,
                    (Err(_), _) if gone != 0 => break,
                    (Err(error), _) => return Err(error as u64),
                }
            }
            Ok(gone)
        }
        (FdKind::RegularFile(file), Some(position)) => {
            let status = output.status_flags();
            let (unprivileged, limit) = write_rules()?;
            super::synced::whole(
                position,
                |position| pieces(source, len, |bytes, first| {
                    super::handlers::write_entered_file(file, status, position, unprivileged, limit, bytes.into(), first)
                }),
                |at, bytes| super::synced::file(status, file.open.fs.as_ref(), &file.open.node, at, bytes),
            )
        }
        (FdKind::PipeWrite(pipe) | FdKind::FifoWrite(_, pipe, _) | FdKind::FifoReadWrite(_, pipe, _), _) => {
            let sent = pieces(source, len, |bytes, _| {
                match super::blocking_io::write_pipe(pipe, bytes, bytes.len(), nonblock) {
                    SyscallResult::Ok(sent) => Ok(sent),
                    SyscallResult::Err(error) => Err(error),
                }
            })?;
            if let (1.., FdKind::FifoWrite(_, _, fifo) | FdKind::FifoReadWrite(_, _, fifo)) = (sent, &output.kind) {
                super::fs::touch_fifo(fifo, false);
            }
            Ok(sent)
        }
        (FdKind::Device(device), _) if device.terminal().is_none() => {
            pieces(source, len, |bytes, _| super::device_io::write(*device, bytes))
        }
        (kind, position) => match in_memory(kind).zip(position) {
            Some((file, position)) => pieces(source, len, |bytes, _| file.write_entered(position, bytes)),
            None => Err(EINVAL as u64),
        },
    }
}

/// Whether the caller's writes clear a file's set-ID bits, and its RLIMIT_FSIZE.
fn write_rules() -> Result<(bool, u64), u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(EBADF as u64)?;
    let guard = crate::process::manager();
    let (_, process) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)).ok_or(EBADF as u64)?;
    Ok((
        !process.cred.has(crate::process::capability::FSETID, crate::process::user_ns::Over::First),
        process.limits.get(crate::process::limits::FSIZE).soft,
    ))
}

/// Hand `len` bytes of `source` to `write` piece by piece. It ends at the
/// first piece that does not go whole; an error counts only when nothing went.
fn pieces(source: &Source, len: u64, mut write: impl FnMut(&[u8], bool) -> Result<u64, u64>) -> Result<u64, u64> {
    let mut buffer = zeros(len.min(CHUNK as u64) as usize)?;
    let mut sent = 0;
    while sent < len && !super::fatal_signal_pending() {
        let want = (len - sent).min(buffer.len() as u64) as usize;
        let result = source.read(sent, &mut buffer[..want]).map_err(|error| error as u64).and_then(|filled| {
            if filled == 0 { Ok(0) } else { write(&buffer[..filled], sent == 0) }
        });
        match result {
            Ok(bytes) => {
                sent += bytes;
                if bytes < want as u64 {
                    break;
                }
            }
            Err(error) if sent == 0 => return Err(error),
            Err(_) => break,
        }
    }
    Ok(sent)
}
