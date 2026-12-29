//! Controlling-terminal ownership. PM serializes associations with process
//! rows; terminal control locks are leaves below PM. Signals are sent only
//! after releasing PM and all terminal locks.
use super::driver::TtyDevice;
use super::ioctl::{Side, TIOCGSID, TIOCNOTTY};
use super::pty::PtyPair;
use crate::process::{Process, ProcessId, ProcessManager};
use crate::process::privilege::{self, Operation};
use crate::signal::constants::{SIGCONT, SIGHUP};
use crate::syscall::errno::{EFAULT, EIO, ENOTTY, EPERM, ESRCH};
use crate::syscall::signal::{signal_pgrp_from_kernel, signal_process_from_kernel};
use crate::syscall::userptr::copy_to_user;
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
    /// Whether this is a pseudo-terminal whose master has closed. It never
    /// opens again, and no session may take it.
    pub fn hung_up(&self) -> bool {
        matches!(self, Self::Pty(p) if p.master_closed())
    }
    /// Give the terminal to session `sid`, group `pgid` in the foreground.
    /// The caller holds PM, as for `detach`.
    fn attach(&self, sid: ProcessId, pgid: ProcessId) {
        match self {
            Self::Vt(t) => {
                t.set_session(Some(sid));
                t.set_foreground_pgrp(pgid.as_u64());
            }
            Self::Pty(p) => p.ctl.lock().attach(sid, pgid),
        }
    }
    /// Leave the terminal without a session. Returns its foreground group.
    fn detach(&self) -> Option<ProcessId> {
        match self {
            Self::Vt(t) => {
                t.set_session(None);
                t.clear_foreground_pgrp()
            }
            Self::Pty(p) => p.ctl.lock().detach(),
        }
    }
}

/// The times of the caller's controlling terminal.
pub fn times() -> Option<super::times::Shown> {
    let id = crate::process::with_process_manager(|pm| Caller::find(pm).ok()?.ctty)??;
    match TtyRef::resolve(id)? {
        TtyRef::Vt(terminal) => super::times::vt(terminal.vt()).map(super::times::Times::shown),
        TtyRef::Pty(pair) => Some(pair.times.shown()),
    }
}

/// The calling process, as the terminal requests see it.
pub(super) struct Caller {
    /// Its thread group's ID, which is its process ID.
    group: u64,
    pub sid: ProcessId,
    pub pgid: ProcessId,
    pub ctty: Option<TtyId>,
}

impl Caller {
    pub fn find(pm: &ProcessManager) -> Result<Self, i32> {
        let tid = crate::task::scheduler::current_thread_id().ok_or(ESRCH)?;
        let (pid, row) = pm.find_process_by_thread(tid).ok_or(ESRCH)?;
        Ok(Self {
            group: row.thread_group_id.unwrap_or(pid.as_u64()),
            sid: row.sid,
            pgid: row.pgid,
            ctty: row.ctty,
        })
    }

    fn leads_session(&self) -> bool {
        self.sid.as_u64() == self.group
    }

    /// Whether the caller leads the session that `t` controls. `Ok(false)` says
    /// that it may take `t`: it leads a session that has no controlling terminal
    /// (POSIX.1-2024 11.1.3).
    fn controls(&self, t: &TtyRef) -> Result<bool, i32> {
        match self.ctty {
            // Asked under PM: a master that closes later finds the new session,
            // because its hangup takes PM after marking the pair.
            _ if t.hung_up() => Err(EIO),
            _ if !self.leads_session() => Err(EPERM),
            None => Ok(false),
            Some(id) if id == t.id() => Ok(true),
            Some(_) => Err(EPERM),
        }
    }
}

/// Run `change` on the process table for the calling process. It returns the
/// foreground group of a terminal it took from a session, and that group is hung
/// up once the table is released.
fn as_caller(change: impl FnOnce(&mut ProcessManager, &Caller) -> Result<Option<ProcessId>, i32>) -> Result<(), i32> {
    let left = {
        let mut guard = crate::process::manager();
        let pm = guard.as_mut().ok_or(ESRCH)?;
        let caller = Caller::find(pm)?;
        change(pm, &caller)?
    };
    hang_up_group(left);
    Ok(())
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

/// Make `t` the controlling terminal of the session `caller` leads, for every
/// process in it (credentials(7)), the caller's group in the foreground. EPERM
/// while another session has `t`, unless `steal` takes it from that one.
///
/// Returns the foreground group of a session whose leader has exited but has not
/// reached `finish_exit` yet. That exit's parent can already have seen it, so the
/// terminal is free (POSIX _exit), and the group is due its signals.
fn acquire(pm: &mut ProcessManager, t: &TtyRef, caller: &Caller, steal: bool) -> Result<Option<ProcessId>, i32> {
    let left = match t.session() {
        None => None,
        Some(sid) if pm.group_rows(sid.as_u64()).next().is_none() => disassociate(pm, t),
        Some(_) if steal => {
            disassociate(pm, t);
            None
        }
        Some(_) => return Err(EPERM),
    };
    t.attach(caller.sid, caller.pgid);
    for (_, row) in pm.iter_processes_mut() {
        if row.sid == caller.sid {
            row.ctty = Some(t.id());
        }
    }
    Ok(left)
}

/// Take `t` from its session: no process has it as its controlling terminal
/// afterwards. Returns the group that was in the foreground.
fn disassociate(pm: &mut ProcessManager, t: &TtyRef) -> Option<ProcessId> {
    let id = t.id();
    for (_, row) in pm.iter_processes_mut() {
        if row.ctty == Some(id) {
            row.ctty = None;
        }
    }
    t.detach()
}

/// SIGHUP, and SIGCONT so that a stopped process acts on it, to the group a
/// lost terminal had in the foreground.
fn hang_up_group(foreground: Option<ProcessId>) {
    if let Some(pgid) = foreground {
        signal_pgrp_from_kernel(pgid, SIGHUP);
        signal_pgrp_from_kernel(pgid, SIGCONT);
    }
}

/// An open of `t` with `open_flags` succeeded. POSIX leaves open to say when it
/// allocates a controlling terminal: here, when a session leader without one
/// opens a terminal no session has, for reading and without O_NOCTTY. A
/// descriptor that cannot read gives no terminal, as in `take`.
pub fn acquire_on_open(t: &TtyRef, open_flags: u32) {
    use crate::ipc::fd::status_flags::{O_ACCMODE, O_WRONLY};
    const O_NOCTTY: u32 = 0o400;
    if open_flags & O_NOCTTY != 0 || open_flags & O_ACCMODE == O_WRONLY {
        return;
    }
    // A refusal leaves the open as it is, without a controlling terminal.
    let _ = as_caller(|pm, caller| if caller.controls(t)? { Ok(None) } else { acquire(pm, t, caller, false) });
}

/// TIOCSCTTY (ioctl_tty(2)), which succeeds again for the leader that has `t`
/// from its open. `readable` says whether the descriptor is open for reading.
/// Two things need root: an argument of 1, which takes `t` from another session,
/// and a descriptor that cannot read, because /dev/tty would open the
/// controlling terminal again for reading.
pub fn take(t: &TtyRef, side: Side, arg: u64, readable: bool) -> Result<i32, i32> {
    if side == Side::Master {
        return Err(ENOTTY);
    }
    let steal = arg == 1;
    // Asked before `as_caller`, because the answer takes PM.
    let root = (steal || !readable) && privilege::require(Operation::TakeTerminal).is_ok();
    as_caller(|pm, caller| {
        if caller.controls(t)? {
            Ok(None)
        } else if readable || root {
            acquire(pm, t, caller, steal && root)
        } else {
            Err(EPERM)
        }
    })?;
    Ok(0)
}

/// TIOCNOTTY and TIOCGSID (ioctl_tty(2)).
pub fn ioctl(t: &TtyRef, side: Side, request: u64, arg: u64) -> Result<i32, i32> {
    match request {
        TIOCNOTTY => give_up(t, side),
        TIOCGSID => {
            let sid = session_of(t, side)?;
            copy_to_user(arg as *mut i32, &(crate::task::thread::current_pid_ns().number(sid) as i32)).map_err(|_| EFAULT)?;
            Ok(0)
        }
        _ => Err(ENOTTY),
    }
}

/// The caller gives up its controlling terminal. When it leads the session, the
/// whole session does, and the foreground group is hung up.
fn give_up(t: &TtyRef, side: Side) -> Result<i32, i32> {
    as_caller(|pm, caller| {
        if side == Side::Master || caller.ctty != Some(t.id()) {
            return Err(ENOTTY);
        }
        if caller.leads_session() && t.session() == Some(caller.sid) {
            return Ok(disassociate(pm, t));
        }
        set_group_ctty(pm, caller.group, None);
        Ok(None)
    })?;
    Ok(0)
}

/// tcgetsid: the session of the caller's controlling terminal. A master
/// answers for its slave, whoever asks.
fn session_of(t: &TtyRef, side: Side) -> Result<ProcessId, i32> {
    let guard = crate::process::manager();
    let pm = guard.as_ref().ok_or(ESRCH)?;
    if side != Side::Master && Caller::find(pm)?.ctty != Some(t.id()) {
        return Err(ENOTTY);
    }
    t.session().ok_or(ENOTTY)
}

/// What an exit leaves for after descriptor retirement: the session it
/// controlled, and, when the process's last row exits, its group, whose
/// virtual-terminal modes and display the console resets.
pub struct LeaderExit {
    session: Option<SessionExit>,
    group: Option<u64>,
}

/// A session leader's exit: its controlling terminal, held by reference
/// because a pseudo-terminal's number can go to another pair before the exit
/// finishes, and its session.
struct SessionExit {
    tty: TtyRef,
    sid: ProcessId,
}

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

/// The session thread group `group` leads and its terminal, if it has one.
fn leader_exit_locked(pm: &ProcessManager, group: u64) -> Option<SessionExit> {
    let sid = ProcessId::new(group);
    let tty = TtyRef::resolve(pm.get_process(sid)?.ctty?)?;
    (tty.session() == Some(sid)).then_some(SessionExit { tty, sid })
}

pub fn finish_exit(exit: LeaderExit) {
    if let Some(session) = exit.session {
        finish_session_exit(session);
    }
    if let Some(group) = exit.group {
        crate::syscall::handlers::console_owner_exited(group);
    }
}

/// POSIX.1-2024 _exit: a controlling process that ends frees its terminal, and
/// the terminal's foreground group gets SIGHUP. A session that has lost the
/// terminal meanwhile, to a hangup or to `acquire`, has been told already.
fn finish_session_exit(exit: SessionExit) {
    let foreground = {
        let mut guard = crate::process::manager();
        let Some(pm) = guard.as_mut() else { return };
        if exit.tty.session() != Some(exit.sid) {
            return;
        }
        disassociate(pm, &exit.tty)
    };
    hang_up_group(foreground);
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

/// POSIX.1-2024 11.1.10 (Modem Disconnect), for which a pseudo-terminal's last
/// master close stands (pty(7)): the controlling process gets SIGHUP. The
/// foreground group gets it too, and both get SIGCONT, as when the session
/// gives the terminal up. The leader's group is numbered as its session, so a
/// leader in the foreground group is told with it.
fn hangup_ref(tty: &TtyRef) {
    let (leader, foreground) = {
        let mut guard = crate::process::manager();
        let Some(pm) = guard.as_mut() else { return };
        let Some(leader) = tty.session() else { return };
        (leader, disassociate(pm, tty))
    };
    if foreground != Some(leader) {
        signal_process_from_kernel(leader, SIGHUP);
        signal_process_from_kernel(leader, SIGCONT);
    }
    hang_up_group(foreground);
}
