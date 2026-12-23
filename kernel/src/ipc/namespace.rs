//! The objects of one IPC namespace (ipc_namespaces(7)): System V message
//! queues, semaphore sets, and shared memory segments, and the names of POSIX
//! message queues. An identifier, a key, or a name finds only what its own
//! namespace holds.

use super::mqueue::{QueueNames, MQ_NAMES};
use super::sysv::msg::{Queues, SYSV_MSG};
use super::sysv::sem::{SemTable, SYSV_SEM};
use super::sysv::shm::{Segments, SYSV_SHM};
use crate::irq_safe_mutex::IrqSafeMutex;
use alloc::sync::Arc;

/// The tables of a created namespace. The initial one's are statics.
pub struct Tables {
    msg: IrqSafeMutex<Queues>,
    sem: IrqSafeMutex<SemTable>,
    shm: IrqSafeMutex<Segments>,
    names: IrqSafeMutex<QueueNames>,
}

impl Tables {
    pub fn new() -> Self {
        Self {
            msg: IrqSafeMutex::new(super::sysv::msg::EMPTY),
            sem: IrqSafeMutex::new(SemTable::EMPTY),
            shm: IrqSafeMutex::new(super::sysv::shm::EMPTY),
            names: IrqSafeMutex::new(QueueNames::new()),
        }
    }
}

/// The tables a process's calls use. It holds them, not the namespace, so a
/// call that outlives the namespace still finds them.
#[derive(Clone)]
pub struct Ipc(Option<Arc<Tables>>);

impl Ipc {
    pub const INITIAL: Self = Self(None);

    pub(crate) fn of(tables: Option<Arc<Tables>>) -> Self {
        Self(tables)
    }

    pub(crate) fn msg(&self) -> &IrqSafeMutex<Queues> {
        self.0.as_ref().map_or(&SYSV_MSG, |tables| &tables.msg)
    }

    pub(crate) fn sem(&self) -> &IrqSafeMutex<SemTable> {
        self.0.as_ref().map_or(&SYSV_SEM, |tables| &tables.sem)
    }

    pub(crate) fn shm(&self) -> &IrqSafeMutex<Segments> {
        self.0.as_ref().map_or(&SYSV_SHM, |tables| &tables.shm)
    }

    /// The names of the POSIX message queues.
    pub(crate) fn queues(&self) -> &IrqSafeMutex<QueueNames> {
        self.0.as_ref().map_or(&MQ_NAMES, |tables| &tables.names)
    }
}

/// The calling process's.
pub use crate::process::namespaces::current_ipc as current;
