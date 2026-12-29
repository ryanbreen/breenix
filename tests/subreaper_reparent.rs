//! Host checks of the production reaper state, lifecycle constructors and ancestor choice.
//! Run with `rustc --edition=2021 --test tests/subreaper_reparent.rs -o /tmp/subreaper-tests`.

use std::{fs, path::PathBuf, process::Command};

const PROCESS: &str = include_str!("../kernel/src/process/process.rs");
const MANAGER: &str = include_str!("../kernel/src/process/manager.rs");
const CLONE: &str = include_str!("../kernel/src/syscall/clone.rs");

fn item<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).unwrap_or_else(|| panic!("missing {signature}"));
    let brace = start + source[start..].find('{').unwrap();
    let mut depth = 0;
    for (offset, byte) in source[brace..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => depth -= 1,
            _ => {}
        }
        if depth == 0 {
            return &source[start..=brace + offset];
        }
    }
    panic!("unclosed {signature}");
}

fn reaper_state() -> String {
    let relatives = item(PROCESS, "struct Relatives");
    let deaths = item(PROCESS, "struct ParentDeaths");
    format!("use crate::people::{{Kuid, ProcessId}};\npub type ParentDeath = (u32, ProcessId, Kuid);\n{}\n{relatives}\n{deaths}\n{}",
        item(PROCESS, "pub struct ReaperState"), item(PROCESS, "impl ReaperState"))
}

const SYNC: &str = r#"
#[allow(dead_code)]
pub mod sync {
    pub struct SpinLock<T>(std::sync::Mutex<T>);
    impl<T> SpinLock<T> {
        pub const fn new(value: T) -> Self { Self(std::sync::Mutex::new(value)) }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
    }
}
"#;

/// The kernel's names for a parent that ended.
fn people() -> String {
    let ids = std::env::current_dir().unwrap().join("kernel/src/fs/ids.rs");
    format!(r#"
#[allow(dead_code)]
pub mod people {{
    #[path = {ids:?}]
    mod ids;
    pub use ids::Kuid;
    #[derive(Clone, Copy, Debug, PartialEq)]
    pub struct ProcessId(pub u64);
    impl ProcessId {{ pub fn new(id: u64) -> Self {{ Self(id) }} }}
}}
"#)
}

/// `Process::new(` and its fallible form `Process::try_new(` (E1-13).
fn process_new_count(source: &str) -> usize {
    ["Process::new(", "Process::try_new("].iter().map(|constructor| {
        source.match_indices(constructor).filter(|(offset, _)| {
            !source[..*offset].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_')
        }).count()
    }).sum()
}

fn run_production(source: String) {
    let dir = std::env::temp_dir().join(format!("breenix-subreaper-{}-{:?}", std::process::id(), std::thread::current().id()));
    fs::create_dir_all(&dir).unwrap();
    let path = dir.join("cases.rs");
    // The production constructors allocate fallibly (E1-13).
    fs::write(&path, format!("#![feature(allocator_api)]\n{SYNC}\n{}\n{source}", people())).unwrap();
    let result = Command::new("rustc")
        .args(["--edition=2021", "-Dwarnings", "--test"])
        .arg(&path).arg("-o").arg(dir.join("cases"))
        .output().unwrap();
    assert!(result.status.success(), "{}", String::from_utf8_lossy(&result.stderr));
    let result = Command::new(dir.join("cases")).output().unwrap();
    assert!(result.status.success(), "{}{}", String::from_utf8_lossy(&result.stdout), String::from_utf8_lossy(&result.stderr));
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn production_prctl_requests() {
    let root = std::env::current_dir().unwrap();
    let path = root.join("kernel/src/syscall/prctl.rs");
    assert!(path.exists(), "missing shared prctl handler");
    let comm = root.join("kernel/src/process/comm.rs");
    let state = reaper_state();
    run_production(format!(r#"
extern crate alloc;
{state}
pub mod task {{ pub mod scheduler {{
    pub fn current_thread_id() -> Option<u64> {{ Some(9) }}
}} }}
pub mod signal {{ pub mod constants {{ pub const NSIG: u32 = 64; }} }}
pub mod process {{
    #[allow(dead_code)]
    #[path = {comm:?}]
    pub mod comm;
    pub mod process {{ pub use crate::ReaperState; }}
    #[derive(Clone, Copy, PartialEq)]
    pub struct ProcessId(u64);
    impl ProcessId {{ pub fn as_u64(self) -> u64 {{ self.0 }} }}
    pub struct Cred(bool);
    impl Cred {{
        pub fn dumpable(&self) -> bool {{ self.0 }}
        pub fn set_dumpable(&mut self, dumpable: bool) {{ self.0 = dumpable; }}
    }}
    pub struct Row {{ pub reaper: super::ReaperState, pub thread_group_id: Option<u64>, pub cred: Cred, pub comm: comm::Comm }}
    impl Row {{
        pub fn new(thread_group_id: Option<u64>) -> Self {{
            Self {{ reaper: super::ReaperState::try_new_process().unwrap(), thread_group_id, cred: Cred(true), comm: comm::Comm::new(b"cases") }}
        }}
    }}
    // The caller is thread 9 of process 10. `others` are rows it must reach
    // through its group alone.
    pub struct Manager {{ pub row: Row, pub others: Vec<(u64, Row)> }}
    impl Manager {{
        pub fn find_process_by_thread(&self, tid: u64) -> Option<(ProcessId, &Row)> {{
            (tid == 9).then_some((ProcessId(10), &self.row))
        }}
        pub fn find_process_by_thread_mut(&mut self, tid: u64) -> Option<(ProcessId, &mut Row)> {{
            (tid == 9).then_some((ProcessId(10), &mut self.row))
        }}
        pub fn group_rows_mut(&mut self, group: u64) -> impl Iterator<Item = &mut Row> {{
            std::iter::once((10, &mut self.row)).chain(self.others.iter_mut().map(|(id, row)| (*id, row)))
                .filter(move |(id, row)| row.thread_group_id.unwrap_or(*id) == group).map(|(_, row)| row)
        }}
    }}
    pub fn manager() -> std::sync::MutexGuard<'static, Option<Manager>> {{
        static MANAGER: std::sync::Mutex<Option<Manager>> = std::sync::Mutex::new(None);
        MANAGER.lock().unwrap()
    }}
    // The login-session tag's handlers answer with distinct values, so a
    // request reaching the wrong one shows.
    pub mod login_tag {{
        pub fn set(tag: u64) -> Result<u64, u64> {{ Err(1000 + tag) }}
        pub fn get(out: u64) -> Result<u64, u64> {{ Err(2000 + out) }}
        pub fn kill(tag: u64, sig: u64) -> crate::syscall::SyscallResult {{
            crate::syscall::SyscallResult::Err(3000 + tag * 100 + sig)
        }}
    }}
}}
pub mod memory {{ pub mod heap {{
    pub const PR_HEAP_CASE: u64 = 0x4252_000a;
    pub fn sys_heap_case(_: u64) -> crate::syscall::SyscallResult {{ panic!("unexpected heap case") }}
}} }}
pub mod syscall {{
    #[derive(Debug, PartialEq)]
    pub enum SyscallResult {{ Ok(u64), Err(u64) }}
    pub mod errno {{ pub const EINVAL: i32 = 22; pub const ENOSYS: i32 = 38; pub const ESRCH: i32 = 3; }}
    pub mod userptr {{
        pub fn copy_to_user<T: Copy>(ptr: *mut T, value: &T) -> Result<(), u64> {{
            if (ptr as usize) < 4096 {{ return Err(14); }}
            unsafe {{ ptr.write_unaligned(*value); }}
            Ok(())
        }}
        pub fn copy_from_user<T: Copy>(ptr: *const T) -> Result<T, u64> {{
            if (ptr as usize) < 4096 {{ Err(14) }} else {{ Ok(unsafe {{ ptr.read_unaligned() }}) }}
        }}
    }}
    // The capability requests' handler takes PR_SET_NO_NEW_PRIVS here, and
    // answers with its arguments, so a request that lost one shows.
    pub mod capability {{
        pub fn prctl(option: u32, args: [u64; 4]) -> Option<crate::syscall::SyscallResult> {{
            (option == 38).then(|| crate::syscall::SyscallResult::Err(args[0] * 1000 + args[1] * 100 + args[2] * 10 + args[3]))
        }}
    }}
    pub mod seccomp {{
        pub fn prctl(_: u32, _: u64, _: u64) -> Option<crate::syscall::SyscallResult> {{ None }}
    }}
    #[path = {path:?}]
    pub mod prctl;
}}
#[test]
fn requests() {{
    use syscall::{{prctl, SyscallResult::{{Ok, Err}}}};
    let sys_prctl = |option, a, b| prctl::sys_prctl(option, a, b, 0, 0);
    *process::manager() = Some(process::Manager {{
        row: process::Row::new(None),
        others: vec![(11, process::Row::new(Some(10))), (12, process::Row::new(None))],
    }});
    let mut value = [99i32, 123i32];
    assert_eq!(sys_prctl(37, value.as_mut_ptr() as u64, 0), Ok(0));
    assert_eq!(value, [0, 123]);
    // The numbers that were Breenix's own are no requests now.
    for option in [0, 5, 0x42520001, 0x42520007, 0x42520008, u64::MAX] {{
        assert_eq!(sys_prctl(option, 0, 0), Err(22));
    }}
    let mut name = [0xffu8; 17];
    assert_eq!(sys_prctl(15, b"a_rather_long_name\0".as_ptr() as u64, 0), Ok(0));
    assert_eq!(sys_prctl(16, name.as_mut_ptr() as u64, 0), Ok(0));
    assert_eq!(&name, b"a_rather_long_n\0\xff");
    assert_eq!(sys_prctl(36, 2, 0), Ok(0));
    assert_eq!(sys_prctl(37, value.as_mut_ptr() as u64, 0), Ok(0));
    assert_eq!(value, [1, 123]);
    assert_eq!(sys_prctl(37, 0, 0), Err(14));
    assert_eq!(sys_prctl(36, 0, 0), Ok(0));
    assert_eq!(sys_prctl(37, value.as_mut_ptr() as u64, 0), Ok(0));
    assert_eq!(value, [0, 123]);
    // PR_SET_PDEATHSIG(2const): a signal, or 0 for none. It is the process's, and
    // no fork child's.
    assert_eq!(sys_prctl(2, value.as_mut_ptr() as u64, 0), Ok(0));
    assert_eq!(value, [0, 123]);
    assert_eq!(sys_prctl(1, 65, 0), Err(22));
    assert_eq!(sys_prctl(1, 64, 0), Ok(0));
    assert_eq!(sys_prctl(2, value.as_mut_ptr() as u64, 0), Ok(0));
    assert_eq!(value, [64, 123]);
    assert_eq!(sys_prctl(2, 0, 0), Err(14));
    {{
        let manager = process::manager();
        let row = &manager.as_ref().unwrap().row.reaper;
        assert_eq!(row.share_thread().death_signal(), 64);
        assert!(row.same_process(&row.share_thread()));
        let child = row.try_fork_child().unwrap();
        assert!(child.death_signal() == 0 && !child.same_process(row));
        child.parent_ended(ProcessId(10), Kuid::ROOT);
        assert_eq!(child.take_parent_death(), None);
        row.parent_ended(ProcessId(10), Kuid::stored(1000));
        assert_eq!(row.take_parent_death(), Some((64, ProcessId(10), Kuid::stored(1000))));
        assert_eq!(row.take_parent_death(), None);
    }}
    assert_eq!(sys_prctl(1, 0, 0), Ok(0));
    assert_eq!(sys_prctl(2, value.as_mut_ptr() as u64, 0), Ok(0));
    assert_eq!(value, [0, 123]);
    // PR_SET_DUMPABLE(2const): 0 or 1, for each thread of the caller's process
    // and for no other process.
    let settings = || {{
        let manager = process::manager();
        let manager = manager.as_ref().unwrap();
        let mut all = vec![manager.row.cred.dumpable()];
        all.extend(manager.others.iter().map(|(_, row)| row.cred.dumpable()));
        all
    }};
    assert_eq!(sys_prctl(3, 0, 0), Ok(1));
    assert_eq!(sys_prctl(4, 0, 0), Ok(0));
    assert_eq!(sys_prctl(3, 0, 0), Ok(0));
    assert_eq!(settings(), [false, false, true]);
    assert_eq!(sys_prctl(4, 2, 0), Err(22));
    assert_eq!(settings(), [false, false, true]);
    assert_eq!(sys_prctl(4, 1, 0), Ok(0));
    assert_eq!(settings(), [true, true, true]);
    // Exercise the other state constructors here too, with warnings denied.
    let state = ReaperState::try_new_process().unwrap();
    assert!(!state.try_fork_child().unwrap().is_subreaper());
    assert!(!state.share_thread().is_subreaper());
    *process::manager() = None;
    assert_eq!(sys_prctl(36, 1, 0), Err(3));
    assert_eq!((sys_prctl(3, 0, 0), sys_prctl(4, 1, 0)), (Err(3), Err(3)));
    // PR_SCHED_CORE is refused with EINVAL, the option read as an int.
    assert_eq!(sys_prctl(62, 0, 0), Err(22));
    assert_eq!(sys_prctl(0x1_0000_003e, 1, 0), Err(22));
    assert_eq!(sys_prctl(0x4252000b, 7, 0), Err(1007));
    assert_eq!(sys_prctl(0x4252000c, 8, 0), Err(2008));
    assert_eq!(sys_prctl(0x4252000d, 4, 9), Err(3409));
    assert_eq!(prctl::sys_prctl(38, 1, 2, 3, 4), Err(1234));
    assert_eq!(prctl::sys_prctl(0x1_0000_0026, 1, 2, 3, 4), Err(1234));
}}
"#));
}

#[test]
fn production_constructors_exec_and_ancestor_selection() {
    let process_impl = &PROCESS[PROCESS.find("impl Process {").unwrap()..];
    // What this check leaves out of the state goes unused here.
    let pieces = format!("#[allow(dead_code)]\nmod state {{\n{}\n}}\nuse state::ReaperState;\n{}",
        reaper_state(), item(PROCESS, "pub fn select_child_reaper"));
    let new = item(process_impl, "pub fn new(");
    let with_fd_table = item(process_impl, "fn try_with_fd_table(");
    let starting_with = item(process_impl, "fn try_starting_with(");
    let allocation = item(starting_with, "Process {");
    let fields = allocation.lines().filter(|line| {
        ["reaper:", "forked_without_exec:", "vfork:", "has_exec:", "limits:", "ioprio:", "persona:", "login_tag:", "comm:", "exit_signal:", "shared_handlers:"].iter()
            .any(|field| line.trim_start().starts_with(field))
    }).collect::<Vec<_>>().join("\n").replace("super::limits::", "limits::").replace("super::persona::", "persona::").replace("super::comm::", "comm::");
    assert_eq!(fields.lines().count(), 11);
    // Project only unrelated row fields out of the literal. Keep the production
    // reaper and image-lifetime initializers, fork constructor and exec method.
    let starting_with = starting_with.replace(allocation, &format!("Process {{\n{fields}\n}}"))
        .replacen('{', "{ let _ = (&id, &name, &entry_point, &fd_table);", 1);
    let project = |text: &str| text.lines()
        .filter(|line| !["cred:", "cwd:", "cwd,", "signals:", "signals,"].iter().any(|field| line.trim_start().starts_with(field)))
        .collect::<Vec<_>>().join("\n").replace("super::limits::", "limits::");
    let with_fd_table = project(with_fd_table);
    let fork = project(item(process_impl, "pub fn try_fork_child(")).replace("child.namespaces = parent.namespaces.clone();", "");
    let methods = [new, &with_fd_table, &starting_with, &fork,
        item(process_impl, "pub fn note_exec(")].join("\n");
    let comm = std::env::current_dir().unwrap().join("kernel/src/process/comm.rs");
    run_production(format!(r#"
extern crate alloc;
type ProcessId = u64;
type String = alloc::string::String;
type VirtAddr = u64;
struct FdTable;
struct Start {{ reaper: ReaperState, limits: std::sync::Arc<limits::Limits> }}
impl FdTable {{ fn new() -> Self {{ Self }} }}
// The row's limits: a fork child gets its own copy of the parent's values.
mod limits {{
    use std::sync::atomic::{{AtomicU64, Ordering}};
    pub struct Limits(pub AtomicU64);
    impl Limits {{
        pub fn try_new() -> Result<std::sync::Arc<Self>, std::alloc::AllocError> {{
            Ok(std::sync::Arc::new(Self(AtomicU64::new(0))))
        }}
        pub fn try_inherit(&self) -> Result<std::sync::Arc<Self>, std::alloc::AllocError> {{
            Ok(std::sync::Arc::new(Self(AtomicU64::new(self.0.load(Ordering::Acquire)))))
        }}
    }}
}}
{pieces}
pub mod signal {{ pub mod constants {{ pub const SIGCHLD: u32 = 17; }} }}
#[allow(dead_code)]
#[path = {comm:?}]
mod comm;
// The execution domain's default (process::persona).
mod persona {{ pub const PER_LINUX: u32 = 0; }}
// What a vfork's parent waits for (process::vfork).
struct Hold(std::sync::Arc<std::sync::atomic::AtomicBool>);
impl Drop for Hold {{ fn drop(&mut self) {{ self.0.store(true, std::sync::atomic::Ordering::Release); }} }}
struct Process {{
    vfork: Option<Hold>,
    reaper: ReaperState, forked_without_exec: bool, has_exec: bool, limits: std::sync::Arc<limits::Limits>,
    ioprio: u16, persona: u32, login_tag: u64,
    comm: comm::Comm, exit_signal: u8, shared_handlers: Option<std::sync::Arc<()>>,
}}
impl Process {{
    {methods}
}}
#[test]
fn lifecycle() {{
    let mut parent = Process::new(10, String::new(), 0);
    assert!(!parent.reaper.is_subreaper());
    parent.reaper.set_subreaper(true);
    parent.limits.0.store(7, std::sync::atomic::Ordering::Release);
    assert_eq!((parent.ioprio, parent.persona, parent.login_tag), (0, persona::PER_LINUX, 0));
    (parent.ioprio, parent.persona, parent.login_tag) = (16391, 0x20000, 77);
    let child = Process::try_fork_child(11, String::new(), 0, &parent, FdTable).unwrap();
    // A fork child carries the I/O priority, execution domain, and login-session tag.
    assert_eq!((child.ioprio, child.persona, child.login_tag), (16391, 0x20000, 77));
    assert!(child.forked_without_exec);
    assert_eq!(child.limits.0.load(std::sync::atomic::Ordering::Acquire), 7);
    assert!(!std::sync::Arc::ptr_eq(&child.limits, &parent.limits));
    assert!(!child.reaper.is_subreaper());
    assert!(parent.reaper.is_subreaper());
    assert!(child.vfork.is_none());
    let went_on = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    parent.vfork = Some(Hold(went_on.clone()));
    // clone(2): the end of a process that has run a program is told by SIGCHLD.
    (parent.exit_signal, parent.shared_handlers) = (10, Some(std::sync::Arc::new(())));
    parent.note_exec();
    assert_eq!((parent.exit_signal, parent.shared_handlers.is_none()), (17, true));
    assert_eq!(parent.comm.as_bytes(), b"");
    assert!(went_on.load(std::sync::atomic::Ordering::Acquire) && parent.vfork.is_none());
    assert!(parent.has_exec);
    assert!(!parent.forked_without_exec);
    assert!(parent.reaper.is_subreaper());
    let thread = parent.reaper.share_thread();
    thread.set_subreaper(false);
    assert!(!parent.reaper.is_subreaper());
    assert!(!Process::new(12, String::new(), 0).reaper.is_subreaper());
}}
#[test]
fn nearest_live_ancestor_or_init() {{
    // id -> (parent, live, subreaper), nearest first: 30 -> 20 -> 10 -> 1.
    let mut rows = std::collections::BTreeMap::from([
        (30, (Some(20), true, false)),
        (20, (Some(10), true, false)),
        (10, (Some(1), true, false)),
        (1, (None, true, false)),
    ]);
    let choose = |rows: &std::collections::BTreeMap<u64, (Option<u64>, bool, bool)>|
        select_child_reaper(Some(20), Some(1), rows.len(), |pid| rows.get(&pid).copied());
    assert_eq!(choose(&rows), Some(1));
    rows.get_mut(&10).unwrap().2 = true;
    assert_eq!(choose(&rows), Some(10));
    rows.get_mut(&20).unwrap().2 = true;
    assert_eq!(choose(&rows), Some(20));
    rows.get_mut(&20).unwrap().1 = false;
    assert_eq!(choose(&rows), Some(10));
    rows.get_mut(&10).unwrap().1 = false;
    assert_eq!(choose(&rows), Some(1));
    assert_eq!(select_child_reaper(None, None, 0, |_| None), None);
    assert_eq!(select_child_reaper(Some(99), Some(1), 1, |_| None), Some(1));
    assert_eq!(select_child_reaper(Some(20), None, 1, |_| Some((None, true, true))), Some(20));
    assert_eq!(select_child_reaper(Some(20), Some(1), 4, |_| Some((Some(20), false, true))), Some(1));
}}
"#));
}

#[test]
fn fork_paths_use_the_child_constructor_and_exec_keeps_state() {
    for name in ["fork_process_with_page_table", "begin_fork", "fork_process_with_context"] {
        let body = item(MANAGER, &format!("fn {name}("));
        assert!(body.contains("Process::try_fork_child("), "{name} bypasses fork-child state");
        assert!(!body.contains("Process::new("), "{name} uses a new-process constructor");
    }
    let arm = item(MANAGER, "fn fork_process_aarch64(");
    assert!(arm.contains("self.begin_fork("));
    assert!(!arm.contains("Process::new("));
    assert!(CLONE.contains("Process::try_fork_child("));
    assert!(CLONE.contains("child_process.reaper = parent.reaper.share_thread()"));
    // Inventory constructor sites, including future fork/clone functions.
    assert_eq!(process_new_count(MANAGER), 4, "new fork path bypassed the constructor");
    assert_eq!(process_new_count(CLONE), 0);
    assert_eq!(MANAGER.matches("process.note_exec()").count(), 4);
    for body in MANAGER.split("fn exec_process").skip(1) {
        let body = item(&format!("fn exec_process{body}"), "fn exec_process").to_owned();
        assert!(body.contains("process.note_exec()"));
        assert!(!body.contains(".reaper ="));
        assert!(!body.contains("Process::new("));
    }
    let reparent = item(MANAGER, "fn reparent_children_to_init(");
    assert!(reparent.contains("select_child_reaper("));
    assert!(reparent.contains("self.processes.reaper_ancestor(&pid, &pids)"));
    assert!(reparent.contains("process.parent = Some(reaper)"));
    // The adopter's list takes the children's nodes in the exit's settle
    // step, after the orphaned groups are marked (E1-13b).
    let settle = item(MANAGER, "fn settle_exit_children(");
    assert!(settle.contains("reparent_children_to_init(exiting, &children)"));
    assert!(settle.contains("live_row_mut(&adopter)"));
    assert!(settle.contains("row.children.append(&mut children)"));
}

#[test]
fn shared_dispatch_and_public_request_ids() {
    let root = PathBuf::from(file!()).parent().unwrap().parent().unwrap().to_owned();
    let dispatch = fs::read_to_string(root.join("kernel/src/syscall/mod.rs")).unwrap();
    assert!(dispatch.contains("pub const PRCTL_SYSCALL_NUMBER: u64 = 157;"));
    assert!(dispatch.contains("pub const PRCTL_SYSCALL_NUMBER: u64 = 167;"));
    assert!(item(&dispatch, "pub fn dispatch_numbered(").contains("PRCTL_SYSCALL_NUMBER => prctl::sys_prctl(a[0], a[1], a[2], a[3], a[4])"));
    let prctl = fs::read_to_string(root.join("kernel/src/syscall/prctl.rs")).unwrap();
    assert!(prctl.contains("const PR_SET_CHILD_SUBREAPER: u64 = 36;"));
    assert!(prctl.contains("const PR_GET_CHILD_SUBREAPER: u64 = 37;"));
    let wrappers = fs::read_to_string(root.join("libs/libbreenix/src/process.rs")).unwrap();
    assert!(wrappers.contains("pub const PR_SET_CHILD_SUBREAPER: i32 = 36;"));
    assert!(wrappers.contains("pub const PR_GET_CHILD_SUBREAPER: i32 = 37;"));
    assert!(wrappers.contains("pub fn set_child_subreaper("));
    assert!(wrappers.contains("pub fn get_child_subreaper("));
}
