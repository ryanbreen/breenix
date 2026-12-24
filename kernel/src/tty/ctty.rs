//! Controlling-terminal ownership. PM serializes associations with process
//! rows; terminal control locks are leaves below PM. Signals are sent only
//! after releasing PM and all terminal locks.
use super::driver::TtyDevice;
use super::ioctl::Side;
use super::pty::PtyPair;
use crate::process::{Process, ProcessId, ProcessManager};
use crate::syscall::errno::{ENOTTY, ESRCH};
use crate::process::privilege::{self, Operation};
use alloc::sync::Arc;

/// A terminal a session can control: a virtual terminal (1-based; tty1 is
/// the console) or a pseudo-terminal.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TtyId {
    Vt(u8),
    Pty(u32),
}

impl TtyId {
    /// The console, tty1.
    pub const CONSOLE: TtyId = TtyId::Vt(1);
}

#[derive(Clone)]
pub enum TtyRef {
    Vt(Arc<TtyDevice>),
    Pty(Arc<PtyPair>),
}

#[derive(Clone, Copy, Debug)]
pub struct TermCtl {
    pub session: Option<ProcessId>,
    pub fg_pgrp: Option<ProcessId>,
}
impl TermCtl {
    pub const fn new() -> Self {
        Self {
            session: None,
            fg_pgrp: None,
        }
    }
    pub fn attach(&mut self, sid: ProcessId, pgid: ProcessId) {
        self.session = Some(sid);
        self.fg_pgrp = Some(pgid);
    }
    pub fn detach(&mut self) -> Option<ProcessId> {
        self.session = None;
        self.fg_pgrp.take()
    }
    pub fn set_fg(&mut self, pgid: ProcessId) {
        self.fg_pgrp = Some(pgid);
    }
}
impl TtyRef {
    pub fn id(&self) -> TtyId {
        match self {
            Self::Vt(t) => TtyId::Vt(t.vt() as u8),
            Self::Pty(p) => TtyId::Pty(p.pty_num),
        }
    }
    pub fn resolve(id: TtyId) -> Option<TtyRef> {
        match id {
            TtyId::Vt(n) => super::driver::vt(usize::from(n)).map(Self::Vt),
            TtyId::Pty(n) => super::pty::get(n).map(Self::Pty),
        }
    }
    pub fn session(&self) -> Option<ProcessId> {
        match self {
            Self::Vt(t) => t.get_session(),
            Self::Pty(p) => p.ctl.lock().session,
        }
    }
    pub fn fg_pgrp(&self) -> Option<ProcessId> {
        match self {
            Self::Vt(t) => t.get_foreground_pgrp().map(ProcessId::new),
            Self::Pty(p) => p.ctl.lock().fg_pgrp,
        }
    }
    pub fn termios(&self) -> super::termios::Termios {
        match self {
            Self::Vt(t) => t.get_termios(),
            Self::Pty(p) => p.termios_snapshot(),
        }
    }
}

pub fn inherit(child: &mut Process, parent: &Process) {
    child.sid = parent.sid;
    child.ctty = parent.ctty;
}

pub fn set_group_ctty(pm: &mut ProcessManager, group: u64, t: Option<TtyId>) {
    // Retained exited rows include a leader whose other threads still run.
    // They carry the same process metadata until the group is reaped.
    for (_, row) in pm.iter_processes_mut() {
        if row.thread_group_id.unwrap_or(row.id.as_u64()) == group {
            row.ctty = t;
        }
    }
}

pub fn acquire_on_open(t: TtyId, open_flags: u32) {
    todo!()
}

pub fn ioctl(t: &TtyRef, side: Side, request: u64, arg: u64) -> Result<i32, i32> {
    ioctl_with_access(t, side, request, arg, true)
}

pub fn ioctl_with_access(t: &TtyRef, side: Side, request: u64, arg: u64, readable: bool) -> Result<i32, i32> {
    todo!()
}

/// What an exit leaves for after descriptor retirement: the session it
/// controlled, and, when the process's last row exits, its group, whose
/// virtual-terminal modes and display the console resets.
pub struct LeaderExit {
    session: Option<SessionExit>,
    group: Option<u64>,
}

struct SessionExit;

/// Called before descriptor retirement in both exit paths, while PM is held.
/// Snapshot only: descriptors must close before terminal disassociation.
pub fn on_exit_locked(pm: &mut ProcessManager, pid: ProcessId) -> Option<LeaderExit> {
    let group = pm.thread_group_of(pid)?;
    // A leader's row can exit while its other threads still run. The process
    // exits only with its last live row.
    if pm.group_rows(group).any(|row| row.id != pid) {
        return None;
    }
    let session = leader_exit_locked(pm, group);
    Some(LeaderExit { session, group: Some(group) })
}

fn leader_exit_locked(pm: &mut ProcessManager, group: u64) -> Option<SessionExit> {
    todo!()
}

pub fn finish_exit(exit: LeaderExit) {
    if let Some(session) = exit.session {
        finish_session_exit(session);
    }
    if let Some(group) = exit.group {
        crate::syscall::handlers::console_owner_exited(group);
    }
}

fn finish_session_exit(exit: SessionExit) {
    todo!()
}

/// vhangup(2): revoke the caller's controlling terminal from the
/// descriptions open on it now (`tty::revoke`), the caller's own included, and
/// take the terminal from any other session that still names it, so their
/// processes cannot reopen it through /dev/tty. Root only. getty calls this before each login
/// prompt and then opens the line again.
pub fn vhangup() -> Result<(), i32> {
    privilege::require(Operation::TerminalHangup).map_err(|errno| errno as i32)?;
    let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
    let tty = {
        let mut guard = crate::process::manager();
        let pm = guard.as_mut().ok_or(ESRCH)?;
        let (sid, ctty) = pm.find_process_by_thread(tid).map(|(_, row)| (row.sid, row.ctty)).ok_or(ESRCH)?;
        let id = ctty.ok_or(ENOTTY)?;
        let tty = TtyRef::resolve(id).ok_or(ENOTTY)?;
        for (_, row) in pm.iter_processes_mut() {
            if row.ctty == Some(id) && row.sid != sid {
                row.ctty = None;
            }
        }
        tty
    };
    super::revoke::revoke(&tty);
    Ok(())
}

/// Called with neither PM nor a pair lock held, before removing the pair
/// from the allocator on the last master close.
pub fn hangup(t: TtyId) {
    let Some(tty) = TtyRef::resolve(t) else {
        return;
    };
    hangup_ref(&tty);
}

fn hangup_ref(tty: &TtyRef) {
    todo!()
}
