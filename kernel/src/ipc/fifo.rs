//! FIFO (named pipe) implementation
//!
//! FIFOs are special files that provide pipe-like communication through a
//! filesystem path. They enable unrelated processes to communicate by
//! opening the same path.
//!
//! Key semantics:
//! - Opening for read blocks until a writer opens (unless O_NONBLOCK)
//! - Opening for write blocks until a reader opens (unless O_NONBLOCK)
//! - Once both ends are open, I/O works exactly like anonymous pipes
//! - FIFOs persist in the filesystem namespace until unlinked

use alloc::sync::{Arc, Weak};
use alloc::vec::Vec;
use spin::Mutex;

use super::pipe::{PipeBuffer, PipeUser};
use crate::arch_impl::traits::CpuOps;
use crate::syscall::errno::{EINTR, ENOMEM, ENXIO, ESRCH};

// Architecture-specific CPU type for interrupt control
#[cfg(target_arch = "x86_64")]
type Cpu = crate::arch_impl::x86_64::X86Cpu;
#[cfg(target_arch = "aarch64")]
type Cpu = crate::arch_impl::aarch64::Aarch64Cpu;

/// Global FIFO registry
pub static FIFO_REGISTRY: FifoRegistry = FifoRegistry::new();

/// A FIFO entry in the registry
pub struct FifoEntry {
    pub handle: Option<Arc<crate::fs::vfs::VNode>>,
    pub buffer: Option<Arc<Mutex<PipeBuffer>>>,
    pub readers: usize,
    pub writers: usize,
    /// The opens for reading that wait for a writer, and those for writing
    /// that wait for a reader. An open is on its list for exactly as long as
    /// it waits: the partner that completes it takes it off, whether or not it
    /// has run since, and whatever that partner does next.
    pub read_waiters: Vec<u64>,
    pub write_waiters: Vec<u64>,
}

impl FifoEntry {
    /// Create a new FIFO entry
    pub fn new() -> Self {
        FifoEntry {
            handle: None,
            buffer: None,
            readers: 0,
            writers: 0,
            read_waiters: Vec::new(),
            write_waiters: Vec::new(),
        }
    }

    /// Count an opener as a reader, a writer, or both, in the entry and in its
    /// `pipe`, and complete the opens that waited for one. Their threads are
    /// returned, to be woken once the entry is unlocked.
    fn join(&mut self, reads: bool, writes: bool, pipe: &Mutex<PipeBuffer>) -> [Vec<u64>; 2] {
        let mut pipe = pipe.lock();
        let mut completed = [Vec::new(), Vec::new()];
        if reads {
            self.readers += 1;
            pipe.add_reader();
            completed[0] = core::mem::take(&mut self.write_waiters);
        }
        if writes {
            self.writers += 1;
            pipe.add_writer();
            completed[1] = core::mem::take(&mut self.read_waiters);
        }
        completed
    }

    /// Get the pipe buffer, or create it for `user`: ENOMEM without memory, and
    /// past the user's hard limit too (open(2)).
    pub fn get_or_create_buffer(&mut self, user: PipeUser) -> Result<Arc<Mutex<PipeBuffer>>, i32> {
        if let Some(ref buffer) = self.buffer {
            Ok(buffer.clone())
        } else {
            // POSIX read(): an empty FIFO with no writer returns EOF (0),
            // including an O_NONBLOCK reader opened before the first writer.
            // Do not invent a writer reference to turn that EOF into EAGAIN.
            let pipe = PipeBuffer::try_new_zero_refs(user).map_err(|_| ENOMEM)?;
            let buffer = Arc::try_new(Mutex::new(pipe)).map_err(|_| ENOMEM)?;
            self.buffer = Some(buffer.clone());
            Ok(buffer)
        }
    }

    /// Remove a reader
    pub fn remove_reader(&mut self) {
        if self.readers > 0 {
            self.readers -= 1;
        }
        self.discard_unused_buffer();
    }

    /// Remove a writer
    pub fn remove_writer(&mut self) {
        if self.writers > 0 {
            self.writers -= 1;
        }
        self.discard_unused_buffer();
    }

    /// Last-close cleanup is a leaf under the entry lock, including under PM.
    /// Pending opens count as endpoints until abandoned or installed.
    fn discard_unused_buffer(&mut self) {
        if self.readers == 0 && self.writers == 0 {
            self.buffer = None;
        }
    }

    /// Remove thread from read waiters
    pub fn remove_read_waiter(&mut self, tid: u64) {
        self.read_waiters.retain(|&t| t != tid);
    }

    /// Remove thread from write waiters
    pub fn remove_write_waiter(&mut self, tid: u64) {
        self.write_waiters.retain(|&t| t != tid);
    }
}

/// Runtime pipe state, keyed by the held filesystem inode's incarnation.
/// Weak entries keep the table from pinning an unlinked inode after last close.
/// The lock sleeps, since an open walks every FIFO that is open and nothing caps
/// them; only open(2) takes it.
pub struct FifoRegistry {
    fifos: spin::Once<crate::sync::SleepLock<Vec<((usize, u64, u64), Weak<Mutex<FifoEntry>>)>>>,
}
impl FifoRegistry {
    pub const fn new() -> Self {
        Self {
            fifos: spin::Once::new(),
        }
    }
    pub fn get_or_create(
        &self,
        handle: Arc<crate::fs::vfs::VNode>,
    ) -> Result<Arc<Mutex<FifoEntry>>, i32> {
        let key = (handle.mount, handle.ino, handle.incarnation);
        let mut fifos = self.fifos.call_once(|| crate::sync::SleepLock::new(Vec::new())).lock();
        fifos.retain(|(_, entry)| entry.strong_count() != 0);
        if let Some(entry) = fifos
            .iter()
            .find_map(|(held, entry)| (*held == key).then(|| entry.upgrade()).flatten())
        {
            return Ok(entry);
        }
        fifos.try_reserve(1).map_err(|_| 12)?;
        let mut entry = FifoEntry::new();
        entry.handle = Some(handle);
        let entry = Arc::try_new(Mutex::new(entry)).map_err(|_| 12)?;
        fifos.push((key, Arc::downgrade(&entry)));
        Ok(entry)
    }
}

/// Result of opening a FIFO
pub enum FifoOpenResult {
    Ready(Arc<Mutex<PipeBuffer>>),
    /// The open is counted, and waits for its partner (`recheck_fifo_open`).
    Block,
    Error(i32),
}

/// Open the read end (POSIX open of a FIFO): at once with O_NONBLOCK or with
/// a writer, and otherwise `Block` until one opens.
pub fn open_fifo_read(entry_arc: &Arc<Mutex<FifoEntry>>, user: PipeUser, nonblock: bool) -> FifoOpenResult {
    open(entry_arc, user, true, false, nonblock)
}

/// Open the write end: at once with a reader, and otherwise ENXIO with
/// O_NONBLOCK or `Block` until one opens.
pub fn open_fifo_write(entry_arc: &Arc<Mutex<FifoEntry>>, user: PipeUser, nonblock: bool) -> FifoOpenResult {
    open(entry_arc, user, false, true, nonblock)
}

/// Open both ends, which never waits (fifo(7); POSIX leaves it undefined).
pub fn open_fifo_readwrite(entry_arc: &Arc<Mutex<FifoEntry>>, user: PipeUser) -> FifoOpenResult {
    open(entry_arc, user, true, true, false)
}

/// Open a FIFO for reading, writing, or both; `user` pays for its pipe if none
/// has it open. `Ready` and `Block` have counted the open; `Error` has changed
/// nothing.
fn open(
    entry_arc: &Arc<Mutex<FifoEntry>>,
    user: PipeUser,
    reads: bool,
    writes: bool,
    nonblock: bool,
) -> FifoOpenResult {
    let me = crate::task::scheduler::current_thread_id();
    let opened = Cpu::without_interrupts(|| {
        let mut entry = entry_arc.lock();
        // An open of both ends is its own partner.
        let alone = match (reads, writes) {
            (true, false) => entry.writers == 0,
            (false, true) => entry.readers == 0,
            _ => false,
        };
        if alone && writes && nonblock {
            return Err(ENXIO);
        }
        let buffer = entry.get_or_create_buffer(user)?;
        let waits = alone && !nonblock;
        if waits {
            let list = if writes { &mut entry.write_waiters } else { &mut entry.read_waiters };
            let listed = me.ok_or(ESRCH).and_then(|me| {
                list.try_reserve(1).map_err(|_| ENOMEM)?;
                crate::task::fallible::push_reserved(list, me);
                Ok(())
            });
            if let Err(errno) = listed {
                entry.discard_unused_buffer();
                return Err(errno);
            }
        }
        let completed = entry.join(reads, writes, &buffer);
        Ok((buffer, waits, completed))
    });
    let (buffer, waits, completed) = match opened {
        Ok(opened) => opened,
        Err(errno) => return FifoOpenResult::Error(errno),
    };
    // With the entry unlocked, since a wake takes the scheduler's lock.
    for tid in completed.into_iter().flatten() {
        crate::task::scheduler::unblock_thread(tid);
    }
    if waits {
        FifoOpenResult::Block
    } else {
        FifoOpenResult::Ready(buffer)
    }
}

/// Look again at the calling thread's open that returned `Block`: `Ready` once
/// a partner has completed it, and until then `Block`, for a wake that came
/// from elsewhere. The open stays counted whatever this returns.
pub fn recheck_fifo_open(entry_arc: &Arc<Mutex<FifoEntry>>, for_write: bool) -> FifoOpenResult {
    let Some(me) = crate::task::scheduler::current_thread_id() else {
        return FifoOpenResult::Error(ESRCH);
    };
    Cpu::without_interrupts(|| {
        let entry = entry_arc.lock();
        let waiting = if for_write { &entry.write_waiters } else { &entry.read_waiters };
        match &entry.buffer {
            _ if waiting.contains(&me) => FifoOpenResult::Block,
            Some(buffer) => FifoOpenResult::Ready(buffer.clone()),
            // The buffer lasts as long as this open is counted, so the
            // process's exit has given the open back (`PendingFifoOpen`).
            None => FifoOpenResult::Error(EINTR),
        }
    })
}

/// A FIFO open that holds the reader or writer reference it took in
/// `open_fifo_read`/`open_fifo_write` but has no descriptor yet: it is
/// waiting for the other end, or about to install its descriptor.
///
/// A blocked opener is recorded on its process row
/// (`Process::pending_fifo_opens`) for as long as it waits, because a
/// SIGKILL terminates a parked thread without returning through the open;
/// `process::exit_process_and_retire` then gives the reference back. Exactly
/// one side releases it: whoever takes the record off the row under
/// PROCESS_MANAGER, the opener before it installs its descriptor or abandons
/// the open, or the exit. A missing record means the exit already did.
pub struct PendingFifoOpen {
    /// The opening thread, registered as a waiter on the entry.
    pub tid: u64,
    pub entry: Arc<Mutex<FifoEntry>>,
    pub for_write: bool,
}

/// Give back the reference an open took when it ends without a descriptor:
/// interrupted by a signal, killed while it waited, or refused a descriptor.
/// Without this the abandoned opener stays counted: a reader that later opens
/// sees a writer that will never write and blocks in read() instead of
/// reading EOF.
///
/// Must not be called with PROCESS_MANAGER held: the close notifications are
/// delivered inline.
pub fn abandon_fifo_open(open: &PendingFifoOpen) {
    let buffer = Cpu::without_interrupts(|| {
        let mut entry = open.entry.lock();
        // Retain the old generation before last-close discards the entry's Arc,
        // so the abandoned open still releases its pipe count and notifications.
        let buffer = entry.buffer.clone();
        if open.for_write {
            entry.remove_write_waiter(open.tid);
            entry.remove_writer();
        } else {
            entry.remove_read_waiter(open.tid);
            entry.remove_reader();
        }
        buffer
    });
    if let Some(buffer) = buffer {
        if open.for_write {
            let notifications = buffer.lock().close_write();
            notifications.deliver();
        } else {
            let notifications = buffer.lock().close_read();
            notifications.deliver();
        }
    }
}

/// Close a FIFO read end
pub fn close_fifo_read(entry: &Arc<Mutex<FifoEntry>>) {
    entry.lock().remove_reader();
}

/// Close the write end of the original FIFO, even after unlink/recreation.
pub fn close_fifo_write(entry: &Arc<Mutex<FifoEntry>>) {
    entry.lock().remove_writer();
}
