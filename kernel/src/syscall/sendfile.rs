//! sendfile(2): from a regular file to a socket, a file, a pipe, or a device,
//! without the bytes passing through the program. A TCP socket takes them
//! straight into the frames it sends.

use super::errno::{EBADF, EINVAL, EIO, ENOMEM, ESPIPE};
use super::handlers::regular_read::{zeroed, CHUNK};
use super::userptr::{copy_from_user, copy_to_user};
use super::SyscallResult;
use crate::ipc::fd::{status_flags, FileDescriptor, RegularFile};
use crate::ipc::FdKind;

/// sendfile(2): "sendfile() will transfer at most 0x7ffff000 (2,147,479,552)
/// bytes, returning the number of bytes actually transferred."
const MOST: u64 = 0x7fff_f000;

pub fn sys_sendfile(out_fd: i32, in_fd: i32, offset: u64, count: u64) -> SyscallResult {
    let result = transfer(out_fd, in_fd, offset as *mut i64, count);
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

/// What the bytes are read from: the file, where they start, and whether the
/// read moves the file's access time.
struct Source<'a> {
    file: &'a RegularFile,
    start: u64,
    atime: bool,
}

impl Source<'_> {
    /// Fill `piece` from `at` bytes past the start. Fewer bytes only when the
    /// file became shorter.
    fn read(&self, at: u64, piece: &mut [u8]) -> Result<usize, i32> {
        let mut filled = 0;
        while filled < piece.len() {
            let from = at + filled as u64;
            let atime = self.atime && from == 0;
            let open = &self.file.open;
            match open.fs.read_atime(&open.node, self.start + from, &mut piece[filled..], atime) {
                Ok(0) => break,
                Ok(bytes) => filled += bytes,
                Err(error) => return Err(u64::from(error) as i32),
            }
        }
        Ok(filled)
    }
}

fn transfer(out_fd: i32, in_fd: i32, offset: *mut i64, count: u64) -> Result<u64, u64> {
    let given = if offset.is_null() { None } else { Some(copy_from_user(offset)?) };
    let input = super::metadata::io_entry(in_fd)?;
    let output = super::metadata::io_entry(out_fd)?;
    let file = match &input.kind {
        _ if !input.readable() => return Err(EBADF as u64),
        FdKind::RegularFile(file) => file,
        FdKind::PipeRead(_) | FdKind::FifoRead(..) | FdKind::FifoReadWrite(..) if given.is_some() => {
            return Err(ESPIPE as u64)
        }
        _ => return Err(EINVAL as u64),
    };
    if !output.writable() || is_directory(&output.kind) {
        return Err(EBADF as u64);
    }
    if given.is_some_and(|at| at < 0) || (count as i64) < 0 {
        return Err(EINVAL as u64);
    }
    if output.status_flags() & status_flags::O_APPEND != 0 && matches!(output.kind, FdKind::RegularFile(_)) {
        return Err(EINVAL as u64);
    }
    // The positions of the two files are never held together: another thread
    // may copy the other way.
    let start = match given {
        Some(at) => at as u64,
        None => *file.position.enter()?,
    };
    let size = file.open.fs.getattr(file.open.node.ino).map_err(u64::from)?.size;
    let len = count.min(MOST).min(size.saturating_sub(start));
    let source = Source { file, start, atime: input.updates_atime() };
    let sent = send(&output, &source, len)?;
    match given {
        Some(_) => copy_to_user(offset, &((start + sent) as i64))?,
        None => *file.position.enter()? = start + sent,
    }
    Ok(sent)
}

fn is_directory(kind: &FdKind) -> bool {
    matches!(
        kind,
        FdKind::Directory(_) | FdKind::DevfsDirectory { .. } | FdKind::DevptsDirectory { .. } | FdKind::ProcfsDirectory { .. }
    )
}

/// Send `len` bytes of `source`, and return how many went.
fn send(output: &FileDescriptor, source: &Source, len: u64) -> Result<u64, u64> {
    let nonblock = output.status_flags() & status_flags::O_NONBLOCK != 0;
    match &output.kind {
        FdKind::Socket(socket) => {
            let mut short = false;
            let sent = super::socket::socket_send_from(socket, len as usize, nonblock, |at, piece| {
                if source.read(at as u64, piece)? == piece.len() {
                    return Ok(());
                }
                short = true;
                Err(EIO)
            });
            if short { Ok(sent.unwrap_or(0) as u64) } else { sent.map(|bytes| bytes as u64).map_err(|error| error as u64) }
        }
        FdKind::RegularFile(file) => {
            let description = output.open_description();
            let (unprivileged, limit) = write_rules()?;
            pieces(source, len, |bytes, first| {
                super::handlers::write_regular_file(file, &description, unprivileged, limit, bytes, first)
            })
        }
        FdKind::PipeWrite(pipe) | FdKind::FifoWrite(_, pipe, _) | FdKind::FifoReadWrite(_, pipe, _) => {
            pieces(source, len, |bytes, _| match super::blocking_io::write_pipe(pipe, bytes, nonblock) {
                SyscallResult::Ok(sent) => Ok(sent),
                SyscallResult::Err(error) => Err(error),
            })
        }
        FdKind::Device(device) if device.terminal().is_none() => {
            pieces(source, len, |bytes, _| super::device_io::write(*device, bytes))
        }
        _ => Err(EINVAL as u64),
    }
}

/// Whether the caller's writes clear a file's set-ID bits, and its RLIMIT_FSIZE.
fn write_rules() -> Result<(bool, u64), u64> {
    let tid = crate::task::scheduler::current_thread_id().ok_or(EBADF as u64)?;
    let guard = crate::process::manager();
    let (_, process) = guard.as_ref().and_then(|manager| manager.find_process_by_thread(tid)).ok_or(EBADF as u64)?;
    Ok((
        !process.cred.has(crate::process::capability::FSETID),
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
