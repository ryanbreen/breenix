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

use super::pipe::PipeBuffer;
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
    pub read_waiters: Vec<u64>,
    pub write_waiters: Vec<u64>,
    /// How many opens there have been for reading and for writing. A blocked
    /// open compares the other end's count, so that a partner that has already
    /// closed again still completes it.
    read_opens: u64,
    write_opens: u64,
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
            read_opens: 0,
            write_opens: 0,
        }
    }

    /// The openers now at the end `for_write` names, and its opens so far.
    fn end(&self, for_write: bool) -> (usize, u64) {
        if for_write {
            (self.writers, self.write_opens)
        } else {
            (self.readers, self.read_opens)
        }
    }

    /// Count an open of one end, in the entry and in its pipe buffer; the
    /// threads that waited for that end are returned for the caller to wake
    /// once the entry is unlocked. Both counts change under the entry's lock,
    /// so a partner that sees the end open can use the pipe at once.
    fn open_end(&mut self, for_write: bool, buffer: &Mutex<PipeBuffer>) -> Vec<u64> {
        if for_write {
            self.writers += 1;
            self.write_opens += 1;
            buffer.lock().add_writer();
            core::mem::take(&mut self.read_waiters)
        } else {
            self.readers += 1;
            self.read_opens += 1;
            buffer.lock().add_reader();
            core::mem::take(&mut self.write_waiters)
        }
    }

    /// Register `tid`, which opens the end `for_write` names, to be woken
    /// when the other end opens: ENOMEM with no memory for it.
    fn wait_for_partner(&mut self, for_write: bool, tid: u64) -> Result<(), i32> {
        let waiters = if for_write { &mut self.write_waiters } else { &mut self.read_waiters };
        waiters.try_reserve(1).map_err(|_| ENOMEM)?;
        if for_write {
            self.add_write_waiter(tid);
        } else {
            self.add_read_waiter(tid);
        }
        Ok(())
    }

    fn stop_waiting(&mut self, for_write: bool, tid: u64) {
        if for_write {
            self.remove_write_waiter(tid);
        } else {
            self.remove_read_waiter(tid);
        }
    }

    /// Get or create the pipe buffer
    pub fn get_or_create_buffer(&mut self) -> Result<Arc<Mutex<PipeBuffer>>, i32> {
        if let Some(ref buffer) = self.buffer {
            Ok(buffer.clone())
        } else {
            // POSIX read(): an empty FIFO with no writer returns EOF (0),
            // including an O_NONBLOCK reader opened before the first writer.
            // Do not invent a writer reference to turn that EOF into EAGAIN.
            let buffer =
                Arc::try_new(Mutex::new(PipeBuffer::try_new_zero_refs()?)).map_err(|_| 12)?;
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

    /// Add current thread as waiting for read
    pub fn add_read_waiter(&mut self, tid: u64) {
        if !self.read_waiters.contains(&tid) {
            self.read_waiters.push(tid);
        }
    }

    /// Add current thread as waiting for write
    pub fn add_write_waiter(&mut self, tid: u64) {
        if !self.write_waiters.contains(&tid) {
            self.write_waiters.push(tid);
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
pub struct FifoRegistry {
    fifos: crate::irq_safe_mutex::IrqSafeMutex<
        Vec<((usize, u64, u64), Weak<Mutex<FifoEntry>>)>,
    >,
}
impl FifoRegistry {
    pub const fn new() -> Self {
        Self {
            fifos: crate::irq_safe_mutex::IrqSafeMutex::new(Vec::new()),
        }
    }
    pub fn get_or_create(
        &self,
        handle: Arc<crate::fs::vfs::VNode>,
    ) -> Result<Arc<Mutex<FifoEntry>>, i32> {
        let key = (handle.mount, handle.ino, handle.incarnation);
        let mut fifos = self.fifos.lock();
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
    /// The value the caller gives back to `recheck_fifo_open`.
    Block(u64),
    Error(i32),
}

/// Open the read end (POSIX open of a FIFO): at once with O_NONBLOCK or with
/// a writer, and otherwise `Block` until one opens.
pub fn open_fifo_read(entry_arc: &Arc<Mutex<FifoEntry>>, nonblock: bool) -> FifoOpenResult {
    open_one_end(entry_arc, false, nonblock)
}

/// Open the write end: at once with a reader, and otherwise ENXIO with
/// O_NONBLOCK or `Block` until one opens.
pub fn open_fifo_write(entry_arc: &Arc<Mutex<FifoEntry>>, nonblock: bool) -> FifoOpenResult {
    open_one_end(entry_arc, true, nonblock)
}

/// `Ready` and `Block` have counted the open; `Error` has changed nothing.
fn open_one_end(entry_arc: &Arc<Mutex<FifoEntry>>, for_write: bool, nonblock: bool) -> FifoOpenResult {
    let me = crate::task::scheduler::current_thread_id();
    let opened = Cpu::without_interrupts(|| {
        let mut entry = entry_arc.lock();
        let (partners, partner_opens) = entry.end(!for_write);
        if for_write && nonblock && partners == 0 {
            return Err(ENXIO);
        }
        // The value to wait on. Registering and making the buffer can each
        // fail, so both come before anything is counted.
        let waiting = (!nonblock && partners == 0).then_some(partner_opens);
        if waiting.is_some() {
            entry.wait_for_partner(for_write, me.ok_or(ESRCH)?)?;
        }
        let buffer = match entry.get_or_create_buffer() {
            Ok(buffer) => buffer,
            Err(errno) => {
                if let Some(tid) = me {
                    entry.stop_waiting(for_write, tid);
                }
                return Err(errno);
            }
        };
        let partners = entry.open_end(for_write, &buffer);
        Ok((buffer, waiting, partners))
    });
    match opened {
        Err(errno) => FifoOpenResult::Error(errno),
        Ok((buffer, waiting, partners)) => {
            wake(partners);
            waiting.map_or(FifoOpenResult::Ready(buffer), FifoOpenResult::Block)
        }
    }
}

/// Open both ends, which never waits (fifo(7); POSIX leaves it undefined).
pub fn open_fifo_readwrite(entry_arc: &Arc<Mutex<FifoEntry>>) -> FifoOpenResult {
    let opened = Cpu::without_interrupts(|| {
        let mut entry = entry_arc.lock();
        let buffer = entry.get_or_create_buffer()?;
        let writers = entry.open_end(false, &buffer);
        let readers = entry.open_end(true, &buffer);
        Ok((buffer, writers, readers))
    });
    match opened {
        Err(errno) => FifoOpenResult::Error(errno),
        Ok((buffer, writers, readers)) => {
            wake(writers);
            wake(readers);
            FifoOpenResult::Ready(buffer)
        }
    }
}

/// Look again at an open that returned `Block(seen)`: `Ready` once the other
/// end is open, or has been opened since, whether or not it still is.
/// Otherwise the calling thread is registered again and `Block` returned.
/// The open stays counted whatever this returns.
pub fn recheck_fifo_open(
    entry_arc: &Arc<Mutex<FifoEntry>>,
    for_write: bool,
    seen: u64,
) -> FifoOpenResult {
    let Some(me) = crate::task::scheduler::current_thread_id() else {
        return FifoOpenResult::Error(ESRCH);
    };
    Cpu::without_interrupts(|| {
        let mut entry = entry_arc.lock();
        // The buffer lasts as long as this open is counted, so without one the
        // process's exit has already given the open back (`PendingFifoOpen`).
        let Some(buffer) = entry.buffer.clone() else {
            return FifoOpenResult::Error(EINTR);
        };
        let (partners, partner_opens) = entry.end(!for_write);
        if partners > 0 || partner_opens != seen {
            entry.stop_waiting(for_write, me);
            return FifoOpenResult::Ready(buffer);
        }
        match entry.wait_for_partner(for_write, me) {
            Ok(()) => FifoOpenResult::Block(seen),
            Err(errno) => FifoOpenResult::Error(errno),
        }
    })
}

/// Wake the opens that waited for an end that has now opened. Called with the
/// entry unlocked, since a wake takes the scheduler's lock.
fn wake(waiters: Vec<u64>) {
    for tid in waiters {
        crate::task::scheduler::unblock_thread(tid);
    }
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
