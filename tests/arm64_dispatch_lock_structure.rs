//! E9.1 dispatch must proceed when another CPU holds the scheduler list
//! lock, and must return to the interrupted context when its own queue is busy.

const SWITCH: &str = include_str!("../kernel/src/arch_impl/aarch64/context_switch.rs");
const RQ_ARM64: &str = include_str!("../kernel/src/task/scheduler/rq/arm64.rs");

fn function<'a>(source: &'a str, name: &str) -> &'a str {
    let signature = format!("fn {name}(");
    let start = source
        .find(&signature)
        .unwrap_or_else(|| panic!("missing {name}"));
    source[start..]
        .split_once("\n}")
        .unwrap_or_else(|| panic!("missing closing brace of {name}"))
        .0
}

#[test]
fn dispatch_does_not_take_the_scheduler_list_lock() {
    for entry in [
        "check_need_resched_and_switch_arm64",
        "schedule_from_kernel",
        "schedule_terminated_from_exit",
        "inline_schedule_trampoline",
        "exit_schedule_trampoline",
    ] {
        let body = function(SWITCH, entry);
        for line in body
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
        {
            assert!(
                ![
                    "lock_for_context_switch",
                    "force_unlock_scheduler",
                    "with_scheduler("
                ]
                .iter()
                .any(|call| line.contains(call)),
                "{entry} is serialized with another CPU by the scheduler list lock: {line}"
            );
        }
    }
}

#[test]
fn idle_rechecks_the_queue_before_waiting() {
    let idle = function(SWITCH, "idle_loop_arm64");
    let check = idle
        .find("if idle_enter_scheduler_if_needed()")
        .expect("missing idle recheck");
    let wfi = idle.find("\"wfi\"").expect("missing idle wait");
    assert!(check < wfi, "the masked idle recheck must precede WFI");

    let gate = function(SWITCH, "idle_gate_state");
    assert!(
        gate.contains("is_need_resched()"),
        "idle lost the reschedule flag"
    );
    assert!(
        gate.contains("Dispatch::has_ready_work()"),
        "idle needs to examine the run queue even after a reschedule flag has been consumed"
    );
}

/// The idle loop's recheck after WFI runs with interrupts enabled, and an
/// interrupt's return path takes this CPU's run-queue lock (`rq::local`,
/// which refuses a CPU already counted as holding one). So the ready-work
/// check holds its run-queue try-lock with interrupts masked.
#[test]
fn ready_work_check_holds_its_lock_masked() {
    if let Err(why) = ready_work_lock_masked(RQ_ARM64) {
        panic!("{why}");
    }
}

/// `has_ready_work` in `source`, up to its closing brace.
fn ready_work_body(source: &str) -> &str {
    let start = source
        .find("fn has_ready_work(")
        .expect("missing has_ready_work");
    source[start..]
        .split_once("\n    }\n")
        .expect("missing closing brace of has_ready_work")
        .0
}

/// Whether `has_ready_work` in `source` takes and holds its run-queue
/// try-lock with interrupts masked.
fn ready_work_lock_masked(source: &str) -> Result<(), String> {
    let check = ready_work_body(source);
    let mask = check
        .find("arch_without_interrupts(")
        .ok_or("has_ready_work takes its run-queue lock without masking interrupts")?;
    let lock = check.find("try_remote(").ok_or("missing the run-queue try-lock")?;
    if mask < lock {
        Ok(())
    } else {
        Err("the run-queue try-lock must be inside the masked section".into())
    }
}

/// Red legs for `ready_work_lock_masked`: each mutation of the real body
/// leaves the try-lock or the guard it returns outside the masked section,
/// and the check must refuse it.
#[test]
fn ready_work_check_refuses_a_lock_outside_the_mask() {
    const MASKED_ENTRY: &str = "crate::arch_without_interrupts(|| {\n            let cpu = scheduler::current_cpu_id_raw();";
    const LOCK: &str = "let Some(held) = try_remote(cpu) else {";
    assert!(
        ready_work_lock_masked(RQ_ARM64).is_ok(),
        "the real body must pass, or the legs below prove nothing"
    );

    // Leg 1 (#3553 review): a mask that completes before the lock. Only
    // the CPU read is masked; the try-lock and the guard's whole life run
    // with interrupts enabled.
    let early = RQ_ARM64.replacen(
        MASKED_ENTRY,
        "let cpu = crate::arch_without_interrupts(scheduler::current_cpu_id_raw);\n        ({",
        1,
    );
    assert_ne!(early, RQ_ARM64, "leg 1 mutation anchor");
    assert!(
        ready_work_lock_masked(&early).is_err(),
        "leg 1: a mask that ends before try_remote must be refused"
    );

    // Leg 2: the try-lock alone is masked, and the guard it returns is used
    // and dropped after the mask is restored.
    let escaped = RQ_ARM64
        .replacen(MASKED_ENTRY, "({\n            let cpu = scheduler::current_cpu_id_raw();", 1)
        .replacen(
            LOCK,
            "let Some(held) = crate::arch_without_interrupts(|| try_remote(cpu)) else {",
            1,
        );
    assert_ne!(escaped, RQ_ARM64, "leg 2 mutation anchor");
    assert!(
        ready_work_lock_masked(&escaped).is_err(),
        "leg 2: a guard that outlives the mask must be refused"
    );
}
