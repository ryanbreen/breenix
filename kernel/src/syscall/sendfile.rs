//! sendfile(2): from a regular file, or one in memory (memfd_create(2)), to a
//! socket, a file, a pipe, or a device,
//! without the bytes passing through the program. A TCP socket takes them
//! straight into the frames it sends.

use super::errno::{EBADF, EINVAL, EIO, ENOMEM, ESPIPE};
use super::handlers::regular_read::{zeroed, CHUNK};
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
    let result = open_files(out_fd, in_fd).and_then(|(input, output)| {
        let sent = transfer(&output, &input, offset as *mut i64, count);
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
enum Input<'a> {
    Disk(&'a RegularFile),
    Memory(&'a ShmFile),
}

impl Input<'_> {
    fn size(self) -> Result<u64, u64> {
        match self {
            Self::Disk(file) => Ok(file.open.fs.getattr(file.open.node.ino).map_err(u64::from)?.size),
            Self::Memory(file) => Ok(file.object().size()),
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
                Input::Disk(RegularFile { open, .. }) => {
                    open.fs.read_atime(&open.node, self.start + from, rest, atime).map_err(u64::from)
                }
                Input::Memory(file) => file.read_at(rest.len(), self.start + from, true, &mut |bytes| {
                    rest[..bytes.len()].copy_from_slice(bytes);
                    Ok(())
                }).map(|bytes| bytes as usize),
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
        FdKind::RegularFile(file) => Input::Disk(file),
        FdKind::PipeRead(_) | FdKind::FifoRead(..) | FdKind::FifoReadWrite(..) if given.is_some() => {
            return Err(ESPIPE as u64)
        }
        kind => Input::Memory(in_memory(kind).ok_or(EINVAL as u64)?),
    };
    if !output.writable() || is_directory(&output.kind) {
        return Err(EBADF as u64);
    }
    if given.is_some_and(|at| at < 0) || (count as i64) < 0 {
        return Err(EINVAL as u64);
    }
    let output_is_a_file = matches!(output.kind, FdKind::RegularFile(_)) || in_memory(&output.kind).is_some();
    if output.status_flags() & status_flags::O_APPEND != 0 && output_is_a_file {
        return Err(EINVAL as u64);
    }
    let target = match &output.kind {
        FdKind::RegularFile(target) => Some(&target.position),
        kind => in_memory(kind).map(ShmFile::position),
    };
    let own = match file {
        Input::Disk(file) => &file.position,
        Input::Memory(file) => file.position(),
    };
    let (mut from, mut into) = enter_both(given.is_none().then_some(own), target)?;
    // One description for both files has one position, which is in `into`.
    let position = from.as_deref().or(into.as_deref()).copied();
    let start = given.map(|at| at as u64).or(position).unwrap_or(0);
    let len = count.min(MOST).min(file.size()?.saturating_sub(start));
    let source = Source { file, start, atime: input.updates_atime() };
    let sent = send(output, into.as_deref_mut(), &source, len)?;
    if let Some(from) = &mut from {
        **from = start + sent;
    }
    drop((from, into));
    if given.is_some() {
        copy_to_user(offset, &((start + sent) as i64))?;
    }
    Ok(sent)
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

fn is_directory(kind: &FdKind) -> bool {
    matches!(
        kind,
        FdKind::Directory(_) | FdKind::DevfsDirectory | FdKind::DevptsDirectory | FdKind::ProcfsDirectory { .. }
    )
}

/// Send `len` bytes of `source`, and return how many went. `position` is that
/// of an output that is a file.
fn send(output: &FileDescriptor, position: Option<&mut u64>, source: &Source, len: u64) -> Result<u64, u64> {
    let nonblock = output.status_flags() & status_flags::O_NONBLOCK != 0;
    match (&output.kind, position) {
        (FdKind::Socket(socket), _) => {
            let mut len = len;
            // A datagram socket would send an empty datagram for no bytes.
            while len != 0 {
                let mut left = None;
                let sent = super::socket::socket_send_from(socket, len as usize, nonblock, |at, piece| {
                    let filled = source.read(at as u64, piece)?;
                    if filled == piece.len() {
                        return Ok(());
                    }
                    left = Some((at + filled) as u64);
                    Err(EIO)
                });
                match (sent, left) {
                    (Ok(sent), _) => return Ok(sent as u64),
                    // The file became shorter before a byte went: send what is
                    // left of it, which is less each time.
                    (Err(EIO), Some(left)) => len = left,
                    (Err(error), _) => return Err(error as u64),
                }
            }
            Ok(0)
        }
        (FdKind::RegularFile(file), Some(position)) => {
            let description = output.open_description();
            let (unprivileged, limit) = write_rules()?;
            super::synced::whole(
                position,
                |position| pieces(source, len, |bytes, first| {
                    super::handlers::write_entered_file(file, &description, position, unprivileged, limit, bytes.into(), first)
                }),
                |at, bytes| super::synced::file(output.status_flags(), file.open.fs.as_ref(), &file.open.node, at, bytes),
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
    let mut buffer = zeroed(len.min(CHUNK as u64) as usize).map_err(|_| ENOMEM as u64)?;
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
