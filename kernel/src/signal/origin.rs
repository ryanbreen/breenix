//! What a signal says of its sender, before it is known who reads it.
//!
//! The kernel knows the sender by its `ProcessId` and its `Kuid`. si_pid and si_uid
//! are the numbers that the receiver's namespaces have for them (`process::pid_ns`,
//! `process::user_ns`), and are fixed as the signal is sent: the sender can have
//! ended by the time that it is delivered.

use super::types::SigInfo;
use crate::fs::attrs::Kuid;
use crate::process::process::Process;
use crate::process::ProcessId;

#[derive(Clone, Copy)]
pub enum Origin {
    /// No process sent it, or its sender wrote the siginfo itself (sigqueue(3)).
    Given(SigInfo),
    /// Process `process` of the real user `user`, with what else the siginfo has: the
    /// status of a child (`child`), or the value of a message queue's notification,
    /// its registration's sigev_value.
    From { code: i32, process: ProcessId, user: Kuid, word: u64 },
}

impl Origin {
    /// SIGCHLD for `child`: `code` is a CLD_* value and `status` the exit status or
    /// the signal.
    pub fn child(code: i32, child: &Process, status: i32) -> Self {
        Self::From { code, process: child.id, user: child.cred.uid, word: status as u32 as u64 }
    }

    pub fn code(&self) -> i32 {
        match self {
            Self::Given(info) => info.code,
            Self::From { code, .. } => *code,
        }
    }

    /// The siginfo of it that `reader` is given.
    pub fn read_by(&self, reader: &Process) -> SigInfo {
        match *self {
            Self::Given(info) => info,
            Self::From { code, process, user, word } => {
                let (pid, uid) = (reader.pid_ns.number(process), reader.cred.user_ns.uid(user));
                SigInfo::from_process(code, pid as u32, uid, word)
            }
        }
    }
}

impl From<SigInfo> for Origin {
    fn from(info: SigInfo) -> Self {
        Self::Given(info)
    }
}
