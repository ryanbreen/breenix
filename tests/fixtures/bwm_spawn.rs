// Host support for the production slices compiled by bwm_shutdown.rs.
// Signal generation, masks, dispositions and delivery selection are production
// code; the fake replaces the loader, storage, clock and non-signal attributes.
#![feature(allocator_api)]
#![allow(dead_code)] // Production modules expose APIs outside this scoped check.
extern crate alloc;
use std::{cell::RefCell, collections::BTreeMap, sync::Arc};

mod memory {
    pub mod slab {
        pub struct Slab;
        impl Slab { pub fn alloc(&self) -> Option<*mut u8> { None } }
        pub static SIGNAL_HANDLERS_SLAB: Slab = Slab;
        pub struct SlabBox<T>(Box<T>);
        impl<T> SlabBox<T> {
            pub fn from_box(value: Box<T>) -> Self { Self(value) }
            pub unsafe fn from_slab(_: *mut T, _: &Slab) -> Self { unreachable!() }
        }
        impl<T> std::ops::Deref for SlabBox<T> {
            type Target = T;
            fn deref(&self) -> &T { &self.0 }
        }
        impl<T> std::ops::DerefMut for SlabBox<T> {
            fn deref_mut(&mut self) -> &mut T { &mut self.0 }
        }
        impl SlabBox<crate::signal::types::SignalTable> {
            pub fn try_clone(&self) -> Result<Self, std::alloc::AllocError> {
                // SignalTable contains only two arrays of Copy ABI records.
                Box::try_new(unsafe { std::ptr::read(&**self) }).map(Self)
            }
        }
    }
}
extern crate self as spin;
#[derive(Default)] pub struct Mutex<T>(std::sync::Mutex<T>);
impl<T> Mutex<T> {
    pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
    pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    pub fn try_lock(&self) -> Option<std::sync::MutexGuard<'_, T>> { self.0.try_lock().ok() }
}
/// `spin::Once`, for the addresses that a debugger watches: nobody has one here.
pub struct Once<T>(std::sync::OnceLock<T>);
impl<T> Default for Once<T> { fn default() -> Self { Self(std::sync::OnceLock::new()) } }
impl<T> Once<T> {
    pub fn call_once(&self, make: impl FnOnce() -> T) -> &T { self.0.get_or_init(make) }
    pub fn get(&self) -> Option<&T> { self.0.get() }
}
mod ipc { pub mod fd { pub struct FdTableRef; } }
mod time {
    pub fn get_monotonic_time_ns() -> (u64, u64) { (0, 0) }
    pub mod tsc {
        pub fn read_tsc() -> u64 { 0 }
        pub fn frequency_hz() -> u64 { 1_000_000_000 }
    }
}
mod task {
    #[cfg(target_arch = "aarch64")]
    pub mod lockup {
        // The lockup sampler does not participate in signal selection.
        #[derive(Default)]
        pub(crate) struct CommandName;
    }
    pub mod process_task {
        pub struct ReclaimRoom;
    }
}
#[path = "@ROOT@/kernel/src/task/fallible.rs"]
mod fallible;
#[path = "@ROOT@/kernel/src/process/child_list.rs"]
mod child_list;
#[cfg(target_arch = "x86_64")]
mod arch_impl {
    pub mod x86_64 {
        #[path = "@ROOT@/kernel/src/arch_impl/x86_64/breakpoint.rs"]
        pub mod breakpoint;
    }
}
mod signal {
    #[path = "@ROOT@/kernel/src/signal/constants.rs"] pub mod constants;
    #[path = "@ROOT@/kernel/src/signal/timer_signal.rs"] mod timer_signal;
    pub mod timers {
        pub use super::timer_signal::TimerSignal;
        pub const SI_TIMER: i32 = -2;
        #[derive(Default)] pub struct PosixTimers;
        impl PosixTimers {
            pub fn take_next_due(&self, _: &super::types::ThreadSignals)
                -> Option<(u32, super::types::SigInfo, bool, std::sync::Arc<TimerSignal>)> { None }
            pub fn try_disarm_all(&self) {}
            pub fn is_active(&self) -> bool { false }
        }
    }
    #[path = "@ROOT@/kernel/src/signal/types.rs"] pub mod types;
}
use signal::{constants::*, types::{SignalState, SignalAction, SignalDefaultAction, default_action}};
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)] pub struct ProcessId(u64);
impl ProcessId {
    fn new(value: u64) -> Self { Self(value) }
    fn as_u64(self) -> u64 { self.0 }
}
mod fs {
    pub mod procfs {
        pub mod oom_score_adj {
            #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
            pub struct Adj { pub value: i16, pub floor: i16 }
        }
    }
    pub mod vfs { pub mod exec {
        /// The program's file: what a spawn hands on is the same one.
        #[derive(Debug)] pub struct Executable;
    } }
    pub mod namei {
        pub struct SharedWorkingDir(pub &'static str);
        impl SharedWorkingDir {
            pub fn try_copy(&self) -> Result<Self, std::alloc::AllocError> { Ok(Self(self.0)) }
        }
    }
}
use fs::namei::SharedWorkingDir;
use child_list::ChildList;
struct Thread;
@SPAWN_INHERIT@
struct Process {
    signals: SignalState, exe: Option<Arc<fs::vfs::exec::Executable>>, parent: Option<ProcessId>, pgid: ProcessId, cwd: SharedWorkingDir, cred: (), nice: i8, ioprio: u16,
    oom_score_adj: fs::procfs::oom_score_adj::Adj, persona: u32, login_tag: u64, group_end_status: Option<i32>,
    namespaces: process::namespaces::Namespaces,
    limits: Arc<process::limits::Limits>, children: ChildList, environment: Vec<Vec<u8>>,
    trace: Option<Box<process::ptrace::Trace<ProcessId>>>,
}
impl Process {
    fn loaded() -> Result<Self, std::alloc::AllocError> {
        Ok(Self {
            signals: @SIGNALS@, exe: None, parent: None, pgid: ProcessId(1), cwd: SharedWorkingDir("/"), cred: (), nice: 0, ioprio: 0,
            oom_score_adj: fs::procfs::oom_score_adj::Adj::default(), persona: 0, login_tag: 0, group_end_status: None,
            namespaces: process::namespaces::Namespaces(0),
            limits: Arc::new(process::limits::Limits), children: ChildList::new(), environment: Vec::new(),
            trace: None,
        })
    }
    fn note_event(&mut self, _: u32, _: u64) {}
    @ADD_CHILD@
    @RESERVE_CHILD@
}
struct Rows(BTreeMap<ProcessId, Process>);
impl Rows {
    fn live_row(&self, pid: &ProcessId) -> Option<&Process> { self.0.get(pid) }
    fn live_row_mut(&mut self, pid: &ProcessId) -> Option<&mut Process> { self.0.get_mut(pid) }
}
mod syscall {
    #[path = "@ROOT@/kernel/src/syscall/errno.rs"] pub mod errno;
}
mod process {
    #[path = "@ROOT@/kernel/src/process/capability.rs"] pub mod capability;
    #[path = "@ROOT@/kernel/src/process/seccomp.rs"] pub mod seccomp;
    #[path = "@ROOT@/kernel/src/process/ptrace.rs"] pub mod ptrace;
    pub mod namespaces {
        /// Told apart by a number, to see that a child has its parent's.
        #[derive(Clone, Debug, PartialEq, Eq)] pub struct Namespaces(pub u32);
    }
    pub mod limits {
        pub struct Limits;
        impl Limits {
            pub fn try_inherit(&self) -> Result<std::sync::Arc<Self>, std::alloc::AllocError> {
                std::sync::Arc::try_new(Self)
            }
        }
        pub fn fork_allowed(_: &super::super::Manager, _: super::super::ProcessId) -> bool { true }
    }
}
mod exec_elf {
    // The fake loader has the same entry boundary as ProcessManager, but it
    // needs no ELF bytes to create the process whose signals we exercise.
    pub struct ProcessImage<'a>(&'a [u8]);
    impl<'a> From<&'a [u8]> for ProcessImage<'a> {
        fn from(image: &'a [u8]) -> Self { Self(image) }
    }
}
#[macro_export] macro_rules! diag_println { ($($arg:tt)*) => { { let _ = format_args!($($arg)*); } }; }
struct Manager {
    processes: Rows,
    arm: bool,
    events: Vec<&'static str>,
}
impl Manager {
    fn allocate_ordinary_pid(&mut self) -> ProcessId { ProcessId(2) }
    fn start_traced(_: &mut Process, _: Box<process::ptrace::Trace<ProcessId>>) { unreachable!("nobody traces the parent") }
    // Substitute ELF loading and page-table setup. The child signal state
    // uses the production Process initializer and SignalState implementation.
    fn build_process_with_argv_at(
        &mut self, pid: ProcessId, _: String, _: exec_elf::ProcessImage<'_>, path: &[u8], _: &[&[u8]],
        environment: &[&[u8]], _: &(), parent: Option<ProcessId>, inherit: Option<SpawnInherit>,
        _: task::process_task::ReclaimRoom,
    ) -> Result<Option<Thread>, &'static str> {
        self.events.push("load-child");
        let mut child = Process::loaded().map_err(|_| "process allocation failed")?;
        let inherit = inherit.expect("spawn carries the parent attributes");
        assert_eq!(path, b"/usr/bin/bterm");
        assert_eq!(parent, Some(inherit.parent));
        child.exe = inherit.exe;
        child.parent = Some(inherit.parent);
        child.pgid = inherit.pgid;
        child.cwd = inherit.cwd;
        let process = &mut child;
        @PRIORITIES@
        assert_eq!(process.ioprio, 16391);
        assert_eq!(process.oom_score_adj, fs::procfs::oom_score_adj::Adj { value: 250, floor: 100 });
        assert_eq!((process.persona, process.login_tag), (0x20000, 77));
        assert_eq!(process.namespaces, crate::process::namespaces::Namespaces(7));
        child.limits = inherit.limits;
        child.environment = environment.iter().map(|v| v.to_vec()).collect();
        self.processes.0.insert(pid, child);
        Ok(Some(Thread))
    }
    @SPAWN_X86@
    @SPAWN_ARM@
}
thread_local! { static KERNEL: RefCell<Option<Manager>> = const { RefCell::new(None) }; }
// The library's own error numbers, at the path that its crate has them.
mod errno {
    pub enum Errno { EINVAL }
    impl From<Errno> for crate::libbreenix::error::Error {
        fn from(value: Errno) -> Self { match value { Errno::EINVAL => Self::Os(22) } }
    }
}
mod libbreenix {
    pub mod error {
        #[derive(Debug)] pub enum Error { Os(i32) }
        impl Error { pub fn from_syscall(value: i64) -> Result<u64, Self> { if value < 0 { Err(Self::Os((-value) as i32)) } else { Ok(value as u64) } } }
    }
    pub mod process {
        use super::error::Error;
        pub struct Pid(u64);
        impl Pid { fn from_raw(value: u64) -> Self { Self(value) } pub fn raw(self) -> u64 { self.0 } }
        mod nr { pub const SPAWN: u64 = 0x1234; }
        mod raw {
            pub unsafe fn syscall3(nr: u64, path: u64, _: u64, envp: u64) -> u64 {
                assert_eq!(nr, super::nr::SPAWN);
                assert_eq!(std::ffi::CStr::from_ptr(path as *const i8).to_bytes(), b"/usr/bin/bterm");
                let mut environment = Vec::new();
                let mut next = envp as *const *const i8;
                while !(*next).is_null() {
                    environment.push(std::ffi::CStr::from_ptr(*next).to_bytes());
                    next = next.add(1);
                }
                crate::KERNEL.with(|kernel| {
                    let mut kernel = kernel.borrow_mut();
                    let m = kernel.as_mut().unwrap();
                    m.events.push("spawn-syscall");
                    // This must still be the blocked compositor at the syscall.
                    let parent = m.processes.live_row(&crate::ProcessId(1)).unwrap();
                    assert!(parent.signals.is_blocked(crate::SIGTERM));
                    assert!(parent.signals.get_handler(crate::SIGTERM).is_handler());
                    let room = crate::task::process_task::ReclaimRoom;
                    let name = "bterm".into();
                    let parent = crate::ProcessId(1);
                    let path = b"/usr/bin/bterm";
                    let exe = std::sync::Arc::new(crate::fs::vfs::exec::Executable);
                    let (pid, _) = if m.arm {
                        m.spawn_arm(parent, name, &[][..], path, &[], &environment, Some(exe.clone()), room)
                    } else {
                        m.spawn_process(parent, name, &[][..], path, &[], &environment, Some(exe.clone()), room)
                    }.unwrap();
                    let child = m.processes.live_row(&pid).unwrap();
                    assert!(std::sync::Arc::ptr_eq(child.exe.as_ref().unwrap(), &exe));
                    assert_eq!(child.parent, Some(parent));
                    pid.as_u64()
                })
            }
        }
        @WRAPPER@
    }
    pub mod ui_clock { pub fn now_ns() -> u64 { 10 } }
}
#[path = "@ROOT@/userspace/programs/src/bwm/children.rs"] mod children;
enum HotkeyAction { Exec(Vec<u8>), Close, FocusNext, FocusPrev }
struct Window { chromeless: bool, title_len: usize, title: [u8; 1] }
fn show_error(_: &[u8], _: children::LaunchError) { panic!("unexpected launch error") }
@HOTKEY@

#[test]
fn child_term_is_deliverable_and_default_while_parent_remains_blocked() {
    for arm in [false, true] {
        let mut parent = Process::loaded().unwrap();
        parent.ioprio = 16391;
        parent.oom_score_adj = fs::procfs::oom_score_adj::Adj { value: 250, floor: 100 };
        parent.persona = 0x20000;
        parent.login_tag = 77;
        parent.namespaces = process::namespaces::Namespaces(7);
        // BPF_RET of SECCOMP_RET_ALLOW.
        let mut filter = process::seccomp::Compiler::new(1).unwrap();
        filter.push(process::seccomp::Insn { code: 6, jt: 0, jf: 0, k: 0x7fff_0000 }).unwrap();
        parent.signals.thread.entry.add(filter.finish().unwrap()).unwrap();
        parent.signals.block_signals(sig_mask(SIGTERM));
        parent.signals.set_handler(SIGTERM, SignalAction { handler: 0x1000, ..SignalAction::default() });
        parent.signals.set_pending(SIGTERM);
        assert_eq!(parent.signals.next_deliverable_signal(), None);
        let rows = BTreeMap::from([(ProcessId(1), parent)]);
        KERNEL.with(|k| *k.borrow_mut() = Some(Manager { processes: Rows(rows), arm, events: Vec::new() }));
        let mut children = children::Children::default();
        assert_eq!(execute_hotkey_action(&HotkeyAction::Exec(b"/usr/bin/bterm".to_vec()), &[], &mut children), None);
        assert!(!children.is_empty());
        KERNEL.with(|k| {
            let mut k = k.borrow_mut();
            let m = k.as_mut().unwrap();
            assert_eq!(m.events, ["spawn-syscall", "load-child"]);
            let child = m.processes.live_row_mut(&ProcessId(2)).unwrap();
            assert_eq!(child.signals.blocked(), 0);
            assert_eq!(child.signals.thread.entry.count(), 1, "a spawned child escapes its creator's seccomp filter");
            assert!(child.signals.get_handler(SIGTERM).is_default());
            child.signals.set_pending(SIGTERM);
            assert_eq!(child.signals.next_deliverable_signal(), Some(SIGTERM));
            assert_eq!(default_action(SIGTERM), SignalDefaultAction::Terminate);
            let parent = m.processes.live_row(&ProcessId(1)).unwrap();
            assert!(parent.signals.is_blocked(SIGTERM));
            assert!(parent.signals.get_handler(SIGTERM).is_handler());
            assert_eq!(parent.signals.next_deliverable_signal(), None);
        });
    }
}

// #4461: bwm starts a program with `spawn`; the launcher and Files use `spawnv`.
#[test]
fn an_app_starts_with_the_sessions_environment_in_the_users_home() {
    let session = std::env::var("SESSION").unwrap();
    for arm in [false, true] {
        for with_arguments in [false, true] {
            let mut parent = Process::loaded().unwrap();
            parent.ioprio = 16391;
            parent.oom_score_adj = fs::procfs::oom_score_adj::Adj { value: 250, floor: 100 };
            parent.persona = 0x20000;
            parent.login_tag = 77;
            parent.namespaces = process::namespaces::Namespaces(7);
            parent.cwd = SharedWorkingDir("/home/ud");
            parent.signals.block_signals(sig_mask(SIGTERM));
            parent.signals.set_handler(SIGTERM, SignalAction { handler: 0x1000, ..SignalAction::default() });
            let rows = BTreeMap::from([(ProcessId(1), parent)]);
            KERNEL.with(|k| *k.borrow_mut() = Some(Manager { processes: Rows(rows), arm, events: Vec::new() }));
            if with_arguments {
                let argv = [c"bterm".as_ptr().cast(), std::ptr::null()];
                libbreenix::process::spawnv(b"/usr/bin/bterm\0", argv.as_ptr()).unwrap();
            } else {
                execute_hotkey_action(&HotkeyAction::Exec(b"/usr/bin/bterm".to_vec()), &[], &mut children::Children::default());
            }
            KERNEL.with(|k| {
                let k = k.borrow();
                let child = k.as_ref().unwrap().processes.live_row(&ProcessId(2)).unwrap();
                assert_eq!(child.cwd.0, "/home/ud");
                for variable in session.split(' ') {
                    assert!(child.environment.iter().any(|v| v == variable.as_bytes()), "{variable} is missing");
                }
            });
        }
    }
}
