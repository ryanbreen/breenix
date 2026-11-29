//! E1-13: process and thread lifecycle refuse an allocation before the child
//! row is published or the TID is written, and the scheduler admits a thread
//! into room a reserve step made (E1 plan, E1-13 row; DEV-68(2), DEV-94(2)).
//!
//! These are structural checks of the kernel source, which the host cannot
//! run: each reads the order of steps a function keeps from its code with
//! comments removed.
use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The code of `rel` with `//` comments removed.
fn code(rel: &str) -> String {
    std::fs::read_to_string(repo().join(rel))
        .unwrap()
        .lines()
        .map(|line| line.split("//").next().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n")
}

/// The body of the first function named `name` in `text`, up to the next
/// line that closes an item at the indentation it opened with.
fn function<'a>(text: &'a str, name: &str) -> &'a str {
    let start = text
        .find(&format!("fn {name}("))
        .or_else(|| text.find(&format!("fn {name}<")))
        .unwrap_or_else(|| panic!("no fn {name}"));
    let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
    let indent = &text[line_start..start];
    let indent: String = indent.chars().take_while(|c| *c == ' ').collect();
    let close = format!("\n{indent}}}\n");
    let end = text[start..].find(&close).map_or(text.len(), |i| start + i + close.len());
    &text[start..end]
}

/// #3369: a deadline wait does not grow the timer heap. The timer heaps are
/// `DeadlineHeap`s, a push passes the liveness check its compaction uses,
/// and admission reserves room in each CPU's heap.
#[test]
fn the_scheduler_pushes_deadlines_only_into_reserved_heaps() {
    let scheduler = code("kernel/src/task/scheduler.rs");
    let rq = code("kernel/src/task/scheduler/rq.rs");
    for (name, text) in [("scheduler.rs", &scheduler), ("rq.rs", &rq)] {
        assert!(
            !text.contains("BinaryHeap<Reverse<(u64, u64)>>"),
            "{name} still keeps a timer heap as a bare BinaryHeap"
        );
    }
    assert!(scheduler.contains("[DeadlineHeap; MAX_CPUS]"), "TimerHeaps does not hold DeadlineHeaps");
    // Each file pushes a deadline in one place, `push_deadline`, which hands
    // the heap the liveness check its compaction uses.
    for (name, text, raw) in [
        ("scheduler.rs", &scheduler, "timer_heap.push("),
        ("rq.rs", &rq, ".heap().push("),
    ] {
        assert!(!text.contains(raw), "{name} pushes into a timer heap outside push_deadline");
        let push = function(text, "push_deadline");
        assert!(
            push.contains(".push(") && push.contains("timer_entry_live"),
            "{name}'s push_deadline does not pass the liveness check:\n{push}"
        );
    }
    let reserve = function(&scheduler, "reserve_admission_capacity");
    assert!(reserve.contains("timer_heap"), "admission does not reserve timer-heap room:\n{reserve}");
}

/// The allocating and refusable steps a lifecycle path must take before it
/// publishes the child or the new image: the infallible allocators the scan
/// knows, the scheduler copy, and the fallible forms E1-13 added.
const ALLOCATING_STEPS: &[&str] = &[
    "Box::new(", "Box::try_new", "Arc::new(", "Arc::try_new", "format!(", "String::from(",
    ".push(", ".insert(", ".extend(", ".to_vec(", ".collect(", "vec![",
    "publish_to_scheduler(", "try_publish_to_scheduler(", "reserve_admission(",
    "try_reserve", "try_format(", "try_string(", "try_box(", "try_arc(", "try_copy(",
    "try_fork(", "try_fork_child(", "try_inherit(", "try_root(", "try_to_vec(", "try_collect(",
];

/// The allocation-failure sweep's structural half (E1-13 decisions): in each
/// fork, clone, spawn and exec path, the allocations and refusals come
/// before the step that publishes the child row, writes its TID or commits
/// the new image. After that step the path takes no allocating step (the
/// pushes it makes go into room reserved earlier, through `push_reserved` or
/// `add_child`) and, for the row publications, has no error return.
#[test]
fn lifecycle_paths_allocate_only_before_publication() {
    let manager = code("kernel/src/process/manager.rs");
    let clone = code("kernel/src/syscall/clone.rs");
    let handlers = code("kernel/src/syscall/handlers.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    // (label, function body, publication step, whether a refusal may follow)
    let mut paths: Vec<(String, String, &str, bool)> = Vec::new();
    paths.push(("sys_clone_thread".into(), function(&clone, "sys_clone_thread").into(), "manager.insert_process(", false));
    for (label, body) in [
        ("x86 sys_fork_with_parent_context", function(&handlers, "sys_fork_with_parent_context")),
        ("aarch64 sys_fork_aarch64", function(&arm, "sys_fork_aarch64")),
    ] {
        paths.push((label.into(), body.into(), "finish_fork(", true));
    }
    for (label, body) in [
        ("x86 sys_spawn", function(&handlers, "sys_spawn")),
        ("aarch64 sys_spawn_aarch64", function(&arm, "sys_spawn_aarch64")),
    ] {
        paths.push((label.into(), body.into(), "spawn_process(", true));
    }
    // Both architectures' bodies of the manager functions.
    let bodies = |name: &str| -> Vec<String> {
        manager
            .match_indices(&format!("fn {name}("))
            .map(|(at, _)| {
                let line_start = manager[..at].rfind('\n').map_or(0, |i| i + 1);
                let indent: String = manager[line_start..at].chars().take_while(|c| *c == ' ').collect();
                let close = format!("\n{indent}}}\n");
                let end = manager[at..].find(&close).map_or(manager.len(), |i| at + i + close.len());
                manager[at..end].to_string()
            })
            .collect()
    };
    for (name, publication, refusal_after) in [
        ("complete_fork", "self.processes.insert(", false),
        ("complete_fork_aarch64", "self.processes.insert(", false),
        ("build_process_with_argv_at", "self.processes.insert(", false),
        ("exec_process", "self.transfer_address_space(", true),
        ("exec_process_with_argv", "self.transfer_address_space(", true),
    ] {
        let found = bodies(name);
        assert!(!found.is_empty(), "manager.rs has no fn {name}");
        for (index, body) in found.into_iter().enumerate() {
            paths.push((format!("{name} #{index}"), body, publication, refusal_after));
        }
    }
    let mut failures = Vec::new();
    for (label, body, publication, refusal_after) in &paths {
        let Some(at) = body.find(publication) else {
            failures.push(format!("{label}: no publication step `{publication}`"));
            continue;
        };
        let after = &body[at + publication.len()..];
        for step in ALLOCATING_STEPS {
            if after.contains(step) {
                failures.push(format!("{label}: `{step}` after `{publication}`"));
            }
        }
        if !refusal_after && (after.contains(")?") || after.contains("return Err") || after.contains("return SyscallResult::Err")) {
            failures.push(format!("{label}: a refusal after `{publication}`"));
        }
    }
    assert!(failures.is_empty(), "lifecycle steps after publication:\n{}", failures.join("\n"));
}

/// The bodies of the functions named `name` in `text`, one per architecture where both have one.
fn bodies(text: &str, name: &str) -> Vec<String> {
    text.match_indices(&format!("fn {name}("))
        .map(|(at, _)| {
            let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
            let indent: String = text[line_start..at].chars().take_while(|c| *c == ' ').collect();
            let close = format!("\n{indent}}}\n");
            let end = text[at..].find(&close).map_or(text.len(), |i| at + i + close.len());
            text[at..end].to_string()
        })
        .collect()
}

/// #3371 review, Critical: exec detaches a CLONE_FILES caller's descriptor
/// table (`unshare`) only as its last refusable step. A refusal after it
/// would return with the row on a private copy while its lockless lookup
/// still reads the table the peer keeps.
#[test]
fn exec_detaches_the_descriptor_table_last() {
    let manager = code("kernel/src/process/manager.rs");
    let mut failures = Vec::new();
    for name in ["exec_process", "exec_process_with_argv"] {
        for (index, body) in bodies(&manager, name).into_iter().enumerate() {
            let label = format!("{name} #{index}");
            let (Some(unshare), Some(transfer)) = (body.find(".unshare()"), body.find("self.transfer_address_space(")) else {
                failures.push(format!("{label}: no unshare or transfer step"));
                continue;
            };
            let between = &body[unshare + ".unshare()".len()..transfer];
            let between = between.trim_start().strip_prefix(".map_err(|_| \"exec allocation failed\")?;").unwrap_or(between);
            for step in ALLOCATING_STEPS {
                if between.contains(step) {
                    failures.push(format!("{label}: `{step}` after the unshare"));
                }
            }
            if between.contains(")?") || between.contains("return Err") {
                failures.push(format!("{label}: a refusal after the unshare"));
            }
        }
    }
    assert!(failures.is_empty(), "exec refuses after detaching its descriptor table:\n{}", failures.join("\n"));
}

/// #3371 review: clone makes the scheduler's copy of its child before the
/// row is ready, while the row's thread is still `Blocked`, so the copy it
/// publishes must be made `Ready` itself. A `Blocked` copy is not a waiting
/// placement to a pinned thread's home CPU (`rq::place_held`), which drops it.
#[test]
fn clone_publishes_a_ready_scheduler_copy() {
    let clone = code("kernel/src/syscall/clone.rs");
    let body = function(&clone, "sys_clone_thread");
    let copy = body.find("try_publish_to_scheduler()").expect("clone makes a scheduler copy");
    let spawn = body.find("spawn_admitted(scheduler_thread").expect("clone publishes the copy");
    let between: String = body[copy..spawn].chars().filter(|c| !c.is_whitespace()).collect();
    assert!(
        between.contains("scheduler_thread.state=crate::task::thread::ThreadState::Ready;"),
        "clone publishes its scheduler copy in the state the unpublished row's thread had"
    );
}

/// #3371 review: the runtime row builders (spawn and init, both
/// architectures) use the fallible process constructor and name copy.
/// `Process::new` is the boot form, which stops the kernel on a refusal.
#[test]
fn spawn_builds_its_row_with_the_fallible_constructor() {
    let manager = code("kernel/src/process/manager.rs");
    let found = bodies(&manager, "build_process_with_argv_at");
    assert_eq!(found.len(), 2, "one build_process_with_argv_at per architecture");
    let mut failures = Vec::new();
    for (index, body) in found.iter().enumerate() {
        for boot in ["Process::new(", "name.clone()"] {
            // A whole name: `UnpublishedProcess::new(` is the custody guard.
            let whole = body.match_indices(boot).any(|(at, _)| {
                !body[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_')
            });
            if whole {
                failures.push(format!("build_process_with_argv_at #{index}: `{boot}`"));
            }
        }
        if !body.contains("Process::try_new(") {
            failures.push(format!("build_process_with_argv_at #{index}: no Process::try_new"));
        }
    }
    assert!(failures.is_empty(), "a runtime row builder can stop the kernel on a refusal:\n{}", failures.join("\n"));
}

/// #3371 review: fork and fork-style clone snapshot the parent's thread
/// and name with fallible copies. `Thread::clone` copies the thread's owned
/// name infallibly, and so does `String::clone`.
#[test]
fn fork_copies_the_parent_thread_fallibly() {
    let manager = code("kernel/src/process/manager.rs");
    let mut failures = Vec::new();
    for name in ["begin_fork", "fork_process_with_page_table", "fork_process_with_context"] {
        let flat: String = function(&manager, name).chars().filter(|c| !c.is_whitespace()).collect();
        for copy in [
            ".ok_or(\"Parentprocesshasnomainthread\")?.clone()",
            "_parent_thread.clone()",
            "parent_thread=parent_thread.clone()",
            "parent.name.clone()",
        ] {
            if flat.contains(copy) {
                failures.push(format!("{name}: `{copy}`"));
            }
        }
    }
    assert!(failures.is_empty(), "fork copies the parent's thread or name infallibly:\n{}", failures.join("\n"));
}

/// #3371 review: CLONE_CHILD_SETTID is stored in the child's address space
/// before the row is published, where a refused copy-on-write frame can still
/// fail the clone. A store after `finish_fork` can only ignore the refusal.
#[test]
fn clone_stores_the_child_tid_before_publication() {
    let manager = code("kernel/src/process/manager.rs");
    let handlers = code("kernel/src/syscall/handlers.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let mut failures = Vec::new();
    for name in ["complete_fork", "complete_fork_aarch64"] {
        let body = function(&manager, name);
        match (body.find("store_child_set_tid("), body.find("self.processes.insert(")) {
            (Some(store), Some(insert)) if store < insert => {
                if !body[store..insert].contains("store_child_set_tid(memory, child_thread_id, child_pid)?") {
                    failures.push(format!("{name}: the store's refusal does not fail the fork"));
                }
            }
            _ => failures.push(format!("{name}: no CLONE_CHILD_SETTID store before the row insert")),
        }
    }
    for (label, body) in [
        ("x86 sys_fork_with_parent_context", function(&handlers, "sys_fork_with_parent_context")),
        ("aarch64 sys_fork_aarch64", function(&arm, "sys_fork_aarch64")),
    ] {
        if body.contains("store_child_tid(") {
            failures.push(format!("{label}: stores CLONE_CHILD_SETTID after the child is published"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// #3371 review: a refused peer list or pending-signal reservation in
/// exec's peer preparation is ENOMEM. EINTR is for an exec another exec or
/// an exit of the process marked first.
#[test]
fn exec_peer_preparation_refusal_is_enomem() {
    let delivery = code("kernel/src/signal/delivery.rs");
    let exec = code("kernel/src/syscall/exec.rs");
    let prepare = function(&delivery, "terminate_peers_for_exec");
    let flat: String = prepare.chars().filter(|c| !c.is_whitespace()).collect();
    let mut failures = Vec::new();
    for refusal in ["try_thread_group_peers(pid).ok()?", "reserve_exec_pending(capacity){returnNone;"] {
        if flat.contains(refusal) {
            failures.push(format!("terminate_peers_for_exec: `{refusal}` reports the refusal as an interrupted exec"));
        }
    }
    if !flat.contains("ENOMEM") {
        failures.push("terminate_peers_for_exec gives no ENOMEM".into());
    }
    let end = function(&exec, "end_other_threads");
    let end: String = end.chars().filter(|c| !c.is_whitespace()).collect();
    if end.contains("terminate_peers_for_exec(pid){returnErr(super::errno::EINTRasu64);") {
        failures.push("end_other_threads maps every preparation failure to EINTR".into());
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// #3371 review: exec queues the receipt for the roots it superseded into
/// reclaim-queue room it reserved before the commit. After the commit a
/// queue that cannot grow abandons the receipt, and the old roots leak.
#[test]
fn exec_queues_its_superseded_roots_into_reserved_room() {
    let handlers = code("kernel/src/syscall/handlers.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let mut failures = Vec::new();
    for (label, body) in [
        ("x86 sys_execv_with_frame", function(&handlers, "sys_execv_with_frame")),
        ("aarch64 sys_exec_aarch64", function(&arm, "sys_exec_aarch64")),
    ] {
        if body.contains("enqueue_process_reclaim(") {
            failures.push(format!("{label}: queues the superseded roots into unreserved room"));
        }
        let commits: Vec<usize> = body.match_indices("exec_process_with_argv(").map(|(at, _)| at).collect();
        let reserves: Vec<usize> = body.match_indices("reserve_process_reclaim(").map(|(at, _)| at).collect();
        let queues = body.matches("enqueue_reserved_process_reclaim(").count();
        if commits.is_empty() || queues != commits.len() || reserves.len() != commits.len() {
            failures.push(format!("{label}: {} commits, {} reservations, {} reserved queues", commits.len(), reserves.len(), queues));
        } else if reserves.iter().zip(&commits).any(|(reserve, commit)| reserve > commit) {
            failures.push(format!("{label}: reserves after the commit"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// #3371 review: a spawn's argv copy that fails (ENOMEM or EFAULT) fails
/// the call; it does not end argv early and launch the child with fewer
/// arguments. Only the NULL entry or the argument limit ends argv.
#[test]
fn spawn_argv_copy_failures_fail_the_call() {
    let handlers = code("kernel/src/syscall/handlers.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let mut failures = Vec::new();
    for (label, body) in [("x86 sys_spawn", function(&handlers, "sys_spawn")), ("aarch64 sys_spawn_aarch64", function(&arm, "sys_spawn_aarch64"))] {
        let flat: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        if flat.contains("Err(_)=>break") {
            failures.push(format!("{label}: a failed argv copy ends argv"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}
