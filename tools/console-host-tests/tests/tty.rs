//! The terminal code of `kernel/src/tty` (controlling terminals, job control,
//! and pseudo-terminals), compiled as it is over stand-ins for the process
//! table, the wait queues, and signals.
//!
//! The kernel's process table, signals, and wait queues are global, so the
//! checks run one after another (`harness = false`), each from an empty table.
//! The stand-ins check the lock order: no signal is sent with the process table
//! or a pair's lock held, and no byte goes to user memory with a pair's lock held.
#![feature(allocator_api)]
// Without the harness, the kernel files' own test modules are empty.
#![allow(dead_code, unused_imports)]

extern crate alloc;

use process::{Process, ProcessId};
use signal::constants::{SIGCONT, SIGHUP, SIGINT, SIGTTIN, SIGTTOU};
use std::sync::Arc;
use syscall::{errno::*, SyscallResult};
use tty::ctty::{self, TtyId, TtyRef};
use tty::ioctl::*;
use tty::jobctl::{self, JobOp};
use tty::pty::{io, PtyPair};
use tty::termios::*;

#[path = "../../../kernel/src/tty"]
mod tty {
    pub mod ctty;
    pub mod ioctl;
    pub mod jobctl;
    pub mod line_discipline;
    pub mod slave_read;
    pub mod termios;
    pub mod times;

    pub use driver::TtyDevice;

    pub mod pty {
        pub mod io;
        pub mod ioctl;
        pub mod pair;
        pub use pair::PtyPair;
        use crate::attrs::{Kgid, Kuid};
        use std::sync::{Arc, Mutex};

        static PAIR: Mutex<Option<Arc<PtyPair>>> = Mutex::new(None);

        pub fn get(number: u32) -> Option<Arc<PtyPair>> {
            PAIR.lock().unwrap().clone().filter(|pair| pair.pty_num == number)
        }

        pub fn open() -> Arc<PtyPair> {
            let pair = Arc::new(PtyPair::try_new(3, Kuid::ROOT, Kgid::ROOT).unwrap());
            pair.slave_open();
            *PAIR.lock().unwrap() = Some(pair.clone());
            pair
        }

        /// The last master close, up to its hangup.
        pub fn close_master(pair: &PtyPair) {
            pair.mark_master_closed();
        }
    }

    /// The kernel's `tty::check_read_range` and `tty::copy_read`, over host memory
    /// that ends at `MAPPED_END`.
    pub static MAPPED_END: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(u64::MAX);

    pub fn check_read_range(ptr: u64, n: usize) -> Result<(), i32> {
        if n > 0 && ptr == 0 { Err(14) } else { Ok(()) }
    }
    pub fn copy_read(ptr: u64, bytes: &[u8]) -> Result<usize, i32> {
        let pair = pty::get(3).unwrap();
        assert!(pair.ldisc.try_lock().is_some() && pair.slave_to_master.try_lock().is_some(), "a page fault here would sleep with a pair lock held");
        let mapped = MAPPED_END.load(std::sync::atomic::Ordering::Relaxed).saturating_sub(ptr) as usize;
        let n = bytes.len().min(mapped);
        unsafe { std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr as *mut u8, n) };
        if n == 0 && !bytes.is_empty() { Err(14) } else { Ok(n) }
    }

    pub mod driver {
        use super::termios::Termios;
        use crate::process::ProcessId;
        use std::sync::{Arc, Mutex};

        #[derive(Default)]
        pub struct TtyDevice {
            pub num: u32,
            attrs: Mutex<Termios>,
            session: Mutex<Option<ProcessId>>,
            foreground: Mutex<Option<u64>>,
        }

        impl TtyDevice {
            pub fn new(num: u32) -> Self {
                Self { num, ..Self::default() }
            }
            pub fn vt(&self) -> usize {
                self.num as usize
            }
            pub fn get_termios(&self) -> Termios {
                *self.attrs.lock().unwrap()
            }
            pub fn set_termios(&self, attrs: &Termios) {
                *self.attrs.lock().unwrap() = *attrs;
            }
            pub fn get_session(&self) -> Option<ProcessId> {
                *self.session.lock().unwrap()
            }
            pub fn set_session(&self, session: Option<ProcessId>) {
                *self.session.lock().unwrap() = session;
            }
            pub fn get_foreground_pgrp(&self) -> Option<u64> {
                *self.foreground.lock().unwrap()
            }
            pub fn set_foreground_pgrp(&self, group: u64) {
                *self.foreground.lock().unwrap() = Some(group);
            }
            pub fn clear_foreground_pgrp(&self) -> Option<ProcessId> {
                self.foreground.lock().unwrap().take().map(ProcessId::new)
            }
            pub fn input_proof(&self, _: u64) -> Result<i32, i32> {
                Ok(0)
            }
            pub fn flush_input(&self) {}
            pub fn flush_output(&self) {}
            pub fn set_output_stopped(&self, _: bool) {}
            pub fn output_flow_character(&self, _: bool) {}
        }

        pub fn vt(_: usize) -> Option<Arc<TtyDevice>> {
            None
        }
    }

    pub mod vt_ioctl {
        pub fn handles(_: u64) -> bool {
            false
        }
        pub fn ioctl(_: usize, _: u64, _: u64) -> Result<i32, i32> {
            Err(25)
        }
    }

    pub mod revoke {
        pub fn revoke(_: &super::ctty::TtyRef) {}
    }
}

#[path = "../../../kernel/src/process/capability.rs"]
mod capability;
#[path = "../../test-support/namespaces.rs"]
mod namespaces;
#[path = "../../../kernel/src/fs/attrs.rs"]
mod attrs;
#[path = "../../test-support/masked.rs"]
mod masked;
mod irq_safe_mutex {
    pub use crate::masked::IrqSpinLock as IrqSafeMutex;
}

mod process {
    use crate::tty::ctty::TtyId;
    use std::sync::{Mutex, MutexGuard};

    pub use crate::namespaces::{namespace, pid_ns, user_ns};
    pub const RESERVED_INIT_PID: u64 = 1;

    #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
    pub struct ProcessId(u64);
    impl ProcessId {
        pub const fn new(id: u64) -> Self {
            Self(id)
        }
        pub fn as_u64(self) -> u64 {
            self.0
        }
    }

    #[derive(Clone, Copy, Default)]
    pub struct Signals {
        pub blocked: bool,
        pub ignored: bool,
    }
    impl Signals {
        pub fn is_blocked(&self, _: u32) -> bool {
            self.blocked
        }
        pub fn get_handler(&self, _: u32) -> Self {
            *self
        }
        pub fn is_ignore(&self) -> bool {
            self.ignored
        }
    }

    pub struct Process {
        pub id: ProcessId,
        pub sid: ProcessId,
        pub pgid: ProcessId,
        pub pid_ns: pid_ns::PidNs,
        pub ctty: Option<TtyId>,
        pub thread_group_id: Option<u64>,
        pub signals: Signals,
        pub exited: bool,
    }
    impl Process {
        pub fn is_tombstone(&self) -> bool {
            false
        }
    }

    pub struct ProcessManager {
        pub rows: Vec<Process>,
        pub orphaned: bool,
    }
    impl ProcessManager {
        pub fn get_process(&self, pid: ProcessId) -> Option<&Process> {
            self.rows.iter().find(|row| row.id == pid)
        }
        pub fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Process)> {
            self.get_process(ProcessId(tid)).map(|row| (row.id, row))
        }
        pub fn iter_processes(&self) -> impl Iterator<Item = (ProcessId, &Process)> {
            self.rows.iter().map(|row| (row.id, row))
        }
        pub fn iter_processes_mut(&mut self) -> impl Iterator<Item = (ProcessId, &mut Process)> {
            self.rows.iter_mut().map(|row| (row.id, row))
        }
        pub fn thread_group_of(&self, pid: ProcessId) -> Option<u64> {
            self.get_process(pid).map(|row| row.thread_group_id.unwrap_or(row.id.0))
        }
        /// Whether a process, a group, or a session has this number.
        pub fn goes_by(&self, id: ProcessId) -> bool {
            self.rows.iter().any(|row| [row.id, row.pgid, row.sid].contains(&id))
        }
        /// The group's rows that have not exited.
        pub fn group_rows(&self, group: u64) -> impl Iterator<Item = &Process> {
            self.rows.iter().filter(move |row| !row.exited && row.thread_group_id.unwrap_or(row.id.0) == group)
        }
        pub fn process_group_is_orphaned(&self, _: ProcessId) -> bool {
            self.orphaned
        }
    }

    pub static MANAGER: Mutex<Option<ProcessManager>> = Mutex::new(None);

    pub(crate) use crate::capability;

    pub fn with_process_manager<R>(f: impl FnOnce(&mut ProcessManager) -> R) -> Option<R> {
        manager().as_mut().map(f)
    }

    /// What another CPU does each time the process table is let go.
    pub static ON_RELEASE: Mutex<Option<Box<dyn FnMut() + Send>>> = Mutex::new(None);

    pub struct Table(Option<MutexGuard<'static, Option<ProcessManager>>>);
    impl std::ops::Deref for Table {
        type Target = Option<ProcessManager>;
        fn deref(&self) -> &Self::Target {
            self.0.as_ref().unwrap()
        }
    }
    impl std::ops::DerefMut for Table {
        fn deref_mut(&mut self) -> &mut Self::Target {
            self.0.as_mut().unwrap()
        }
    }
    impl Drop for Table {
        fn drop(&mut self) {
            self.0 = None;
            if let Some(action) = ON_RELEASE.lock().unwrap().as_mut() {
                action();
            }
        }
    }

    pub fn manager() -> Table {
        Table(Some(MANAGER.try_lock().expect("the process table is taken twice")))
    }

    pub mod privilege {
        use std::sync::atomic::{AtomicBool, Ordering};

        pub enum Operation {
            TerminalHangup,
            TakeTerminal,
            Administer,
        }
        pub static ROOT: AtomicBool = AtomicBool::new(false);

        pub fn require(_: Operation) -> Result<(), u64> {
            drop(super::manager());
            if ROOT.load(Ordering::Relaxed) { Ok(()) } else { Err(1) }
        }
    }
}

mod signal {
    pub mod constants {
        pub const SIGHUP: u32 = 1;
        pub const SIGINT: u32 = 2;
        pub const SIGCONT: u32 = 18;
        pub const SIGTTIN: u32 = 21;
        pub const SIGTTOU: u32 = 22;
        pub const SIGWINCH: u32 = 28;
    }
}

#[path = "../../../kernel/src/syscall/plain_data.rs"]
mod plain_data;
#[path = "../../../kernel/src/syscall"]
mod syscall {
    pub mod errno;
    pub(crate) use crate::plain_data;

    #[derive(Debug, PartialEq, Eq)]
    pub enum SyscallResult {
        Ok(u64),
        Err(u64),
    }

    pub fn check_signals_for_restartable_wait() -> Option<i32> {
        None
    }

    pub mod handlers {
        pub fn console_owner_exited(_: u64) {}
    }

    pub mod userptr {
        pub fn copy_to_user<T: Copy>(ptr: *mut T, value: &T) -> Result<(), u64> {
            if ptr.is_null() { return Err(14); }
            unsafe { ptr.write(*value) };
            Ok(())
        }
        pub fn copy_from_user<T: Copy>(ptr: *const T) -> Result<T, u64> {
            if ptr.is_null() { return Err(14); }
            Ok(unsafe { ptr.read() })
        }
    }

    pub mod signal {
        use crate::process::{ProcessId, MANAGER};
        use std::sync::Mutex;

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum To {
            Process(u64),
            Group(u64),
        }
        pub static SENT: Mutex<Vec<(To, u32)>> = Mutex::new(Vec::new());

        fn record(to: To, signal: u32) {
            assert!(MANAGER.try_lock().is_ok(), "a signal is sent with the process table held");
            if let Some(pair) = crate::tty::pty::get(3) {
                assert!(pair.ctl.try_lock().is_some() && pair.ldisc.try_lock().is_some(), "a signal is sent with a pair lock held");
            }
            SENT.lock().unwrap().push((to, signal));
        }
        pub fn signal_process_from_kernel(pid: ProcessId, signal: u32) {
            record(To::Process(pid.as_u64()), signal);
        }
        pub fn signal_pgrp_from_kernel(group: ProcessId, signal: u32) {
            record(To::Group(group.as_u64()), signal);
        }
    }

    pub mod blocking_io {
        use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
        use std::sync::Mutex;

        type Sleep = Box<dyn FnMut() -> Result<(), i32> + Send>;
        /// What happens while a caller sleeps, and how its sleep ends.
        pub static SLEEP: Mutex<Option<Sleep>> = Mutex::new(None);

        pub fn wait_prepared(_: &WaitQueue, outcome: PrepareOutcome) -> Result<(), i32> {
            if outcome == PrepareOutcome::Mismatch {
                return Ok(());
            }
            SLEEP.lock().unwrap().as_mut().expect("the call would sleep forever")()
        }
    }
}

mod task {
    pub mod scheduler {
        use std::sync::atomic::{AtomicU64, Ordering};
        pub static CURRENT: AtomicU64 = AtomicU64::new(0);
        pub fn current_thread_id() -> Option<u64> {
            Some(CURRENT.load(Ordering::Relaxed))
        }
    }

    pub mod thread {
        pub enum ThreadState {
            BlockedOnIO,
        }
        pub fn current_pid_ns() -> crate::process::pid_ns::PidNs {
            crate::process::pid_ns::PidNs::FIRST
        }
    }

    pub mod waitqueue {
        use std::sync::atomic::{AtomicUsize, Ordering};

        /// What another CPU does at the next wake.
        pub static ON_WAKE: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> = std::sync::Mutex::new(None);

        #[derive(PartialEq, Eq)]
        pub enum PrepareOutcome {
            Queued,
            Mismatch,
        }
        /// What another CPU tries just before the next wait is registered.
        pub static ON_PREPARE: std::sync::Mutex<Option<Box<dyn FnOnce() + Send>>> = std::sync::Mutex::new(None);

        #[derive(Default)]
        pub struct WaitQueue(AtomicUsize);
        impl WaitQueue {
            pub fn new() -> Self {
                Self::default()
            }
            pub fn notify_all(&self) {
                self.0.fetch_add(1, Ordering::Relaxed);
                if let Some(action) = ON_WAKE.lock().unwrap().take() {
                    action();
                }
            }
            pub fn notify_all_deferred(&self) {
                self.notify_all();
            }
            pub fn wakes(&self) -> usize {
                self.0.load(Ordering::Relaxed)
            }
            pub fn begin_wait_if(&self, _: super::thread::ThreadState, _: Option<u64>, wait: impl FnOnce() -> bool) -> PrepareOutcome {
                if let Some(check) = ON_PREPARE.lock().unwrap().take() {
                    check();
                }
                if wait() { PrepareOutcome::Queued } else { PrepareOutcome::Mismatch }
            }
        }
    }
}

mod serial {
    pub fn drain_output() {}
}

mod console {
    pub mod vt {
        pub const VT_COUNT: usize = 8;
    }
    pub fn window(_: usize) -> Option<(usize, usize, usize, usize)> {
        None
    }
}

#[path = "../../../kernel/src/fs/errno.rs"]
mod fs_errno;
#[path = "../../../kernel/src/fs/vfs/attributes.rs"]
mod attributes;
#[derive(Default)]
struct SetAttr {
    expected: Option<attrs::InodeAttrs>,
    mode: Option<u16>,
    uid: Option<attrs::Kuid>,
    gid: Option<attrs::Kgid>,
    atime: Option<Timestamp>,
    mtime: Option<Timestamp>,
}
#[derive(Clone, Copy)]
struct Timestamp {
    sec: i64,
}
mod fs {
    pub(crate) use crate::{attrs, fs_errno as errno};
    pub mod vfs {
        pub(crate) use crate::{attributes, Timestamp};
    }
    pub mod permissions {
        use crate::attrs::{InodeAttrs, Kgid, Kuid};
        pub struct Credentials {
            pub euid: Kuid,
        }
        impl Credentials {
            pub fn current(_: bool) -> Result<Self, u64> {
                Ok(Self { euid: Kuid::ROOT })
            }
            pub fn has(&self, _: u32, _: crate::process::user_ns::Over<'_>) -> bool {
                self.euid == Kuid::ROOT
            }
            pub fn owns(&self, attrs: InodeAttrs) -> bool {
                self.euid == attrs.uid || self.has_over(crate::process::capability::FOWNER, attrs)
            }
            pub fn has_over(&self, _: u32, _: InodeAttrs) -> bool {
                self.euid == Kuid::ROOT
            }
            pub fn keeps_set_group(&self, _: InodeAttrs) -> bool {
                self.euid == Kuid::ROOT
            }
            pub fn may_acl(&self, _: InodeAttrs, _: Option<&crate::attrs::posix_acl::Acl>, _: u32) -> bool {
                unreachable!("no terminal has a list or is given times here")
            }
            pub fn in_group(&self, _: Kgid) -> bool {
                false
            }
        }
    }
}

mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) {
        (0, 0)
    }
    pub fn current_unix_time_coarse() -> i64 {
        0
    }
    pub mod rtc {
        pub fn get_boot_wall_time() -> u64 {
            0
        }
    }
}

mod ipc {
    pub mod wait {
        use crate::task::waitqueue::WaitQueue;

        pub enum IpcDeadline {
            Never,
            Monotonic(u64),
        }
        pub enum WaitEnd {
            Woken,
            TimedOut,
            Interrupted(u64),
        }
        pub fn wait_on(queue: &WaitQueue, _: &IpcDeadline, wait: impl FnOnce() -> bool) -> WaitEnd {
            let outcome = queue.begin_wait_if(crate::task::thread::ThreadState::BlockedOnIO, None, wait);
            match crate::syscall::blocking_io::wait_prepared(queue, outcome) {
                Ok(()) => WaitEnd::Woken,
                Err(error) => WaitEnd::Interrupted(error as u64),
            }
        }
    }

    pub mod fd {
        pub mod status_flags {
            pub const O_ACCMODE: u32 = 3;
            pub const O_WRONLY: u32 = 1;
        }
    }
}

use syscall::signal::To::{self, Group, Process as Only};

const PTY: Option<TtyId> = Some(TtyId::Pty(3));
/// A session leader, a background job and a second member of its session, and
/// the leader of another session.
const LEADER: u64 = 10;
const JOB: u64 = 11;
const JOB_PEER: u64 = 12;
const OTHER: u64 = 20;
const O_RDWR: u32 = 2;
const O_WRONLY: u32 = 1;
const O_NOCTTY: u32 = 0o400;

/// What the next sleep does before it ends.
fn while_asleep(action: impl FnMut() + Send + 'static) {
    let mut action = action;
    *syscall::blocking_io::SLEEP.lock().unwrap() = Some(Box::new(move || {
        action();
        Ok(())
    }));
}

/// A new pair and process table: no process has a controlling terminal.
fn start() -> (Arc<PtyPair>, TtyRef) {
    let row = |id: u64, sid: u64, pgid: u64| Process {
        pid_ns: process::pid_ns::PidNs::FIRST,
        id: ProcessId::new(id),
        sid: ProcessId::new(sid),
        pgid: ProcessId::new(pgid),
        ctty: None,
        thread_group_id: None,
        signals: Default::default(),
        exited: false,
    };
    *process::manager() = Some(process::ProcessManager {
        rows: vec![row(LEADER, LEADER, LEADER), row(JOB, LEADER, JOB), row(JOB_PEER, LEADER, JOB), row(OTHER, OTHER, OTHER)],
        orphaned: false,
    });
    signals();
    become_root(false);
    run_as(LEADER);
    *syscall::blocking_io::SLEEP.lock().unwrap() = None;
    let pair = tty::pty::open();
    let terminal = TtyRef::Pty(pair.clone());
    (pair, terminal)
}

/// `start`, and the leader's session has the terminal, itself in the foreground.
fn start_session() -> (Arc<PtyPair>, TtyRef) {
    let (pair, terminal) = start();
    ctty::acquire_on_open(&terminal, O_RDWR);
    (pair, terminal)
}

fn run_as(pid: u64) {
    task::scheduler::CURRENT.store(pid, std::sync::atomic::Ordering::Relaxed);
}

fn become_root(root: bool) {
    process::privilege::ROOT.store(root, std::sync::atomic::Ordering::Relaxed);
}

fn edit(pid: u64, change: impl FnOnce(&mut Process)) {
    let mut guard = process::manager();
    change(guard.as_mut().unwrap().rows.iter_mut().find(|row| row.id == ProcessId::new(pid)).unwrap());
}

fn terminal_of(pid: u64) -> Option<TtyId> {
    process::manager().as_ref().unwrap().get_process(ProcessId::new(pid)).unwrap().ctty
}

fn holder(terminal: &TtyRef) -> (Option<u64>, Option<u64>) {
    (terminal.session().map(ProcessId::as_u64), terminal.fg_pgrp().map(ProcessId::as_u64))
}

/// The signals sent since the last call.
fn signals() -> Vec<(To, u32)> {
    std::mem::take(&mut *syscall::signal::SENT.lock().unwrap())
}

fn hung_up(group: u64) -> Vec<(To, u32)> {
    vec![(Group(group), SIGHUP), (Group(group), SIGCONT)]
}

fn set_attrs(pair: &PtyPair, change: impl FnOnce(&mut Termios)) -> Termios {
    let mut attrs = pair.termios_snapshot();
    change(&mut attrs);
    pair.ldisc.lock().set_termios(attrs);
    attrs
}

fn input(pair: &PtyPair) -> Vec<u8> {
    let mut buffer = [0; 8192];
    let n = pair.ldisc.lock().read(&mut buffer).unwrap_or(0);
    buffer[..n].to_vec()
}

fn output(pair: &PtyPair) -> Vec<u8> {
    let mut buffer = [0; 8192];
    let n = pair.master_read(&mut buffer).unwrap_or(0);
    buffer[..n].to_vec()
}

/// An open gives a terminal only to a session leader that has none, and only
/// one that no session has.
fn open_gives_a_free_terminal_to_a_session_leader() {
    let (_, terminal) = start();
    ctty::acquire_on_open(&terminal, O_RDWR | O_NOCTTY);
    ctty::acquire_on_open(&terminal, O_WRONLY);
    run_as(JOB);
    ctty::acquire_on_open(&terminal, O_RDWR);
    assert_eq!(holder(&terminal), (None, None));
    run_as(LEADER);
    ctty::acquire_on_open(&terminal, O_RDWR);
    assert_eq!(holder(&terminal), (Some(LEADER), Some(LEADER)));
    // The processes the leader forked before it had a terminal get it too.
    assert_eq!([LEADER, JOB, JOB_PEER, OTHER].map(terminal_of), [PTY, PTY, PTY, None]);
    run_as(OTHER);
    ctty::acquire_on_open(&terminal, O_RDWR);
    assert_eq!((holder(&terminal), terminal_of(OTHER)), ((Some(LEADER), Some(LEADER)), None));
    assert_eq!(signals(), []);
}

fn tiocsctty_refuses_steals_and_repeats() {
    let (pair, terminal) = start_session();
    assert_eq!(ctty::take(&terminal, Side::Slave, 0, true), Ok(0), "getty asks again for the line it opened");
    assert_eq!(ctty::take(&terminal, Side::Master, 0, true), Err(ENOTTY));
    run_as(JOB);
    assert_eq!(ctty::take(&terminal, Side::Slave, 0, true), Err(EPERM));
    run_as(OTHER);
    assert_eq!(ctty::take(&terminal, Side::Slave, 0, true), Err(EPERM));
    assert_eq!(ctty::take(&terminal, Side::Slave, 1, true), Err(EPERM));
    become_root(true);
    assert_eq!(ctty::take(&terminal, Side::Slave, 0, true), Err(EPERM));
    assert_eq!(ctty::take(&terminal, Side::Slave, 1, true), Ok(0));
    assert_eq!(holder(&terminal), (Some(OTHER), Some(OTHER)));
    assert_eq!([LEADER, JOB, JOB_PEER, OTHER].map(terminal_of), [None, None, None, PTY]);

    let (_, terminal) = start();
    assert_eq!(ctty::take(&terminal, Side::Slave, 0, false), Err(EPERM), "a write-only descriptor");
    become_root(true);
    assert_eq!(ctty::take(&terminal, Side::Slave, 0, false), Ok(0));
    drop(pair);

    let (pair, terminal) = start();
    tty::pty::close_master(&pair);
    assert_eq!(ctty::take(&terminal, Side::Slave, 0, true), Err(EIO));
    assert_eq!(holder(&terminal), (None, None));
}

/// The parent of an exiting leader can take the terminal before the exit
/// finishes. The old foreground group is told once, and the new session stays.
fn an_exited_leaders_terminal_is_free() {
    let (pair, terminal) = start_session();
    pair.ctl.lock().set_fg(ProcessId::new(JOB));
    let exit = ctty::on_exit_locked(process::manager().as_mut().unwrap(), ProcessId::new(LEADER)).unwrap();
    edit(LEADER, |row| row.exited = true);
    run_as(OTHER);
    assert_eq!(ctty::take(&terminal, Side::Slave, 0, true), Ok(0));
    assert_eq!((signals(), terminal_of(JOB)), (hung_up(JOB), None));
    ctty::finish_exit(exit);
    assert_eq!((signals(), holder(&terminal)), (vec![], (Some(OTHER), Some(OTHER))));
}

fn exit_and_hangup_tell_each_process_once() {
    let (pair, terminal) = start_session();
    pair.ctl.lock().set_fg(ProcessId::new(JOB));
    let exit = || ctty::on_exit_locked(process::manager().as_mut().unwrap(), ProcessId::new(LEADER)).unwrap();
    let (first, second) = (exit(), exit());
    ctty::finish_exit(first);
    assert_eq!((signals(), holder(&terminal), terminal_of(JOB)), (hung_up(JOB), (None, None), None));
    ctty::finish_exit(second);
    assert_eq!(signals(), []);

    for foreground in [JOB, LEADER] {
        let (pair, terminal) = start_session();
        pair.ctl.lock().set_fg(ProcessId::new(foreground));
        ctty::hangup(terminal.id());
        let mut told = if foreground == LEADER { vec![] } else { vec![(Only(LEADER), SIGHUP), (Only(LEADER), SIGCONT)] };
        told.extend(hung_up(foreground));
        assert_eq!((signals(), holder(&terminal), terminal_of(JOB)), (told, (None, None), None));
        ctty::hangup(terminal.id());
        assert_eq!(signals(), []);
    }
}

fn tiocnotty_and_tiocgsid() {
    let (pair, terminal) = start_session();
    pair.ctl.lock().set_fg(ProcessId::new(JOB));
    let ask = |side, request, arg| dispatch(&terminal, side, request, arg);
    let mut sid = 0i32;
    let sid_ptr = &raw mut sid as u64;
    run_as(OTHER);
    assert_eq!(ask(Side::Slave, TIOCNOTTY, 0), Err(ENOTTY));
    assert_eq!(ask(Side::Slave, TIOCGSID, sid_ptr), Err(ENOTTY));
    assert_eq!(ask(Side::Master, TIOCGSID, sid_ptr), Ok(0));
    assert_eq!(sid, LEADER as i32);
    run_as(JOB);
    assert_eq!(ask(Side::Slave, TIOCNOTTY, 0), Ok(0));
    assert_eq!([LEADER, JOB, JOB_PEER].map(terminal_of), [PTY, None, PTY]);
    assert_eq!(signals(), []);
    run_as(LEADER);
    assert_eq!(ask(Side::Slave, TIOCGSID, 0), Err(EFAULT));
    assert_eq!(ask(Side::Slave, TIOCNOTTY, 0), Ok(0));
    assert_eq!((signals(), holder(&terminal), terminal_of(JOB_PEER)), (hung_up(JOB), (None, None), None));
    assert_eq!(ask(Side::Master, TIOCGSID, sid_ptr), Err(ENOTTY));
}

/// POSIX.1-2024 11.1.4, for a process in the foreground and in the background.
fn background_access() {
    use JobOp::{Change, Read, Write};
    let (pair, terminal) = start_session();
    let check = |op| jobctl::check(&terminal, op).map(|_| ());
    let ops = [Read, Write, Change];
    assert_eq!(ops.map(check), [Ok(()); 3]);
    run_as(OTHER);
    assert_eq!(ops.map(check), [Ok(()); 3], "another session's terminal");
    run_as(JOB);
    assert_eq!(ops.map(check), [Err(RESTART_CALL), Ok(()), Err(RESTART_CALL)]);
    assert_eq!(signals(), [(Group(JOB), SIGTTIN), (Group(JOB), SIGTTOU)]);
    set_attrs(&pair, |attrs| attrs.c_lflag |= TOSTOP);
    assert_eq!(io::write_slave(&pair, b"x", false, 1), SyscallResult::Err(RESTART_CALL as u64));
    assert_eq!(signals(), [(Group(JOB), SIGTTOU)]);
    for (blocked, ignored) in [(true, false), (false, true)] {
        edit(JOB, |row| row.signals = process::Signals { blocked, ignored });
        assert_eq!(ops.map(check), [Err(EIO), Ok(()), Ok(())]);
    }
    edit(JOB, |row| row.signals = Default::default());
    process::manager().as_mut().unwrap().orphaned = true;
    assert_eq!(ops.map(check), [Err(EIO); 3]);
    assert_eq!(signals(), []);
}

/// A shell comes to the front, and its input arrives, between a reader's leave
/// to read and its look at the input: the input stays the shell's.
fn a_reader_that_left_the_front_takes_nothing() {
    let (pair, _) = start_session();
    pair.ctl.lock().set_fg(ProcessId::new(JOB));
    run_as(JOB);
    // `read` asks once at its start and once before the look.
    let (shell, mut releases) = (pair.clone(), 0);
    *process::ON_RELEASE.lock().unwrap() = Some(Box::new(move || {
        releases += 1;
        if releases == 2 {
            shell.ctl.lock().set_fg(ProcessId::new(LEADER));
            shell.master_write(b"typed\n");
        }
    }));
    let mut buffer = [0u8; 16];
    let got = tty::slave_read::read(&pair, buffer.as_mut_ptr() as u64, 16, false, 1);
    *process::ON_RELEASE.lock().unwrap() = None;
    assert_eq!(got, SyscallResult::Err(RESTART_CALL as u64));
    assert_eq!(signals(), [(Group(JOB), SIGTTIN)]);
    assert_eq!(input(&pair), b"typed\n");
}

fn foreground_group_requests() {
    let (_, terminal) = start_session();
    let set = |group: i32| dispatch(&terminal, Side::Slave, TIOCSPGRP, &raw const group as u64);
    let get = |side| {
        let mut group = -1i32;
        dispatch(&terminal, side, TIOCGPGRP, &raw mut group as u64).map(|_| group)
    };
    assert_eq!([set(OTHER as i32), set(999), set(-1), set(JOB as i32)], [Err(EPERM), Err(ESRCH), Err(EINVAL), Ok(0)]);
    assert_eq!(dispatch(&terminal, Side::Slave, TIOCSPGRP, 0), Err(RESTART_CALL), "the leader is in the background now");
    run_as(JOB);
    assert_eq!(dispatch(&terminal, Side::Slave, TIOCSPGRP, 0), Err(EFAULT));
    assert_eq!(get(Side::Slave), Ok(JOB as i32));
    run_as(OTHER);
    assert_eq!([get(Side::Slave), get(Side::Master), set(OTHER as i32)], [Err(ENOTTY), Ok(JOB as i32), Err(ENOTTY)]);
}

/// A virtual terminal's foreground group is its own session's to set.
fn virtual_terminal_foreground_group() {
    start();
    let [tty2, tty3] = [2, 3].map(|number| TtyRef::Vt(Arc::new(tty::TtyDevice::new(number))));
    let set = |t: &TtyRef, group: i32| dispatch(t, Side::Console, TIOCSPGRP, &raw const group as u64);
    assert_eq!(ctty::take(&tty2, Side::Console, 0, true), Ok(0));
    run_as(OTHER);
    assert_eq!(set(&tty3, OTHER as i32), Err(ENOTTY), "no controlling terminal");
    assert_eq!(ctty::take(&tty3, Side::Console, 0, true), Ok(0));
    assert_eq!(set(&tty2, OTHER as i32), Err(ENOTTY), "another session's terminal");
    assert_eq!([JOB as i32, -1, OTHER as i32].map(|group| set(&tty3, group)), [Err(EPERM), Err(EINVAL), Ok(0)]);
    run_as(LEADER);
    assert_eq!(set(&tty2, JOB as i32), Ok(0));
    assert_eq!([holder(&tty2), holder(&tty3)], [(Some(LEADER), Some(JOB)), (Some(OTHER), Some(OTHER))]);
}

/// Reads copy with no lock held (`copy_read` checks), take one line, leave the
/// queue as it was for a bad address, and free the room of what they lose.
fn reads_copy_without_a_lock() {
    use std::sync::atomic::Ordering::Relaxed;
    type Read = fn(&Arc<PtyPair>, u64, u64) -> SyscallResult;
    let slave: Read = |pair, ptr, count| tty::slave_read::read(pair, ptr, count, true, 1);
    let master: Read = |pair, ptr, count| io::read_master(pair, ptr, count, true);
    let mut buffer = [0u8; 8192];
    let at = buffer.as_mut_ptr() as u64;
    let bytes = |n: usize| unsafe { std::slice::from_raw_parts(at as *const u8, n) }.to_vec();
    let (pair, _) = start_session();
    set_attrs(&pair, |attrs| attrs.c_lflag &= !ECHO);
    assert_eq!([slave(&pair, 0, 9), master(&pair, 0, 9)], [SyscallResult::Err(EAGAIN as u64), SyscallResult::Err(EAGAIN as u64)]);

    pair.master_write(b"first\nsecond\n\x04");
    pair.slave_to_master.lock().write(b"output");
    for read in [slave, master] {
        assert_eq!(read(&pair, 0, 9), SyscallResult::Err(EFAULT as u64));
    }
    assert_eq!((slave(&pair, at, 9000), bytes(6)), (SyscallResult::Ok(6), b"first\n".to_vec()));
    assert_eq!((slave(&pair, at, 3), bytes(3)), (SyscallResult::Ok(3), b"sec".to_vec()));
    assert_eq!((slave(&pair, at, 9000), bytes(4)), (SyscallResult::Ok(4), b"ond\n".to_vec()));
    assert_eq!(slave(&pair, at, 9000), SyscallResult::Ok(0), "end of file");
    assert_eq!((master(&pair, at, 9000), bytes(6)), (SyscallResult::Ok(6), b"output".to_vec()));

    for (read, writers) in [(slave, &pair.master_writers), (master, &pair.slave_writers)] {
        for (mapped, result) in [(32, SyscallResult::Ok(32)), (0, SyscallResult::Err(EFAULT as u64))] {
            pair.master_write(&[&[b'i'; 63][..], b"\n"].concat());
            pair.slave_to_master.lock().clear();
            pair.slave_to_master.lock().write(&[b'o'; 64]);
            let woken = writers.wakes();
            tty::MAPPED_END.store(at + mapped, Relaxed);
            assert_eq!(read(&pair, at, 64), result);
            tty::MAPPED_END.store(u64::MAX, Relaxed);
            assert!(writers.wakes() > woken, "a read that faults leaves room");
            assert_eq!(read(&pair, at, 64), SyscallResult::Err(EAGAIN as u64));
            input(&pair);
        }
    }
}

/// A signal character interrupts the job in the foreground when it is typed,
/// not the one a shell puts there while the echo is sent.
fn a_signal_goes_to_the_job_it_was_typed_at() {
    let (pair, _) = start_session();
    pair.ctl.lock().set_fg(ProcessId::new(JOB));
    let shell = pair.clone();
    *task::waitqueue::ON_WAKE.lock().unwrap() = Some(Box::new(move || {
        shell.ctl.lock().set_fg(ProcessId::new(LEADER));
    }));
    assert_eq!(pair.master_write(b"\x03"), 1);
    assert_eq!(signals(), [(Group(JOB), SIGINT)]);
    assert_eq!(pair.ctl.lock().fg_pgrp, Some(ProcessId::new(LEADER)));
}

/// Echo, its output processing, and what a signal character flushes
/// (`docs/console/contract.md` 5.6).
fn input_echo_and_signals() {
    let (pair, _) = start_session();
    assert_eq!(pair.master_write(b"ab\n"), 3);
    assert_eq!((input(&pair), output(&pair)), (b"ab\n".to_vec(), b"ab\r\n".to_vec()));

    pair.slave_to_master.lock().write(b"old output");
    assert_eq!(pair.master_write(b"old\x03new"), 4);
    assert_eq!(signals(), [(Group(LEADER), SIGINT)]);
    assert_eq!(pair.master_write(b"new\n"), 4);
    assert_eq!((input(&pair), output(&pair)), (b"new\n".to_vec(), b"^Cnew\r\n".to_vec()));

    set_attrs(&pair, |attrs| attrs.c_lflag |= NOFLSH);
    pair.slave_to_master.lock().write(b"kept");
    assert_eq!(pair.master_write(b"x\x03"), 2);
    assert_eq!(pair.master_write(b"\n"), 1);
    assert_eq!((input(&pair), output(&pair)), (b"x\n".to_vec(), b"keptx^C\r\n".to_vec()));

    // Echo waits while output is suspended, and never holds the master back.
    pair.set_output_stopped(true);
    set_attrs(&pair, |attrs| attrs.c_lflag &= !ICANON);
    for _ in 0..3 {
        assert_eq!(pair.master_write(&[b'e'; 3000]).min(1000), 1000);
        input(&pair);
    }
    assert!(pair.slave_to_master.lock().is_empty());
    pair.set_output_stopped(false);
    assert!(output(&pair).len() > 3000);
}

fn flow_characters_suspend_output() {
    let (pair, terminal) = start_session();
    let attrs = set_attrs(&pair, |attrs| attrs.c_iflag |= IXON);
    let [stop, start] = [VSTOP, VSTART].map(|index| attrs.c_cc[index]);
    assert_eq!(pair.master_write(&[stop]), 1);
    assert_eq!(io::write_slave(&pair, b"held", true, 1), SyscallResult::Err(EAGAIN as u64));
    let woken = pair.slave_writers.wakes();
    assert_eq!(pair.master_write(&[start]), 1);
    assert!(pair.slave_writers.wakes() > woken);
    assert_eq!(io::write_slave(&pair, b"sent", true, 1), SyscallResult::Ok(4));
    assert_eq!(output(&pair), b"sent");

    assert_eq!(dispatch(&terminal, Side::Slave, TCXONC, 2), Ok(0));
    assert_eq!(output(&pair), [stop]);
    // The master's own STOP goes out while its other output is suspended.
    assert_eq!(dispatch(&terminal, Side::Master, TCXONC, 0), Ok(0));
    assert_eq!(pair.master_write(b"x"), 0);
    assert_eq!(dispatch(&terminal, Side::Master, TCXONC, 2), Ok(0));
    assert!(pair.output_stopped());
    let wire = IoctlTermios::from(Termios { c_iflag: attrs.c_iflag & !IXON, ..attrs });
    assert_eq!(dispatch(&terminal, Side::Slave, TCSETS, &raw const wire as u64), Ok(0));
    assert!(!pair.output_stopped(), "no START can resume it without IXON");
    assert_eq!(dispatch(&terminal, Side::Slave, TCXONC, 4), Err(EINVAL));
}

fn slave_writes_wait_for_room() {
    let (pair, _) = start_session();
    let room = 4095;
    let long = vec![b'x'; room + 500];
    assert_eq!(io::write_slave(&pair, &long, true, 1), SyscallResult::Ok(room as u64));
    assert_eq!(io::write_slave(&pair, b"x", true, 1), SyscallResult::Err(EAGAIN as u64));
    assert_eq!(output(&pair).len(), room);
    // One free byte is no room for a newline, which goes out as two.
    assert_eq!(io::write_slave(&pair, &long[..room - 1], true, 1), SyscallResult::Ok(room as u64 - 1));
    assert_eq!(io::write_slave(&pair, b"\n", true, 1), SyscallResult::Err(EAGAIN as u64));
    let reader = pair.clone();
    *syscall::blocking_io::SLEEP.lock().unwrap() = Some(Box::new(move || {
        assert_eq!(output(&reader).len(), 4094);
        Ok(())
    }));
    assert_eq!(io::write_slave(&pair, b"\nend", false, 1), SyscallResult::Ok(4));
    assert_eq!(output(&pair), b"\r\nend");

    // A writer that becomes a background job while it sleeps stops there.
    let (pair, _) = start_session();
    set_attrs(&pair, |attrs| attrs.c_lflag |= TOSTOP);
    let shell = pair.clone();
    while_asleep(move || {
        output(&shell);
        shell.ctl.lock().set_fg(ProcessId::new(JOB));
    });
    assert_eq!(io::write_slave(&pair, &long, false, 1), SyscallResult::Ok(room as u64));
    assert_eq!((signals(), output(&pair)), (vec![(Group(LEADER), SIGTTOU)], vec![]));
    assert_eq!(io::write_slave(&pair, b"x", false, 1), SyscallResult::Err(RESTART_CALL as u64));

    // The settings and the wait are one look: nobody can change ONLCR between a
    // newline that found one free byte and the sleep for two.
    let (pair, _) = start_session();
    io::write_slave(&pair, &long[..room - 1], true, 1);
    let watcher = pair.clone();
    *task::waitqueue::ON_PREPARE.lock().unwrap() = Some(Box::new(move || {
        assert!(watcher.ldisc.try_lock().is_none(), "the settings can change before the writer waits");
    }));
    let changer = pair.clone();
    while_asleep(move || {
        set_attrs(&changer, |attrs| attrs.c_oflag &= !ONLCR);
    });
    assert_eq!(io::write_slave(&pair, b"\n", false, 1), SyscallResult::Ok(1));
    assert!(task::waitqueue::ON_PREPARE.lock().unwrap().is_none());
    assert_eq!(output(&pair).len(), room);

    // A close during the sleep ends the write with what it wrote.
    let closer = pair.clone();
    *syscall::blocking_io::SLEEP.lock().unwrap() = Some(Box::new(move || {
        tty::pty::close_master(&closer);
        Ok(())
    }));
    assert_eq!(io::write_slave(&pair, &long, false, 1), SyscallResult::Ok(room as u64));
    assert_eq!(io::write_slave(&pair, b"x", false, 1), SyscallResult::Err(EIO as u64));
    let (pair, _) = start_session();
    pair.revoke(5);
    assert_eq!(io::write_slave(&pair, b"x", false, 4), SyscallResult::Err(EIO as u64));
    assert_eq!(io::write_slave(&pair, b"x", false, 5), SyscallResult::Ok(1));
}

fn attribute_and_flush_requests() {
    let (pair, terminal) = start_session();
    let old = pair.termios_snapshot();
    let set = |request, attrs: Termios| {
        let wire = IoctlTermios::from(attrs);
        dispatch(&terminal, Side::Slave, request, &raw const wire as u64)
    };
    // The only change asked for is one no pseudo-terminal makes.
    assert_eq!(set(TCSETSF, Termios { c_cflag: old.c_cflag | PARENB, ..old }), Err(EINVAL));
    assert_eq!(set(TCSETS, old), Ok(0));
    assert_eq!(set(TCSETS, Termios { c_cflag: old.c_cflag | PARENB, c_lflag: old.c_lflag & !ECHO, ..old }), Ok(0));
    let taken = pair.termios_snapshot();
    assert_eq!((taken.c_cflag, taken.c_lflag), (old.c_cflag, old.c_lflag & !ECHO));

    // Input survives a change of mode, and TCSETSF discards it.
    pair.master_write(b"line\npart");
    assert_eq!(set(TCSETS, Termios { c_lflag: taken.c_lflag & !ICANON, ..taken }), Ok(0));
    assert_eq!(input(&pair), b"line\npart");
    pair.master_write(b"raw\ndata");
    assert_eq!(set(TCSETS, taken), Ok(0));
    assert_eq!(input(&pair), b"raw\ndata");
    pair.master_write(b"line\n");
    assert_eq!(set(TCSETSF, taken), Ok(0));
    assert_eq!(input(&pair), b"");

    // TCFLSH names the queues as the side that asks sees them.
    for (side, selector, left) in [
        (Side::Slave, 0, (false, true)), (Side::Slave, 1, (true, false)), (Side::Slave, 2, (false, false)),
        (Side::Master, 0, (true, false)), (Side::Master, 1, (false, true)),
    ] {
        pair.master_write(b"in\n");
        pair.slave_to_master.lock().write(b"out");
        assert_eq!(dispatch(&terminal, side, TCFLSH, selector), Ok(0));
        assert_eq!((!input(&pair).is_empty(), !output(&pair).is_empty()), left, "{side:?} {selector}");
    }
    assert_eq!(dispatch(&terminal, Side::Slave, TCFLSH, 3), Err(EINVAL));
    assert_eq!([TCSBRK, 0x9999].map(|request| dispatch(&terminal, Side::Slave, request, 0)), [Ok(0), Err(ENOTTY)]);
    tty::pty::close_master(&pair);
    assert_eq!([TCGETS, TIOCSPGRP].map(|request| dispatch(&terminal, Side::Slave, request, 0)), [Err(EIO), Err(ENOTTY)]);
}

fn main() {
    open_gives_a_free_terminal_to_a_session_leader();
    tiocsctty_refuses_steals_and_repeats();
    an_exited_leaders_terminal_is_free();
    exit_and_hangup_tell_each_process_once();
    tiocnotty_and_tiocgsid();
    background_access();
    a_reader_that_left_the_front_takes_nothing();
    foreground_group_requests();
    virtual_terminal_foreground_group();
    reads_copy_without_a_lock();
    a_signal_goes_to_the_job_it_was_typed_at();
    input_echo_and_signals();
    flow_characters_suspend_output();
    slave_writes_wait_for_room();
    attribute_and_flush_requests();
    println!("15 terminal checks passed");
}
