//! One loop device's requests, handed to the thread that owns its file.
//!
//! The file's I/O takes the outer filesystem's locks and can wait for its
//! writeback. A caller here can hold the inner filesystem's locks, so it
//! waits for the worker to finish rather than calling the outer filesystem
//! under them. One request is in progress at a time. The caller lends the
//! worker its buffer, so it does not return before the worker is done with
//! it, not even for a kill. A kill that came in the middle would leave the
//! device's turn taken for good, so it waits for the request (`KillCustody`).

use super::loops::{now_ns, pause};
use super::{stacked, BlockError};
use crate::fs::vfs::held_names::HeldName;
use crate::sync::{Progress, SleepLock, SpinLock};
use crate::task::park::Paging;
use crate::task::thread::KillCustody;
use alloc::sync::Arc;

/// The file behind a loop device. Only the worker calls it, and the worker
/// drops it. A call that finds no memory (`OutOfMemory`) is made again.
pub trait Backing: Send {
    /// Fill `buf` from `offset`; an error if the file ends first.
    fn read(&self, offset: u64, buf: &mut [u8]) -> Result<(), BlockError>;
    fn write(&self, offset: u64, data: &[u8]) -> Result<(), BlockError>;
    /// fsync(2).
    fn sync(&self) -> Result<(), BlockError>;
    /// The file's length in bytes.
    fn size(&self) -> Result<u64, BlockError>;
    /// Whether the file is root's and its mode lets no other user open it.
    fn private(&self) -> Result<bool, BlockError>;
    /// Whether another descriptor can write the file.
    fn written_elsewhere(&self) -> Result<bool, BlockError>;
    /// The name it was opened by, which follows a rename.
    fn name(&self) -> Option<Arc<HeldName>>;
}

#[derive(Clone, Copy)]
enum Request {
    /// `patient`: made again while it finds no memory (`patiently`). One that
    /// is not is swap's, and is served from what is set aside (`Paging`).
    Read { offset: u64, data: *mut u8, len: usize, patient: bool },
    Write { offset: u64, data: *const u8, len: usize, patient: bool },
    Sync { patient: bool },
    Size,
    Private,
    WrittenElsewhere,
    Stop,
}

// SAFETY: the pointers are to a buffer the caller lends until `call` returns,
// which is after the worker's reply.
unsafe impl Send for Request {}

struct State {
    request: Option<Request>,
    reply: Option<Result<u64, BlockError>>,
    /// The worker takes no more requests.
    stopped: bool,
}

pub struct Channel {
    turn: SleepLock<()>,
    state: SpinLock<State>,
    posted: Progress,
    replied: Progress,
}

/// The most bytes written since the last sync. The worker's writes pass the
/// dirty limit (`stacked`), so past this it syncs the file itself.
const MOST_UNSYNCED: u64 = 8 << 20;

/// The same for swap's writes. There can be no memory for their sync but what
/// is set aside for swap, and a filesystem's commit needs some for the metadata
/// of what was written since the last.
const MOST_UNSYNCED_SWAP: u64 = 1 << 20;

/// How long a call to the file is made again while it finds no memory. The
/// filesystem on the device fails for good on a write error, and a shortage
/// passes. It is not waited for without end, as that filesystem's own dirty
/// pages can be what holds the memory.
const PATIENCE_NS: u64 = 30_000_000_000;

fn patiently<T>(mut call: impl FnMut() -> Result<T, BlockError>) -> Result<T, BlockError> {
    let mut until = None;
    loop {
        let result = call();
        if !matches!(result, Err(BlockError::OutOfMemory)) {
            return result;
        }
        let now = now_ns();
        if now >= *until.get_or_insert(now.saturating_add(PATIENCE_NS)) {
            return result;
        }
        pause();
    }
}

impl Channel {
    pub fn new() -> Self {
        Self {
            turn: SleepLock::new(()),
            state: SpinLock::new(State { request: None, reply: None, stopped: false }),
            posted: Progress::new(),
            replied: Progress::new(),
        }
    }

    /// Without `patient`, a request that finds no memory is answered with that
    /// at once, for a caller that makes it again itself.
    pub fn read(&self, offset: u64, buf: &mut [u8], patient: bool) -> Result<(), BlockError> {
        self.call(Request::Read { offset, data: buf.as_mut_ptr(), len: buf.len(), patient }).map(|_| ())
    }

    pub fn write(&self, offset: u64, data: &[u8], patient: bool) -> Result<(), BlockError> {
        self.call(Request::Write { offset, data: data.as_ptr(), len: data.len(), patient }).map(|_| ())
    }

    pub fn sync(&self, patient: bool) -> Result<(), BlockError> {
        self.call(Request::Sync { patient }).map(|_| ())
    }

    pub fn size(&self) -> Result<u64, BlockError> {
        self.call(Request::Size)
    }

    pub fn private(&self) -> Result<bool, BlockError> {
        self.call(Request::Private).map(|private| private != 0)
    }

    pub fn written_elsewhere(&self) -> Result<bool, BlockError> {
        self.call(Request::WrittenElsewhere).map(|written| written != 0)
    }

    /// End the worker. When this returns the file is closed, and synced unless
    /// it says otherwise.
    pub fn stop(&self) -> Result<(), BlockError> {
        self.call(Request::Stop).map(|_| ())
    }

    /// Have the worker look at `idle` again. From a close, which can hold
    /// PROCESS_MANAGER, so the wake does not enter the scheduler.
    pub fn nudge(&self) {
        self.posted.advance_deferred();
    }

    fn call(&self, request: Request) -> Result<u64, BlockError> {
        // A syscall has this protection already, and a page fault does not. So
        // a caller that a kill took first is in a fault, and is not to run on.
        let Some(_custody) = KillCustody::try_enter() else {
            return Err(BlockError::KillClaimed);
        };
        let _turn = self.turn.lock();
        {
            let mut state = self.state.lock();
            if state.stopped {
                return Err(BlockError::DeviceNotReady);
            }
            state.request = Some(request);
        }
        self.posted.advance();
        loop {
            let seen = self.replied.seq();
            if let Some(reply) = self.state.lock().reply.take() {
                return reply;
            }
            self.replied.wait_moved(seen);
        }
    }

    fn reply(&self, reply: Result<u64, BlockError>) {
        self.state.lock().reply = Some(reply);
        self.replied.advance();
    }

    /// The worker: serve requests from `file` until a stop, or until `idle`
    /// says that the device has had its last user. `token` names this thread.
    /// The file is closed on the way out, synced if it was written since the
    /// last sync, before a stop is answered.
    pub fn serve(&self, file: impl Backing, token: usize, idle: impl Fn() -> bool) {
        // Without the memory to be known as a worker, a write could deadlock:
        // answer the first request with that, and end.
        let worker = stacked::Worker::enter(token);
        let mut writes = Unsynced::default();
        let stopping = loop {
            let seen = self.posted.seq();
            let request = {
                let mut state = self.state.lock();
                let request = state.request.take();
                if request.is_none() && idle() {
                    state.stopped = true;
                    break false;
                }
                state.stopped = matches!(request, Some(Request::Stop)) || worker.is_err() && request.is_some();
                request
            };
            let Some(request) = request else {
                self.posted.wait_moved(seen);
                continue;
            };
            if let Err(error) = &worker {
                self.reply(Err(*error));
                return;
            }
            let reply = match request {
                Request::Read { offset, data, len, patient } => {
                    // SAFETY: the caller lent `len` bytes for writing and waits for the reply.
                    let buf = unsafe { core::slice::from_raw_parts_mut(data, len) };
                    let mut read = || file.read(offset, buf);
                    let _paging = (!patient).then(Paging::new);
                    if patient { patiently(read) } else { read() }.map(|()| 0)
                }
                Request::Write { offset, data, len, patient } => {
                    // SAFETY: the caller lent `len` bytes and waits for the reply.
                    let data = unsafe { core::slice::from_raw_parts(data, len) };
                    let _paging = (!patient).then(Paging::new);
                    writes.write(&file, offset, data, patient).map(|()| 0)
                }
                Request::Sync { patient } => {
                    let _paging = (!patient).then(Paging::new);
                    writes.sync(&file, patient).map(|()| 0)
                }
                Request::Size => patiently(|| file.size()),
                Request::Private => patiently(|| file.private()).map(u64::from),
                Request::WrittenElsewhere => file.written_elsewhere().map(u64::from),
                Request::Stop => break true,
            };
            self.reply(reply);
        };
        // After the last close there is no one to tell of an error: a user who
        // wanted to know has flushed.
        let synced = writes.end(&file);
        drop(file);
        drop(worker);
        if stopping {
            self.reply(synced.map(|()| 0));
        }
    }
}

/// What the file has not been synced since.
#[derive(Default)]
struct Unsynced {
    /// Only a sync that worked makes this 0.
    bytes: u64,
    /// A sync that `write` made failed. The writer whose turn it was got the error
    /// for bytes that others wrote before, and a sync after it can work without
    /// them. So the next flush says it, or else the detach.
    unsaid: Option<BlockError>,
    /// The next flush reports it too: a caller that kept a failed write's
    /// error to itself still learns that some of its data is missing.
    failed: Option<BlockError>,
}

impl Unsynced {
    fn write(&mut self, file: &impl Backing, offset: u64, data: &[u8], patient: bool) -> Result<(), BlockError> {
        let call = |once: &dyn Fn() -> Result<(), BlockError>| if patient { patiently(once) } else { once() };
        // A caller that is not patient makes a write that found no memory again,
        // so no data is missing.
        let again = |result| !patient && result == Err(BlockError::OutOfMemory);
        let mut result = Ok(());
        // Before the write, not after the last one: that one is done, and swap
        // has its page's frame back, though this finds no memory. No more is
        // written until it does.
        if self.bytes >= if patient { MOST_UNSYNCED } else { MOST_UNSYNCED_SWAP } {
            result = call(&|| file.sync());
            match result {
                Ok(()) => self.bytes = 0,
                Err(error) if !again(result) => self.unsaid = Some(error),
                Err(_) => {}
            }
        }
        if result.is_ok() {
            result = call(&|| file.write(offset, data));
            self.bytes += data.len() as u64;
        }
        if let Err(error) = result {
            if !again(result) {
                self.failed = Some(error);
            }
        }
        result
    }

    fn sync(&mut self, file: &impl Backing, patient: bool) -> Result<(), BlockError> {
        let result = if patient { patiently(|| file.sync()) } else { file.sync() };
        if result.is_ok() {
            self.bytes = 0;
        }
        let failed = self.failed.take();
        self.unsaid.take().or(failed).map_or(result, Err)
    }

    /// The last sync, for a detach. A file that was not written is not synced, as
    /// a sync can wait for a thaw.
    fn end(self, file: &impl Backing) -> Result<(), BlockError> {
        let result = if self.bytes != 0 { patiently(|| file.sync()) } else { Ok(()) };
        self.unsaid.map_or(result, Err)
    }
}
