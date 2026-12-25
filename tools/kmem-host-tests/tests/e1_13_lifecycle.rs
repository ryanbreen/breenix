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

/// #3369 (DEV-110(2)): a full heap's compaction drops the entry of a wait a
/// wake ended and leaves the thread's `timer_pop` record armed. A timed wait
/// re-armed at the same deadline therefore counts its earlier entry only if
/// the heap still holds it (`DeadlineHeap::holds`); trusting the record alone
/// sleeps with no entry, and the deadline does not expire. Each function that
/// skips the push for an armed wait checks the heap, on both paths.
#[test]
fn a_rearmed_timed_wait_counts_its_entry_only_while_the_heap_holds_it() {
    let scheduler = code("kernel/src/task/scheduler.rs");
    let rq = code("kernel/src/task/scheduler/rq.rs");
    // The deciders: `Scheduler::block_current_for_timer` (the whole-scheduler
    // path) and `rq::block_current` (a CPU's run-queue lock). Each name has
    // other functions before it in its file; the decider is the one that
    // holds `already_armed`.
    let mut deciders = 0;
    for (file, text, name) in [
        ("scheduler.rs", &scheduler, "block_current_for_timer"),
        ("rq.rs", &rq, "block_current"),
    ] {
        let pattern = format!("fn {name}(");
        for (at, _) in text.match_indices(&pattern) {
            // From the start of its line, so `function` reads its indentation.
            let line_start = text[..at].rfind('\n').map_or(0, |i| i + 1);
            let body = function(&text[line_start..], name);
            if !body.contains("already_armed") {
                continue;
            }
            deciders += 1;
            assert!(
                body.contains(".holds("),
                "{file}: {name} skips the deadline push on its timer_pop record alone; \
                 a compaction may have dropped that entry:\n{body}"
            );
        }
    }
    let armed = scheduler.matches("let already_armed").count() + rq.matches("let already_armed").count();
    assert_eq!(deciders, 2, "expected one re-arm decision in each file");
    assert_eq!(armed, 2, "a re-arm decision outside the two deciders");
}

/// #3369, PR #3386 review: x86_64 publishes a spawned thread into `SPAWNED`
/// without the scheduler-wide lock, and `rq::reclaim` (the idle loop's pass)
/// splices that list while holding the scheduler-wide lock alone, not the
/// other CPUs' run-queue locks. A CPU's ready queue and timer heap change only
/// under that CPU's lock, so the splice must not grow them: each thread is
/// published with room reserved under the whole scheduler first, and the
/// splice admits only reserved room. The boot form (`spawn`, which init's
/// console start uses) published with no room, so splicing it grew the
/// MAX_CPUS heaps while another CPU could be pushing a block wait's deadline.
#[test]
fn x86_spawned_threads_are_published_with_reserved_room() {
    let scheduler = code("kernel/src/task/scheduler.rs");
    let rq = code("kernel/src/task/scheduler/rq.rs");
    let mut publications = 0;
    for (at, _) in scheduler.match_indices("spawn_x86(") {
        if scheduler[..at].ends_with("fn ") {
            continue;
        }
        let line_end = scheduler[at..].find('\n').map_or(scheduler.len(), |i| at + i);
        let call = &scheduler[at..line_end];
        publications += 1;
        assert!(
            !call.contains("unreserved"),
            "scheduler.rs publishes into SPAWNED with no reserved room: {call}"
        );
    }
    assert!(publications >= 2, "expected the boot form and Admission::publish to call spawn_x86");
    let spawn = function(&scheduler, "spawn");
    let reserved = spawn.find("reserve_room(").expect("the boot form does not reserve its room");
    let published = spawn.find("spawn_x86(").expect("the boot form does not publish through spawn_x86");
    assert!(reserved < published, "the boot form reserves after it publishes:\n{spawn}");
    let splice = function(&rq, "splice_spawned");
    assert!(
        splice.contains("admit_reserved(") && !splice.contains("admit_thread("),
        "splice_spawned admits through a path that may reserve:\n{splice}"
    );
    let admit = function(&scheduler, "admit_reserved");
    assert!(
        admit.contains("is_counted()") && !admit.contains("reserve_admission_capacity"),
        "admit_reserved does not refuse unreserved room:\n{admit}"
    );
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
        // E2.8: the commit builds the new space into its slot where E1-13's
        // transferred the old one.
        ("exec_process", ".finish_into(space_slot)", true),
        ("exec_process_with_argv", ".finish_into(space_slot)", true),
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
/// still reads the table the peer keeps. Since E2.8 the commit's first step
/// that cannot be refused is building the new space into its slot
/// (`finish_into`), where E1-13's commit transferred the old one.
#[test]
fn exec_detaches_the_descriptor_table_last() {
    let manager = code("kernel/src/process/manager.rs");
    let mut failures = Vec::new();
    for name in ["exec_process", "exec_process_with_argv"] {
        for (index, body) in bodies(&manager, name).into_iter().enumerate() {
            let label = format!("{name} #{index}");
            // `unshare` refuses; `unshare_into` fills room prepared before the kill (Major 8).
            let unshare = body.find(".unshare()").or_else(|| body.find(".unshare_into("));
            let (Some(unshare), Some(transfer)) = (unshare, body.find(".finish_into(space_slot)")) else {
                failures.push(format!("{label}: no unshare or transfer step"));
                continue;
            };
            // From the end of the unshare's statement, its own refusal included.
            let statement_end = body[unshare..].find(';').map_or(unshare, |end| unshare + end + 1);
            let between = &body[statement_end..transfer];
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

/// DEV-138 and the #3420 review's Critical: PID 1 starts with descriptors
/// 0, 1 and 2 on the console, and a spawned child starts with its parent's
/// descriptors 0, 1 and 2, not with a console grant of its own. #3371
/// built both architectures' rows with `FdTable::try_empty`, so PID 1's
/// writes to fd 1 (the suite records) failed with EBADF; the first fix gave
/// a spawned child fresh console descriptors, so a non-root child in any
/// session could read tty1's input, which `/dev/console`'s root-only open
/// refuses. Init (`create_process_with_argv`) and spawn (`spawn_process`)
/// build through `build_process_with_argv_at`, which hands `Process::try_new`
/// a table from `FdTable::try_for_new_program`, given the spawn parent's
/// table when there is one (`inherit.parent`). With no parent, that
/// constructor, followed into `FdTableInner`, installs the three console
/// descriptors. Neither the build nor `finish_build` replaces the row's
/// table afterwards. `ipc-host-tests` checks what the constructor builds.
#[test]
fn init_starts_on_the_console_and_spawn_on_its_parents_descriptors() {
    let manager = code("kernel/src/process/manager.rs");
    let fd = code("kernel/src/ipc/fd.rs");
    let inner_impl = &fd[fd.find("impl FdTableInner {").expect("no impl FdTableInner")..];
    let table_impl = &fd[fd.find("impl FdTable {").expect("no impl FdTable")..];
    let mut failures = Vec::new();
    for caller in ["create_process_with_argv", "spawn_process"] {
        // Both take an `impl Into<ProcessImage<'a>>`: `fn name<'a>(`.
        let found = bodies(&manager.replace(&format!("fn {caller}<'a>("), &format!("fn {caller}(")), caller);
        if found.len() != 2 {
            failures.push(format!("{} {caller} bodies, not one per architecture", found.len()));
        }
        for (index, body) in found.iter().enumerate() {
            if !body.contains(".build_process_with_argv_at(") {
                failures.push(format!("{caller} #{index}: does not build through build_process_with_argv_at"));
            }
        }
    }
    let builds = bodies(&manager, "build_process_with_argv_at");
    assert_eq!(builds.len(), 2, "one build_process_with_argv_at per architecture");
    let finish = function(&manager, "finish_build");
    for (label, body) in builds.iter().map(|b| ("build_process_with_argv_at", b.as_str())).chain([("finish_build", finish)]) {
        if flat(body).contains(".fd_table=") {
            failures.push(format!("{label}: replaces the row's descriptor table"));
        }
    }
    for (index, body) in builds.iter().enumerate() {
        let label = format!("build_process_with_argv_at #{index}");
        let made: Vec<&str> = body
            .match_indices("FdTable::")
            .map(|(at, prefix)| {
                let rest = &body[at + prefix.len()..];
                &rest[..rest.find('(').unwrap_or(0)]
            })
            .collect();
        if made[..] != ["try_for_new_program"] {
            failures.push(format!("{label}: builds its table with {made:?}, not FdTable::try_for_new_program alone"));
            continue;
        }
        let body = flat(body);
        if !body.contains("Some(inherit)=>Some(&self.processes.live_row(&inherit.parent)")
            || !body.contains(".fd_table),None=>None,}")
            || !body.contains("FdTable::try_for_new_program(parent_fds)")
        {
            failures.push(format!("{label}: does not give a spawned child its parent's table, and init none"));
        }
    }
    if !table_impl.contains("fn try_for_new_program(") {
        failures.push(String::from("FdTable has no try_for_new_program constructor"));
    }
    let constructor = table_impl.contains("fn try_for_new_program(").then(|| function(table_impl, "try_for_new_program"));
    let mut no_parent = flat(constructor.unwrap_or(""));
    if let Some(at) = no_parent.find("None=>") {
        no_parent = no_parent[at..].to_string();
    }
    if no_parent.contains("Self::try_with_console()") {
        no_parent.push_str(&flat(function(table_impl, "try_with_console")));
    }
    if let Some(at) = no_parent.find("FdTableInner::") {
        let rest = &no_parent[at + "FdTableInner::".len()..];
        let inner = rest[..rest.find('(').unwrap_or(0)].to_string();
        no_parent.push_str(&flat(function(inner_impl, &inner)));
    }
    for stdio in ["STDIN", "STDOUT", "STDERR"] {
        if !no_parent.contains(&format!("FdKind::StdIo({stdio})")) {
            failures.push(format!("FdTable::try_for_new_program(None) installs no {stdio} console descriptor"));
        }
    }
    assert!(failures.is_empty(), "init or a spawned child starts on the wrong descriptors:\n{}", failures.join("\n"));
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
    let end = function(&exec, "kill_other_threads");
    let end: String = end.chars().filter(|c| !c.is_whitespace()).collect();
    if end.contains("{returnErr(super::errno::EINTRasu64);") {
        failures.push("kill_other_threads maps every preparation failure to EINTR".into());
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
        // DEV-338(2)c: x86 exec retires or queues the roots through
        // `retire_superseded_roots`, which queues only into the reserved room.
        let queues = body.matches("enqueue_reserved_process_reclaim(").count()
            + body.matches("retire_superseded_roots(superseded_roots.take(), current_thread_id, reclaim_room.take())").count();
        if commits.is_empty() || queues != commits.len() || reserves.len() != commits.len() {
            failures.push(format!("{label}: {} commits, {} reservations, {} reserved queues", commits.len(), reserves.len(), queues));
        } else if reserves.iter().zip(&commits).any(|(reserve, commit)| reserve > commit) {
            failures.push(format!("{label}: reserves after the commit"));
        }
    }
    let retire = function(&handlers, "retire_superseded_roots");
    if retire.contains("enqueue_process_reclaim(") || retire.matches("enqueue_reserved_process_reclaim(reclaim, room)").count() != 1 {
        failures.push(format!("retire_superseded_roots queues outside the reserved room:\n{retire}"));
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

/// #3371 review Major 8 (DEV-98(2)): exec prepares the room its commit takes
/// before it ends the other threads of its process. Each exec arm runs
/// through `exec_point::run`, whose preparation (`prepare_exec_room`) comes
/// before its kill (`kill_other_threads`) and whose refusal past the kill ends
/// the process (`end_exec_past_point_of_no_return`). The preparation
/// (`hold_exec_room`) makes
/// the five steps the commit took after the kill (NullStdio, the old-root
/// room, the ready-queue room, the descriptor-table unshare and the
/// deferred-close room) and the new address space's lifetime record.
#[test]
fn exec_prepares_its_room_before_ending_other_threads() {
    let manager = code("kernel/src/process/manager.rs");
    let handlers = code("kernel/src/syscall/handlers.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let mut failures = Vec::new();
    for (label, body, arms) in [
        ("x86 sys_execv_with_frame", function(&handlers, "sys_execv_with_frame"), 2),
        ("aarch64 sys_exec_aarch64", function(&arm, "sys_exec_aarch64"), 1),
    ] {
        let runs: Vec<usize> = body.match_indices("exec_point::run(").map(|(at, _)| at).collect();
        let prepares: Vec<usize> = body.match_indices("prepare_exec_room(").map(|(at, _)| at).collect();
        let kills: Vec<usize> = body.match_indices("kill_other_threads(").map(|(at, _)| at).collect();
        let ends = body.matches("end_exec_past_point_of_no_return(").count();
        if runs.len() != arms || prepares.len() != arms || kills.len() != arms || ends != arms {
            failures.push(format!(
                "{label}: {} exec_point runs, {} preparations, {} kills, {} fatal ends for {arms} arms",
                runs.len(), prepares.len(), kills.len(), ends
            ));
            continue;
        }
        for ((run, prepare), kill) in runs.iter().zip(&prepares).zip(&kills) {
            if !(run < prepare && prepare < kill) {
                failures.push(format!("{label}: the room is not prepared inside exec_point::run before the kill"));
            }
        }
    }
    // The syscalls prepare with `prepare_exec_room`, which takes
    // PROCESS_MANAGER and makes the steps in `hold_exec_room`.
    if !function(&manager, "prepare_exec_room").contains("hold_exec_room(") {
        failures.push("prepare_exec_room does not make the room with hold_exec_room".into());
    }
    let prepare = function(&manager, "hold_exec_room");
    for step in [
        "NullStdio::try_new(",
        "pending_old_page_tables",
        "reserve_ready_room(",
        "ExecFdRoom::try_prepare(",
        "closes.try_reserve(",
        // E2.8's new address space, where E1-13 made its lifetime record.
        "address_space::reserve(",
    ] {
        if !prepare.contains(step) {
            failures.push(format!("hold_exec_room: no `{step}`"));
        }
    }
    assert!(failures.is_empty(), "exec prepares after it ends the other threads:\n{}", failures.join("\n"));
}

/// #3371 review Major 8 (DEV-98(2)): exec's commit, which runs after the
/// other threads are ended, makes no allocation and returns no ENOMEM. Its
/// only refusals are the descriptor room's top-ups (`cover`), for a table a
/// CLONE_FILES sharer grew after the preparation, and they give
/// `EXEC_PAST_POINT_OF_NO_RETURN`, which ends the process. E2.8's new
/// address space is allocated by the preparation too (`hold_exec_room`), in
/// the place of E1-13's lifetime record.
#[test]
fn exec_commit_refuses_only_past_the_point_of_no_return() {
    let manager = code("kernel/src/process/manager.rs");
    let found = bodies(&manager, "exec_process_with_argv");
    assert_eq!(found.len(), 2, "one exec_process_with_argv per architecture");
    let mut failures = Vec::new();
    if !function(&manager, "hold_exec_room").contains("address_space::reserve(") {
        failures.push("hold_exec_room does not allocate the new address space".to_string());
    }
    for (index, body) in found.iter().enumerate() {
        let label = format!("exec_process_with_argv #{index}");
        for step in ALLOCATING_STEPS {
            if body.contains(step) {
                failures.push(format!("{label}: `{step}`"));
            }
        }
        for refusal in ["\"exec allocation failed\"", "NullStdio::try_new(", ".unshare()", "address_space::reserve("] {
            if body.contains(refusal) {
                failures.push(format!("{label}: `{refusal}`"));
            }
        }
        let flat: String = body.chars().filter(|c| !c.is_whitespace()).collect();
        let covers = flat.matches(".cover(").count();
        let fatal = flat.matches(".map_err(|_|EXEC_PAST_POINT_OF_NO_RETURN)?;").count();
        // The unshare room's; the close room is not topped up past the kill.
        if covers < 1 || covers != fatal {
            failures.push(format!("{label}: {covers} room top-ups, {fatal} of them past the point of no return"));
        }
    }
    assert!(failures.is_empty(), "exec's commit can still refuse after the kill:\n{}", failures.join("\n"));
}

/// The code of `body` with its whitespace removed.
fn flat(body: &str) -> String {
    body.chars().filter(|c| !c.is_whitespace()).collect()
}

/// #3371 second review, Major 1: a non-leader exec keeps the old-root room
/// it prepared. E1-13's leader kill handed the address space, with its list
/// of superseded roots, to a row still on it, and the commit's
/// `push_reserved` asserted when that replaced the room exec had reserved.
/// Since E2.8 a row leaves a shared space by dropping its reference
/// (`hand_off_address_space`) and no row's list moves, so the commit pushes
/// only the table its own row retires, into the one entry the preparation
/// reserved on that row, and the 4 exec commit bodies push through that room.
#[test]
fn exec_old_root_room_survives_the_address_space_handoff() {
    let manager = code("kernel/src/process/manager.rs");
    let mut failures = Vec::new();
    let hand_off = flat(function(&manager, "hand_off_address_space"));
    if hand_off.contains("pending_old_page_tables") {
        failures.push("hand_off_address_space moves a row's superseded roots".to_string());
    }
    let hold = flat(function(&manager, "hold_exec_room"));
    if !hold.contains(".pending_old_page_tables.try_reserve(1)") {
        failures.push("hold_exec_room reserves no room for the row's own old root".to_string());
    }
    for name in ["exec_process", "exec_process_with_argv"] {
        for (index, body) in bodies(&manager, name).into_iter().enumerate() {
            if flat(&body).contains("pending_old_page_tables.push(") {
                failures.push(format!("{name} #{index}: pushes a retired table into unreserved room"));
            }
        }
    }
    assert!(failures.is_empty(), "exec's old-root room is lost at the handoff:\n{}", failures.join("\n"));
}

/// E2.8 with E1-13: a fork child's thread finds its address space from its
/// first fault (`memory::address_space::current`), and the scheduler runs
/// the copy `fork_scheduler_copy` made before the space was built
/// (`publish_child_memory`). The copy takes its reference when the space
/// is published, in `publish_fork_child`, which both fork completions call
/// with it.
#[test]
fn a_fork_childs_scheduler_copy_runs_on_the_child_space() {
    let manager = code("kernel/src/process/manager.rs");
    let mut failures = Vec::new();
    let publish = flat(function(&manager, "publish_fork_child"));
    match (publish.find("Self::publish_child_memory("), publish.find("thread.address_space=child_process.address_space.clone();")) {
        (Some(space), Some(copy)) if space < copy => {}
        _ => failures.push("publish_fork_child does not give the scheduler copy the published space".to_string()),
    }
    for name in ["complete_fork", "complete_fork_aarch64"] {
        let body = flat(function(&manager, name));
        if !body.contains("self.publish_fork_child(parent_pid,child_pid,&mutchild_process,memory,space_slot,copy.as_mut());") {
            failures.push(format!("{name}: does not hand its scheduler copy to publish_fork_child"));
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// E2.8 with E1-13: a CLONE_VM child joins its creator's address space
/// (`add_row`) only after the clone's last refusal. A refused clone drops
/// its unpublished row without leaving the space, so a row counted
/// before a refusal keeps the space's count above its rows, and the last
/// real row's exit does not retire its tables.
#[test]
fn clone_joins_the_space_after_its_last_refusal() {
    let clone = code("kernel/src/syscall/clone.rs");
    let body = function(&clone, "sys_clone_thread");
    let join = body.find(".add_row()").expect("clone joins its creator's address space");
    let insert = body.find("manager.insert_process(").expect("clone publishes its row");
    assert!(join < insert, "clone joins the space after the row is published");
    let after = &body[join..insert];
    for refusal in ["return enomem()", "return SyscallResult::Err", ")?"] {
        assert!(!after.contains(refusal), "clone can still be refused (`{refusal}`) after it joins the space");
    }
}

/// #3371 second review, Major 6: an exec ended past its point of no return
/// dies before its thread runs a user handler. Leaving SIGKILL pending on
/// the row alone lets x86-64's return, when PROCESS_MANAGER is busy, skip
/// the kill (`exit_if_killed_on_syscall_return` reads the thread's
/// kill-pending mark) and deliver a caught signal lock-free
/// (`deliver_current_lockless`). The fatal end marks the calling thread
/// kill-pending after it publishes SIGKILL, as a deferred kill does.
#[test]
fn a_fatal_exec_marks_its_thread_kill_pending() {
    let exec = code("kernel/src/syscall/exec.rs");
    let body = flat(function(&exec, "end_exec_past_point_of_no_return"));
    let pending = body.find("set_pending(crate::signal::constants::SIGKILL)");
    let marked = body.find(".mark_kill_pending()");
    match (pending, marked) {
        (Some(pending), Some(marked)) if pending < marked => {}
        _ => panic!("end_exec_past_point_of_no_return leaves SIGKILL pending without marking its thread kill-pending"),
    }
}

/// #3371 second review, Major 5: an exec ended past its point of no return
/// queues its running image's roots for reclaim in the room it reserved.
/// The exit that follows queued them with no room of its own, so a reclaim
/// queue that could not grow abandoned the root and its frames. The fatal
/// end hands exec's reclaim room to the row (`exit_reclaim_room`), the
/// exit's receipt carries it (`defer_process_resources`), and its queueing
/// spends it (`enqueue_process_reclaim`).
#[test]
fn a_fatal_exec_hands_its_reclaim_room_to_the_exit() {
    let handlers = code("kernel/src/syscall/handlers.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let exec = code("kernel/src/syscall/exec.rs");
    // The reclaim queue's enqueue lives in process_task.rs's child module.
    let reclaim = code("kernel/src/task/process_task.rs") + "\n" + &code("kernel/src/task/reclaim_queue.rs");
    let mut failures = Vec::new();
    for (label, body, arms) in [
        ("x86 sys_execv_with_frame", flat(function(&handlers, "sys_execv_with_frame")), 2),
        ("aarch64 sys_exec_aarch64", flat(function(&arm, "sys_exec_aarch64")), 1),
    ] {
        let handed = body.matches("end_exec_past_point_of_no_return(pid,reclaim_room.take())").count();
        if handed != arms {
            failures.push(format!("{label}: {handed} of {arms} fatal ends take the reclaim room"));
        }
    }
    if !flat(function(&exec, "end_exec_past_point_of_no_return")).contains("row.exit_reclaim_room=") {
        failures.push("end_exec_past_point_of_no_return does not give the row the reclaim room".to_string());
    }
    if !flat(function(&reclaim, "defer_process_resources")).contains("process.exit_reclaim_room.take()") {
        failures.push("defer_process_resources leaves the row's reclaim room behind".to_string());
    }
    let enqueue = flat(function(&reclaim, "enqueue_process_reclaim"));
    if enqueue.contains("push_pending_or_abandon(reclaim,None)") || !enqueue.contains("reclaim.room.take()") {
        failures.push("enqueue_process_reclaim does not spend the receipt's room".to_string());
    }
    assert!(failures.is_empty(), "a fatal exec's exit queues without exec's reclaim room:\n{}", failures.join("\n"));
}

/// #3371 second review, Major 4: exec's close room is sized by the
/// descriptors the commit closes, those marked FD_CLOEXEC
/// (`close_cloexec`). Sized by the open descriptors, an ordinary open
/// into an existing slot after the preparation made the commit's top-up
/// ask for room it does not use, and a refusal of it ended the process.
#[test]
fn exec_sizes_its_close_room_by_its_cloexec_descriptors() {
    let manager = code("kernel/src/process/manager.rs");
    let fd = code("kernel/src/ipc/fd.rs");
    let mut failures = Vec::new();
    // The room is sized at the preparation and topped up at the kill
    // (`recheck_exec_room`); the commit does not size it (see
    // `exec_closes_past_its_close_room_without_a_refusal`).
    let mut sizing = vec![("hold_exec_room".to_string(), function(&manager, "hold_exec_room").to_string())];
    if manager.contains("fn recheck_exec_room(") {
        sizing.push(("recheck_exec_room".to_string(), function(&manager, "recheck_exec_room").to_string()));
    }
    for (label, body) in &sizing {
        if !body.contains("cloexec_fd_count()") {
            failures.push(format!("{label}: close room not sized by cloexec_fd_count"));
        }
    }
    let mut readers = sizing.clone();
    for (index, body) in bodies(&manager, "exec_process_with_argv").into_iter().enumerate() {
        readers.push((format!("exec_process_with_argv #{index}"), body));
    }
    for (label, body) in &readers {
        if body.contains("open_fd_count()") {
            failures.push(format!("{label}: close room sized by open_fd_count"));
        }
    }
    let counts = fd.contains("fn cloexec_fd_count(") && flat(function(&fd, "cloexec_fd_count")).contains("flags::FD_CLOEXEC");
    if !counts {
        failures.push("cloexec_fd_count does not count FD_CLOEXEC descriptors".to_string());
    }
    assert!(failures.is_empty(), "exec's close room asks for room its commit does not use:\n{}", failures.join("\n"));
}

/// #3371 second review, Major 3: exec settles its credentials before the
/// kill. The commit refused with EAGAIN when they had changed since the
/// image was prepared, after the other threads were ended. Now the kill
/// checks them, with the descriptor room's top-up, under the same
/// PROCESS_MANAGER hold that marks the peers (`terminate_peers_for_exec`'s
/// `before_mark`, `recheck_exec_room`), so a change before it ends 0 threads.
/// After it, a marked thread's set*id is refused (`change_credentials`),
/// and the commit accepts the prepared credentials when they are what an
/// exec gives with the file-system context still shared: an outside
/// CLONE_FS sharer that has since exited only removes the reason the
/// prepared answer kept the old identity (`exec_credentials_hold`).
#[test]
fn exec_settles_its_credentials_before_the_kill() {
    let manager = code("kernel/src/process/manager.rs");
    let handlers = code("kernel/src/syscall/handlers.rs");
    let delivery = code("kernel/src/signal/delivery.rs");
    let exec = code("kernel/src/syscall/exec.rs");
    let mut failures = Vec::new();
    if !flat(function(&handlers, "change_credentials")).contains("caller.group_end_status.is_some()") {
        failures.push("change_credentials lets a thread an exec ended change the process's identity".to_string());
    }
    let terminate = flat(function(&delivery, "terminate_peers_for_exec"));
    match (terminate.find("before_mark(manager)"), terminate.find("exec_victim.store(")) {
        (Some(check), Some(mark)) if check < mark => {}
        _ => failures.push("terminate_peers_for_exec marks the peers without a check under the same hold".to_string()),
    }
    if !exec.contains("recheck_exec_room(") {
        failures.push("exec's kill does not recheck its room".to_string());
    }
    if manager.contains("fn recheck_exec_room(") {
        let recheck = flat(function(&manager, "recheck_exec_room"));
        for step in ["exec_credentials_hold(", "descriptors.cover(", "closes.cover("] {
            if !recheck.contains(step) {
                failures.push(format!("recheck_exec_room: no `{step}`"));
            }
        }
    } else {
        failures.push("no recheck_exec_room".to_string());
    }
    if manager.contains("fn exec_credentials_hold(") {
        if !flat(function(&manager, "exec_credentials_hold")).contains(".after_exec(prepared.image,true)") {
            failures.push("exec_credentials_hold does not accept the shared-context answer past the kill".to_string());
        }
    } else {
        failures.push("no exec_credentials_hold".to_string());
    }
    for (index, body) in bodies(&manager, "exec_process_with_argv").into_iter().enumerate() {
        if !body.contains("exec_credentials_hold(") {
            failures.push(format!("exec_process_with_argv #{index}: credentials compared without exec_credentials_hold"));
        }
    }
    assert!(failures.is_empty(), "exec can refuse for credentials after the kill:\n{}", failures.join("\n"));
}

/// #3371 second review, Major 2 and Major 3's second part: past the kill,
/// exec waits for the ended threads with no refusal, and a caught signal
/// does not return it to the old image. The wait registered a wait-queue
/// entry that could be refused (ENOMEM, which ended the process), ended
/// for any signal (`wait_on`), and each later pass asked for the peer list
/// again. Now the kill runs once, before `exec_point::run`'s loop
/// (`kill_other_threads`); the loop only waits (`wait_for_other_threads`),
/// on an entry exec's room holds (`reserve_other_threads_wait`), and only
/// a fatal signal ends the wait (`wait_prepared_killable`).
#[test]
fn exec_waits_for_the_ended_threads_without_a_refusal() {
    let manager = code("kernel/src/process/manager.rs");
    let exec = code("kernel/src/syscall/exec.rs");
    let point = code("kernel/src/syscall/exec_point.rs");
    let mut failures = Vec::new();
    if exec.contains("fn wait_for_other_threads(") {
        let wait = flat(function(&exec, "wait_for_other_threads"));
        if !wait.contains("wait_prepared_killable(") {
            failures.push("wait_for_other_threads: a caught signal ends the wait".to_string());
        }
        for refused in ["wait_on(", "terminate_peers_for_exec("] {
            if wait.contains(refused) {
                failures.push(format!("wait_for_other_threads: `{refused}`"));
            }
        }
    } else {
        failures.push("no wait_for_other_threads".to_string());
    }
    if !function(&manager, "hold_exec_room").contains("reserve_other_threads_wait(") {
        failures.push("hold_exec_room holds no entry for the wait".to_string());
    }
    let run = flat(function(&point, "run"));
    match run.find("loop{") {
        Some(at) if run[..at].contains("kill(") && !run[at..].contains("kill(") => {}
        _ => failures.push("exec_point::run does not kill once, before its loop".to_string()),
    }
    assert!(failures.is_empty(), "exec's wait past the kill can be refused or interrupted:\n{}", failures.join("\n"));
}

/// #3371 second review, Majors 2 and 4: past the kill, the close room is
/// not topped up. A thread of the group can still finish an
/// `open(O_CLOEXEC)` or `fcntl` it entered before the kill, with no
/// outside sharer, and a refused top-up ended the process for it. The
/// commit queues the FD_CLOEXEC descriptors its room holds
/// (`close_cloexec` stops at the room), and the exec closes any left
/// after the commit, outside PROCESS_MANAGER, one at a time with no
/// allocation (`close_remaining_cloexec`).
#[test]
fn exec_closes_past_its_close_room_without_a_refusal() {
    let manager = code("kernel/src/process/manager.rs");
    let fd = code("kernel/src/ipc/fd.rs");
    let exec = code("kernel/src/syscall/exec.rs");
    let handlers = code("kernel/src/syscall/handlers.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let mut failures = Vec::new();
    for (index, body) in bodies(&manager, "exec_process_with_argv").into_iter().enumerate() {
        if flat(&body).contains("room.closes.cover(") {
            failures.push(format!("exec_process_with_argv #{index}: tops up the close room past the kill"));
        }
    }
    let close = flat(function(&fd, "close_cloexec"));
    if close.contains("closes.entries.push(") {
        failures.push("close_cloexec pushes past the room it was given".to_string());
    }
    if exec.contains("fn close_remaining_cloexec(") {
        let rest = flat(function(&exec, "close_remaining_cloexec"));
        for step in ["take_one_cloexec(", "close_extracted_fds(core::iter::once(", "release_closed("] {
            if !rest.contains(step) {
                failures.push(format!("close_remaining_cloexec: no `{step}`"));
            }
        }
    } else {
        failures.push("no close_remaining_cloexec".to_string());
    }
    for (label, body, arms) in [
        ("x86 sys_execv_with_frame", function(&handlers, "sys_execv_with_frame"), 2),
        ("aarch64 sys_exec_aarch64", function(&arm, "sys_exec_aarch64"), 1),
    ] {
        let calls = body.matches("close_remaining_cloexec(").count();
        if calls != arms {
            failures.push(format!("{label}: {calls} of {arms} arms close the descriptors left past the room"));
        }
    }
    assert!(failures.is_empty(), "exec's close room can still be refused past the kill:\n{}", failures.join("\n"));
}

/// #3375 review, Major: a forked or spawned child's address space enforces
/// the limits its row reports. The space reads RLIMIT_AS, RLIMIT_DATA,
/// RLIMIT_STACK and RLIMIT_MEMLOCK from its own `Mapping::limits`, and
/// getrlimit and setrlimit use the row's `limits`, so the two must be one
/// `Arc`. The row takes its inherited copy when it is made (fork) or before
/// its mapping is built (spawn); no step after the mapping exists replaces
/// it; and a fork child's space is published with the row's copy.
#[test]
fn a_childs_address_space_enforces_the_limits_its_row_reports() {
    let process = code("kernel/src/process/process.rs");
    let fork = code("kernel/src/process/fork.rs");
    let manager = code("kernel/src/process/manager.rs");
    let mut failures = Vec::new();
    let row = bodies(&process, "try_fork_child")
        .into_iter()
        .find(|body| body.contains("parent: &Self"))
        .expect("Process::try_fork_child");
    if !flat(&row).contains("child.limits=parent.limits.try_inherit()?;") {
        failures.push("Process::try_fork_child does not give the row its inherited limits".to_string());
    }
    for (name, body) in [
        ("copy_process_state", function(&fork, "copy_process_state")),
        ("finish_build", function(&manager, "finish_build")),
    ] {
        if flat(body).contains(".limits=") {
            failures.push(format!("{name} replaces the row's limits after its address space was built"));
        }
    }
    let publish = flat(function(&manager, "publish_child_memory"));
    match (publish.find("mapping.limits=child_process.limits.clone();"), publish.find("Building::new(mapping")) {
        (Some(limits), Some(build)) if limits < build => {}
        _ => failures.push("publish_child_memory publishes a space without the row's limits".to_string()),
    }
    let builds = bodies(&manager, "build_process_with_argv_at");
    if builds.len() != 2 {
        failures.push(format!("expected 2 build_process_with_argv_at bodies, found {}", builds.len()));
    }
    for (index, body) in builds.iter().enumerate() {
        let body = flat(body);
        match (
            body.find("process.limits=inherit.limits.clone();"),
            body.find("Mapping::new(process.limits.clone()"),
        ) {
            (Some(limits), Some(mapping)) if limits < mapping => {}
            _ => failures.push(format!(
                "build_process_with_argv_at #{index}: the mapping is built before the row takes its inherited limits"
            )),
        }
    }
    assert!(failures.is_empty(), "a child's space enforces other limits than its row reports:\n{}", failures.join("\n"));
}

/// An exit cannot be refused memory, so the name its log lines print is a
/// copy on the stack (`process::LogName`), not a clone of the row's `String`
/// (E1-13b review): the shared exit hook and ARM64's exit and signal-death
/// paths each copied it, and a refused clone panics.
#[test]
fn an_exit_logs_its_process_name_without_allocating() {
    let task = code("kernel/src/task/process_task.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let mut failures = Vec::new();
    for (label, body) in [
        ("thread_exit", function(&task, "thread_exit")),
        ("sys_exit_aarch64", function(&arm, "sys_exit_aarch64")),
        ("exit_by_signal_aarch64", function(&arm, "exit_by_signal_aarch64")),
    ] {
        for step in ["name.clone()", ".to_string()", ".to_owned()", "format!(", "String::from("] {
            if body.contains(step) {
                failures.push(format!("{label}: `{step}`"));
            }
        }
        if !body.contains("LogName::of(") {
            failures.push(format!("{label}: no `LogName::of(` copy of the name"));
        }
    }
    assert!(failures.is_empty(), "exit paths that allocate for a log line:\n{}", failures.join("\n"));
}

/// E1-13c (DEV-108(1)): each row that can produce a reclaim receipt holds a
/// room on the reclaim queue from before it is published, so its exit, which
/// cannot be refused, queues the receipt without growing the queue. Each
/// creation path reserves the room (`reserve_process_reclaim`) before it takes
/// the PROCESS_MANAGER hold that publishes the row, because the queue's lock is
/// not taken under it, and a refusal is ENOMEM (or an error for the boot
/// creations); the manager puts the room on the row (`exit_reclaim_room`)
/// before the row is inserted.
#[test]
fn every_row_creation_holds_a_reclaim_room_before_publication() {
    let handlers = code("kernel/src/syscall/handlers.rs");
    let arm = code("kernel/src/arch_impl/aarch64/syscall_entry.rs");
    let clone = code("kernel/src/syscall/clone.rs");
    let creation = code("kernel/src/process/creation.rs");
    let manager = code("kernel/src/process/manager.rs");
    let main_x86 = code("kernel/src/main.rs");
    let main_arm = code("kernel/src/main_aarch64.rs");
    let mut failures = Vec::new();
    // (label, body, the call that builds the row under PROCESS_MANAGER,
    // whether a refusal returns ENOMEM rather than an error string)
    let mut callers: Vec<(String, String, &str, bool)> = vec![
        ("x86 sys_fork_with_parent_context".into(), function(&handlers, "sys_fork_with_parent_context").into(), "begin_fork(", true),
        ("aarch64 sys_fork_aarch64".into(), function(&arm, "sys_fork_aarch64").into(), "begin_fork(", true),
        ("x86 sys_spawn".into(), function(&handlers, "sys_spawn").into(), "spawn_process(", true),
        ("aarch64 sys_spawn_aarch64".into(), function(&arm, "sys_spawn_aarch64").into(), "spawn_process(", true),
        ("sys_clone_thread".into(), function(&clone, "sys_clone_thread").into(), "manager.insert_process(", true),
        ("x86 launch_x86_production_init".into(), function(&main_x86, "launch_x86_production_init").into(), "create_init_process_with_argv(", false),
        ("aarch64 start_init_from_elf".into(), function(&main_arm, "start_init_from_elf").into(), "create_init_process_with_argv(", false),
    ];
    // ARM64's create_user_process wraps create_user_process_before_run.
    let mut created: Vec<(String, String)> = bodies(&creation, "create_user_process")
        .into_iter()
        .enumerate()
        .map(|(index, body)| (format!("create_user_process #{index}"), body))
        .collect();
    created.push(("create_user_process_before_run".into(), function(&creation, "create_user_process_before_run").into()));
    for (label, body) in created {
        if body.contains("create_process_with_argv(") {
            callers.push((label, body, "create_process_with_argv(", false));
        }
    }
    for (label, body, build, enomem) in &callers {
        let Some(reserve) = body.find("reserve_process_reclaim(") else {
            failures.push(format!("{label}: reserves no reclaim room"));
            continue;
        };
        let Some(built) = body.find(build) else {
            failures.push(format!("{label}: no `{build}`"));
            continue;
        };
        // The PROCESS_MANAGER hold the row is built in: the last one taken before it.
        let hold = ["process::manager()", "with_process_manager("]
            .iter()
            .filter_map(|lock| body[..built].rfind(lock))
            .max();
        if hold.map_or(true, |at| at < reserve) {
            failures.push(format!("{label}: reserves its reclaim room inside the hold that builds the row"));
        }
        let refusal = &body[reserve..body.len().min(reserve + 300)];
        if *enomem && !refusal.contains("ENOMEM") {
            failures.push(format!("{label}: a refused reclaim room is not ENOMEM"));
        }
    }
    // The room goes on the row before the row is published.
    let room_then = |label: &str, body: &str, publication: &str, failures: &mut Vec<String>| {
        match (body.find("exit_reclaim_room"), body.find(publication)) {
            (Some(room), Some(publish)) if room < publish => {}
            (_, None) => failures.push(format!("{label}: no publication `{publication}`")),
            _ => failures.push(format!("{label}: the row is published without its reclaim room")),
        }
    };
    room_then("sys_clone_thread", function(&clone, "sys_clone_thread"), "manager.insert_process(", &mut failures);
    for name in ["build_process_at", "build_process_with_argv_at"] {
        let found = bodies(&manager, name);
        if found.is_empty() {
            failures.push(format!("manager.rs has no fn {name}"));
        }
        for (index, body) in found.iter().enumerate() {
            room_then(&format!("{name} #{index}"), body, "self.processes.insert(", &mut failures);
        }
    }
    // The ARM64 create_process builds and inserts its row itself.
    for (index, body) in bodies(&manager, "create_process").iter().enumerate() {
        if body.contains("self.processes.insert(") {
            room_then(&format!("create_process #{index}"), body, "self.processes.insert(", &mut failures);
        }
    }
    // A fork's row is built in begin_fork and published by complete_fork.
    if !function(&manager, "begin_fork").contains("exit_reclaim_room") {
        failures.push("begin_fork builds the child row without its reclaim room".to_string());
    }
    assert!(failures.is_empty(), "rows published without a reclaim room:\n{}", failures.join("\n"));
}
