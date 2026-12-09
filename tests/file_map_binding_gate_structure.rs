//! The per-file binding gate is taken inside exec and mmap system calls, which
//! run with preemption disabled on both architectures. `yield_current` there
//! only sets need_resched, so a retry loop around it keeps the CPU
//! (kernel/src/task/scheduler.rs yield_current). When an exec holding the gate
//! blocks on disk I/O and all of the CPUs are retrying, the woken holder gets
//! no CPU back (ARM 25.11d2 acceptance: 4 of 4 CPUs in
//! load_image's retry loop during utilities scripts/wordfreq-n). A waiter must
//! sleep on a wait queue that the gate's release wakes.
use std::{fs, path::PathBuf};

fn root() -> PathBuf {
    let source = PathBuf::from(file!());
    let source = if source.is_absolute() { source } else { std::env::current_dir().unwrap().join(source) };
    source.parent().unwrap().parent().unwrap().to_path_buf()
}

/// Bodies of the functions in `source` whose text contains `needle`, from
/// the `fn` keyword to the matching closing brace.
fn bodies_containing<'a>(source: &'a str, needle: &str) -> Vec<(&'a str, &'a str)> {
    let mut found = Vec::new();
    let mut search = 0;
    while let Some(offset) = source[search..].find("fn ") {
        let start = search + offset;
        search = start + 3;
        let name_end = source[search..].find(|c: char| !(c.is_alphanumeric() || c == '_'))
            .map_or(source.len(), |end| search + end);
        let Some(open) = source[start..].find('{').map(|at| start + at) else { break };
        if source[start..open].contains(';') {
            continue;
        }
        let mut depth = 0usize;
        let mut close = None;
        for (at, byte) in source[open..].bytes().enumerate() {
            match byte {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        close = Some(open + at + 1);
                        break;
                    }
                }
                _ => {}
            }
        }
        let close = close.expect("unbalanced braces");
        let body = &source[start..close];
        if body.contains(needle) && !body[3..].contains("fn ") {
            found.push((&source[search..name_end], body));
        }
    }
    found
}

fn compact(source: &str) -> String {
    source.split_whitespace().collect()
}

#[test]
fn binding_gate_waiters_sleep_until_release() {
    let file_map = fs::read_to_string(root().join("kernel/src/memory/file_map.rs")).unwrap();
    let takers = bodies_containing(&file_map, "binding_gate.try_");
    assert!(!takers.is_empty(), "no function takes the binding gate");
    for (name, body) in takers {
        assert!(
            !body.contains("yield_current") && !body.contains("spin_loop"),
            "{name} retries the binding gate on the CPU; a system call cannot be switched out there"
        );
        assert!(
            body.contains("prepare_to_wait_checked") && body.contains("wait_prepared_killable"),
            "{name} must sleep on the binding wait queue, checked under its lock"
        );
    }
    let releases = bodies_containing(&file_map, "binding_waiters.wake_up()");
    let release_then_wake = compact(
        "{
            match self.held.take() {
                Some(GateHold::Exclusive(guard)) => drop(guard),
                Some(GateHold::Shared(guard)) => drop(guard),
                None => {}
            }
            self.binding_waiters.wake_up();
        }",
    );
    assert!(
        releases.iter().any(|(name, body)| {
            *name == "drop" && compact(&body[body.find('{').unwrap()..]) == release_then_wake
        }),
        "dropping the gate guard must release the gate, then wake its waiters"
    );
}

#[test]
fn gate_waits_end_only_for_a_fatal_signal() {
    let blocking = fs::read_to_string(root().join("kernel/src/syscall/blocking_io.rs")).unwrap();
    let killable = bodies_containing(&blocking, "fn wait_prepared_killable(");
    let [(_, body)] = killable.as_slice() else {
        panic!("expected a single killable wait helper");
    };
    let body = compact(body);
    let publish_failed = compact(
        "PrepareOutcome::PublishFailed => {
            queue.finish_wait();
            return Err(if crate::syscall::fatal_signal_pending() {
                errno::EINTR
            } else {
                errno::ESRCH
            });
        }",
    );
    let queued_result = compact(
        "queue.finish_wait();
        if crate::syscall::fatal_signal_pending() {
            return Err(errno::EINTR);
        }
        Ok(())
    }",
    );
    assert!(
        body.contains(&publish_failed)
            && body.ends_with(&queued_result)
            && body.matches("errno::EINTR").count() == 2
            && !body.contains("check_signals_for_eintr("),
        "exec must not fail with EINTR for a handled signal while it waits for the gate"
    );
}

/// The lazy private publication binds without exec's binding gate. That is
/// sound only while the path binds private mappings and only shared bindings
/// with write authority can change an image exec copies: exec's set-ID check
/// reads those bindings and dirty pages, and only a shared writable fault
/// dirties a cache page.
#[test]
fn lazy_publication_outside_the_gate_binds_private_only() {
    let mmap = fs::read_to_string(root().join("kernel/src/syscall/mmap.rs")).unwrap();
    let calls: Vec<_> = mmap.match_indices("map_lazy_private(handle").map(|(at, _)| at).collect();
    let [call] = calls.as_slice() else { panic!("expected one map_lazy_private call, found {}", calls.len()) };
    let guard = mmap[..*call].rfind("if !fixed && flags.bits() & 3 == 2").expect("private guard");
    assert!(
        !mmap[guard..*call].contains("\n    }\n"),
        "map_lazy_private must be called under sys_mmap's MAP_PRIVATE check"
    );
    let file_map = fs::read_to_string(root().join("kernel/src/memory/file_map.rs")).unwrap();
    let check = bodies_containing(&file_map, "fn may_change_exec_image(");
    let [(_, body)] = check.as_slice() else { panic!("expected one may_change_exec_image") };
    assert!(
        compact(body).contains(&compact("inner.bindings.iter().any(|rec| rec.shared && rec.may_write)")),
        "exec's image check must count only shared bindings with write authority"
    );
    let dirtiers = bodies_containing(&file_map, "inner.pages.set_dirty(index, true)");
    assert_eq!(dirtiers.len(), 1, "one fault path dirties cache pages");
    let (_, body) = dirtiers[0];
    let dirty_at = body.find("inner.pages.set_dirty(index, true)").unwrap();
    assert!(
        body[..dirty_at].trim_end().rsplit_once("if shared && prot.contains(Protection::WRITE) {").is_some_and(
            |(_, between)| !between.contains('}')
        ),
        "only a shared writable binding may dirty a cache page"
    );
}
