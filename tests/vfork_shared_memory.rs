//! A vfork child runs on its parent's memory. What the kernel does for the two
//! of them is taken out of its source as it is and run on stand-ins for the
//! scheduler and the threads: who holds the parent, whose limits a mapping
//! change is held to, and which failure turns a vfork into a fork.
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

/// vfork is a fork for init alone: any other refusal is the caller's answer.
#[test]
fn only_init_vforks_by_fork() {
    let vfork = between("syscall/clone.rs", "pub fn sys_vfork(", "\n}\n");
    let program = r#"
mod memory { pub mod address_space { pub fn current() -> Option<std::sync::Arc<()>> { None } } }
mod process { pub mod vfork {
    pub struct Wait;
    impl Wait { pub fn wait(&self, _: Option<&()>) { crate::WAITS.set(crate::WAITS.get() + 1); } }
    pub struct Hold;
    pub fn begin() -> Result<(Wait, Hold), ()> { Ok((Wait, Hold)) }
} }
mod syscall {
    pub mod errno { pub const EINVAL: i32 = 22; pub const ENOMEM: i32 = 12; }
    pub mod clone {
        use crate::*;
        const CLONE_VM: u64 = 0x100;
@VFORK@
    }
}
thread_local! { static WAITS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) }; }
#[derive(Debug, PartialEq)]
pub enum SyscallResult { Ok(u64), Err(u64) }
#[derive(Default)]
pub struct CpuContext { rax: u64, rsp: u64, rip: u64, x0: u64, sp_el0: u64, elr_el1: u64 }
pub struct ForkClone;
impl ForkClone { fn apply_to_context(&self, _: &mut CpuContext) {} }
pub struct Vfork<'a> { context: CpuContext, hold: process::vfork::Hold, clone: &'a ForkClone, refused_init: &'a mut bool }
/// Answers as the program counter says: 1 for a bad stack, 2 for init, 3 for a child.
pub fn sys_clone_thread(_: u64, _: u64, pc: u64, _: u64, _: u64, _: u64, vfork: Option<Vfork<'_>>) -> SyscallResult {
    match pc {
        1 => SyscallResult::Err(22),
        2 => { *vfork.unwrap().refused_init = true; SyscallResult::Err(22) }
        _ => SyscallResult::Ok(40),
    }
}
fn main() {
    let ask = |flags, pc| syscall::clone::sys_vfork(flags, &ForkClone, || CpuContext { rip: pc, elr_el1: pc, ..Default::default() });
    assert_eq!(ask(0x4100, 1), Some(SyscallResult::Err(22)), "a child stack that is no user address");
    assert_eq!(ask(0x4100, 2), None, "init");
    assert_eq!(WAITS.get(), 0);
    assert_eq!(ask(0x4100, 3), Some(SyscallResult::Ok(40)));
    assert_eq!(WAITS.get(), 1);
    assert_eq!(ask(0x4000, 3), None, "no CLONE_VM");
}
"#;
    run("vfork-fallback", &program.replace("@VFORK@", &vfork));
}
