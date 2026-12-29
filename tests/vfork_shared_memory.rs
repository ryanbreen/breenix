//! A vfork child runs on its parent's memory. What the kernel does for the two
//! of them is taken out of its source as it is and run on stand-ins for the
//! scheduler and the threads: who holds the parent, whose limits a mapping
//! change is held to, which failure turns a vfork into a fork, and what each
//! process reports of the memory.
use std::{fs, path::PathBuf, process::Command};

fn path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("kernel/src").join(name)
}

/// The text of the kernel's file `name` from `start` up to and with `end`.
fn between(name: &str, start: &str, end: &str) -> String {
    let source = fs::read_to_string(path(name)).unwrap();
    let at = source.find(start).unwrap_or_else(|| panic!("{name}: no {start}"));
    let len = source[at..].find(end).unwrap_or_else(|| panic!("{name}: no {end} after {start}"));
    source[at..at + len + end.len()].to_string()
}

fn run(name: &str, program: &str) {
    let dir = std::env::temp_dir().join(format!("breenix-{name}-{}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    let (source, binary) = (dir.join("case.rs"), dir.join("case"));
    fs::write(&source, program).unwrap();
    let built = Command::new("rustc").current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["--edition=2021", "-Aunused"]).arg(&source).arg("-o").arg(&binary).output().unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let ran = Command::new(&binary).output().unwrap();
    assert!(ran.status.success(), "{}", String::from_utf8_lossy(&ran.stderr));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_parent_waits_for_each_thread_and_each_child_on_its_memory() {
    let hold = between("syscall/clone.rs", "    child_process.vfork = match hold {", "\n    };\n");
    let program = r#"
#![feature(allocator_api)]
extern crate alloc;
use std::sync::atomic::{AtomicUsize, Ordering};
#[path = "@VFORK@"]
mod vfork;
mod memory { pub mod address_space { pub struct AddressSpace; } }
mod task {
    pub mod park {
        #[derive(PartialEq)]
        pub enum WaitEnd { Killed, Woken }
        pub enum WaitMode { Killable }
        pub fn wait(_: &super::waitqueue::WaitQueue, done: impl Fn() -> bool, _: Option<u64>, _: WaitMode) -> Result<WaitEnd, i32> {
            // Nothing here can end the wait: a parent that is still held says so by a kill.
            Ok(if done() { WaitEnd::Woken } else { crate::HELD.fetch_add(1, std::sync::atomic::Ordering::SeqCst); WaitEnd::Killed })
        }
        pub fn kill_pending() -> bool { false }
    }
    pub mod waitqueue {
        pub struct WaitQueue;
        impl WaitQueue {
            pub const fn new() -> Self { Self }
            pub fn try_reserve_waiters(&self, _: usize) -> bool { true }
            pub fn notify_all_deferred(&self) {}
        }
    }
    pub mod scheduler {
        pub struct Scheduler;
        impl Scheduler {
            pub fn ended_thread_runs_on(&self, _: &crate::memory::address_space::AddressSpace) -> bool {
                crate::ON_A_CPU.fetch_update(super::super::Ordering::SeqCst, super::super::Ordering::SeqCst, |n| n.checked_sub(1)).is_ok()
            }
        }
        pub fn with_scheduler<R>(f: impl FnOnce(&mut Scheduler) -> R) -> Option<R> { Some(f(&mut Scheduler)) }
    }
}
static HELD: AtomicUsize = AtomicUsize::new(0);
static ON_A_CPU: AtomicUsize = AtomicUsize::new(0);
const CLONE_THREAD: u64 = 0x10000;
const VM: u64 = 0x100;
#[derive(Default)]
struct Row { vfork: Option<vfork::Hold> }
fn child_of(parent: &Row, flags: u64, hold: Option<vfork::Hold>) -> Row {
    let mut child_process = Row::default();
    let is_thread = flags & CLONE_THREAD != 0;
@HOLD@
    child_process
}
fn held(wait: &vfork::Wait) -> bool {
    let before = HELD.load(Ordering::SeqCst);
    wait.wait(Some(&memory::address_space::AddressSpace));
    HELD.load(Ordering::SeqCst) != before
}
fn main() {
    let parent = Row::default();
    // A thread of the child outlives the child's first thread.
    let (wait, hold) = vfork::begin().unwrap();
    let child = child_of(&parent, VM, Some(hold));
    let thread = child_of(&child, VM | CLONE_THREAD, None);
    assert!(held(&wait), "the child runs");
    drop(child);
    assert!(held(&wait), "a thread of the child runs");
    drop(thread);
    // The last one is still on a CPU: the parent spins until it is not.
    ON_A_CPU.store(3, Ordering::SeqCst);
    assert!(!held(&wait));
    assert_eq!(ON_A_CPU.load(Ordering::SeqCst), 0, "the parent went on while a killed thread was on a CPU");

    // The child is killed while a vfork child of its own runs.
    let (wait, hold) = vfork::begin().unwrap();
    let child = child_of(&parent, VM, Some(hold));
    let (inner, hold) = vfork::begin().unwrap();
    let grandchild = child_of(&child, VM, Some(hold));
    assert!(held(&wait) && held(&inner));
    drop(child);
    assert!(held(&wait), "the grandchild runs on the memory");
    drop(grandchild);
    assert!(!held(&wait) && !held(&inner));

    // The other way around, the child goes on once the grandchild has ended.
    let (wait, hold) = vfork::begin().unwrap();
    let child = child_of(&parent, VM, Some(hold));
    let (inner, hold) = vfork::begin().unwrap();
    drop(child_of(&child, VM, Some(hold)));
    assert!(held(&wait) && !held(&inner));
    drop(child);
    assert!(!held(&wait));

    // A long chain, each parent killed, lets go within a small stack.
    std::thread::Builder::new().stack_size(64 * 1024).spawn(|| {
        let (first, hold) = vfork::begin().unwrap();
        let mut row = child_of(&Row::default(), VM, Some(hold));
        for _ in 0..100_000 {
            row = child_of(&row, VM, Some(vfork::begin().unwrap().1));
        }
        assert!(held(&first));
        drop(row);
        assert!(!held(&first));
    }).unwrap().join().unwrap();
}
"#;
    run("vfork-hold", &program.replace("@VFORK@", path("process/vfork.rs").to_str().unwrap()).replace("@HOLD@", &hold));
}

/// mmap, brk, stack growth, and mlock ask `caller_limits`, and none of them the
/// limits of the process that the space was made for.
#[test]
fn a_mapping_change_is_held_to_the_callers_limits() {
    let caller = between("memory/address_space.rs", "    pub fn caller_limits(", "\n    }\n");
    let program = r#"
use std::{cell::Cell, sync::Arc};
mod process { pub mod limits { pub struct Limits(pub u64); } }
use process::limits::Limits;
pub struct Space(u64);
impl Space { fn id(&self) -> u64 { self.0 } }
pub struct Thread { address_space: Option<Arc<Space>>, resource_limits: Option<Arc<Limits>> }
thread_local! { static CURRENT: Cell<Option<&'static Thread>> = const { Cell::new(None) }; }
mod per_cpu { pub fn current_thread() -> Option<&'static crate::Thread> { crate::CURRENT.get() } }
mod per_cpu_aarch64 { pub use crate::per_cpu::current_thread; }
struct Mapping { limits: Arc<Limits>, space: u64 }
impl Mapping {
@CALLER@
}
fn run_as(space: Option<u64>, limit: Option<u64>) {
    let thread = Thread { address_space: space.map(|id| Arc::new(Space(id))), resource_limits: limit.map(|n| Arc::new(Limits(n))) };
    CURRENT.set(Some(Box::leak(Box::new(thread))));
}
fn main() {
    let mapping = Mapping { limits: Arc::new(Limits(100)), space: 7 };
    assert_eq!(mapping.caller_limits().0, 100, "no thread runs yet");
    run_as(Some(7), Some(5));
    assert_eq!(mapping.caller_limits().0, 5, "a vfork child that lowered its limit");
    run_as(Some(7), Some(100));
    assert_eq!(mapping.caller_limits().0, 100, "its parent");
    run_as(Some(8), Some(5));
    assert_eq!(mapping.caller_limits().0, 100, "a process with other memory");
    run_as(None, None);
    assert_eq!(mapping.caller_limits().0, 100, "a kernel thread");
}
"#;
    run("caller-limits", &program.replace("@CALLER@", &caller));

    let sources = ["process/limits.rs", "memory/address_space.rs", "ipc/shmem.rs"].map(path).into_iter()
        .chain(fs::read_dir(path("syscall")).unwrap().map(|entry| entry.unwrap().path()));
    for file in sources.filter(|file| file.extension().is_some_and(|kind| kind == "rs")) {
        let text = fs::read_to_string(&file).unwrap();
        for wrong in ["mapping.limits.get(", "&mapping.limits,", ".mapping.limits,"] {
            assert!(!text.contains(wrong), "{}: {wrong}", file.display());
        }
    }
}

/// CLONE_VFORK holds the parent whether the child shares the memory or has a
/// copy of it. On the parent's own memory it is a plain fork for init alone:
/// any other refusal is the caller's answer.
#[test]
fn only_init_vforks_by_fork() {
    let make = between("syscall/clone.rs", "fn make(\n", "\n}\n");
    let program = r#"
mod memory { pub mod address_space { pub fn current() -> Option<std::sync::Arc<()>> { None } } }
mod process {
    pub mod vfork {
        pub struct Wait;
        impl Wait { pub fn wait(&self, _: Option<&()>) { crate::WAITS.set(crate::WAITS.get() + 1); } }
        #[derive(Clone)]
        pub struct Hold;
        pub fn begin() -> Result<(Wait, Hold), ()> { Ok((Wait, Hold)) }
    }
    pub mod ptrace { pub mod event { pub const FORK: u32 = 1; pub const VFORK: u32 = 2; } }
}
use process::{ptrace, vfork::Hold};
mod syscall {
    pub mod errno { pub const ENOMEM: i32 = 12; }
    /// Nobody traces the caller.
    pub mod ptrace {
        pub fn traced_registers(_: &crate::CpuContext) -> Option<()> { None }
        pub fn vforked(_: Option<()>, _: u64, wait: impl FnOnce()) { wait() }
    }
    pub mod clone {
        use crate::*;
        const CLONE_VM: u64 = 0x100;
        const CLONE_VFORK: u64 = 0x4000;
        const CLONE_THREAD: u64 = 0x10000;
pub @MAKE@
    }
}
thread_local! { static WAITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Child(u64);
impl Child { fn as_u64(self) -> u64 { self.0 } }
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Made { child: Child }
fn made(child: u64) -> Result<Made, u64> { Ok(Made { child: Child(child) }) }
pub struct CpuContext(u64);
#[derive(Clone)]
pub struct ForkClone { event: Option<u32>, vfork: Option<Hold> }
/// Answers as the program counter says: 1 for a bad stack, 2 for init, 3 for a child.
fn sys_clone_thread(_: u64, _: &ForkClone, context: CpuContext, _: Option<Hold>, refused_init: &mut bool) -> Result<Made, u64> {
    *refused_init = context.0 == 2;
    if context.0 == 3 { made(40) } else { Err(22) }
}
fn main() {
    // The child of `fork` is 50, plus its event, plus 10 if it holds its parent.
    let fork = |clone: ForkClone| made(50 + u64::from(clone.event.unwrap()) + 10 * u64::from(clone.vfork.is_some()));
    let ask = |flags, pc| {
        WAITS.set(0);
        let event = if flags & 0x4000 != 0 { ptrace::event::VFORK } else { ptrace::event::FORK };
        let answer = syscall::clone::make(flags, &mut ForkClone { event: Some(event), vfork: None }, || CpuContext(pc), fork);
        (answer, WAITS.get())
    };
    assert_eq!(ask(0x4100, 1), (Err(22), 0), "a child that is refused");
    assert_eq!(ask(0x4100, 2), (made(51), 0), "init");
    assert_eq!(ask(0x4100, 3), (made(40), 1));
    assert_eq!(ask(0x4000, 3), (made(62), 1), "on a copy of the memory");
    assert_eq!(ask(0, 3), (made(51), 0));
    assert_eq!(ask(0x100, 3), (made(40), 0));
    assert_eq!(ask(0x100, 2), (Err(22), 0), "init makes no other child on its memory");
}
"#;
    run("vfork-fallback", &program.replace("@MAKE@", &make));
}

/// The peak of resident memory is the address space's, and every process and
/// thread that ran there reports it. The page-time goes to one process at a
/// time. Debian 13's Linux gives the same peaks.
#[test]
fn the_peak_is_the_memorys_and_its_page_time_is_charged_once() {
    let spaces = between("task/thread.rs", "    pub fn leave_space(", "(BORROWED_SPACE, Ordering::Relaxed);\n    }\n");
    let borrowed = between("task/thread.rs", "const BORROWED_SPACE", ";\n");
    let totals = between("task/usage.rs", "pub struct Totals(", "\n}\n");
    let resources = between("syscall/rusage.rs", "fn resources(", "\n}\n");
    let program = r#"
use std::{cell::Cell, sync::{atomic::{AtomicU64, Ordering}, Arc, Mutex}};
mod memory { pub mod address_space { pub use crate::AddressSpace; } }
mod time { pub fn get_monotonic_time() -> u64 { crate::NOW.get() } }
mod process { pub fn manager() -> Option<&'static crate::Manager> { crate::MANAGER.get() } }
mod task {
    #[path = "@ACCOUNTING@"]
    pub mod accounting;
    pub mod scheduler { pub fn current_thread_id() -> Option<u64> { Some(1) } }
    pub mod usage {
        use super::accounting::Usage;
        use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
        #[derive(Default)]
@TOTALS@
        pub fn thread(minor: &u64) -> Usage { Usage { minor: *minor, ..Default::default() } }
        pub fn group(_: &crate::Manager, cpu: &crate::CpuAccount) -> Usage { cpu.finished.read() }
    }
}
use task::accounting::Resident;
pub struct Table { resident: Resident }
pub struct Tables { table: Option<Table> }
pub struct AddressSpace { id: u64, rows: Cell<usize>, tables: Mutex<Tables> }
impl AddressSpace {
    fn new(id: u64) -> Arc<Self> {
        Arc::new(Self { id, rows: Cell::new(1), tables: Mutex::new(Tables { table: Some(Table { resident: Resident::default() }) }) })
    }
    fn id(&self) -> u64 { self.id }
    fn rows(&self) -> usize { self.rows.get() }
    fn tables(&self) -> std::sync::MutexGuard<'_, Tables> { self.tables.try_lock().unwrap() }
    fn hold(&self, pages: u64) {
        let mut tables = self.tables();
        let resident = &mut tables.table.as_mut().unwrap().resident;
        while resident.pages < pages { resident.add(NOW.get()) }
        while resident.pages > pages { resident.remove(NOW.get()) }
    }
}
#[derive(Default)]
pub struct CpuAccount { finished: task::usage::Totals, waited: task::usage::Totals, resident_area: AtomicU64, counted_space: AtomicU64 }
@BORROWED@
impl CpuAccount {
@SPACES@
}
pub struct Signals { thread: u64 }
pub struct Process { cpu: Arc<CpuAccount>, address_space: Option<Arc<AddressSpace>>, signals: Signals }
pub struct Manager(Process);
impl Manager { fn find_process_by_thread(&self, _: u64) -> Option<(u64, &Process)> { Some((1, &self.0)) } }
thread_local! {
    static NOW: Cell<u64> = const { Cell::new(0) };
    static MANAGER: Cell<Option<&'static Manager>> = const { Cell::new(None) };
}
const RUSAGE_SELF: i64 = 0;
const RUSAGE_CHILDREN: i64 = -1;
const RUSAGE_THREAD: i64 = 1;
const EINVAL: i32 = 22;
const ESRCH: i32 = 3;
@RESOURCES@
/// A row's end, or its exec's way out of the space.
fn leave(cpu: &CpuAccount, space: &AddressSpace) {
    cpu.leave_space(space);
    space.rows.set(space.rows.get() - 1);
}
fn child_on(space: &AddressSpace) -> CpuAccount {
    let child = CpuAccount::default();
    child.borrow_space();
    space.rows.set(space.rows.get() + 1);
    child
}
fn kb(cpu: &CpuAccount) -> u64 { cpu.finished.read().maxrss }
fn area(cpu: &CpuAccount) -> u64 { cpu.resident_area.load(Ordering::Relaxed) }
fn asks(cpu: &Arc<CpuAccount>, space: &Arc<AddressSpace>) -> [u64; 2] {
    let row = Process { cpu: cpu.clone(), address_space: Some(space.clone()), signals: Signals { thread: 5 } };
    MANAGER.set(Some(Box::leak(Box::new(Manager(row)))));
    assert_eq!(resources(RUSAGE_THREAD).unwrap().minor, 5, "a thread's other counts are its own");
    [RUSAGE_THREAD, RUSAGE_SELF].map(|who| resources(who).unwrap().maxrss)
}
fn main() {
    // The parent peaked at 100 pages and holds 10. Its vfork child grows to 60,
    // or to 90, and is back at 10 when it ends.
    let space = AddressSpace::new(7);
    let parent = Arc::new(CpuAccount::default());
    space.hold(100);
    space.hold(10);
    for pages in [60, 90] {
        let child = child_on(&space);
        NOW.set(NOW.get() + 10);
        space.hold(pages);
        space.hold(10);
        leave(&child, &space);
        assert_eq!((kb(&child), area(&child)), (400, 0), "{pages}");
    }

    // The parent's worker ends after the large allocation was let go. No
    // thread's peak goes down, and none differs from the process's.
    assert_eq!(asks(&parent, &space), [400, 400]);
    space.rows.set(space.rows.get() + 1);
    leave(&parent, &space);
    assert_eq!(asks(&parent, &space), [400, 400]);
    assert_eq!(area(&parent), 10 * 20);

    // A child's exec: its new space held 30 pages for 5 ms before the commit.
    let child = child_on(&space);
    let image = AddressSpace::new(8);
    image.hold(30);
    NOW.set(25);
    leave(&child, &space);
    child.enter_new_space(&image);
    assert_eq!((kb(&child), area(&child)), (400, 0));
    NOW.set(35);
    leave(&child, &image);
    assert_eq!((kb(&child), area(&child)), (400, 30 * 10));

    // The parent is killed first: the rest is the child's that stays there.
    let child = child_on(&space);
    leave(&parent, &space);
    assert_eq!((kb(&parent), area(&parent)), (400, 10 * 35));
    NOW.set(37);
    leave(&child, &space);
    assert_eq!((kb(&child), area(&child)), (400, 10 * 2));
}
"#;
    let program = program.replace("@ACCOUNTING@", path("task/accounting.rs").to_str().unwrap()).replace("@TOTALS@", &totals)
        .replace("@BORROWED@", &borrowed).replace("@SPACES@", &spaces).replace("@RESOURCES@", &resources);
    run("shared-peak", &program);
}
