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
    let start = RQ_ARM64
        .find("fn has_ready_work(")
        .expect("missing has_ready_work");
    let check = RQ_ARM64[start..]
        .split_once("\n    }\n")
        .expect("missing closing brace of has_ready_work")
        .0;
    let mask = check
        .find("arch_without_interrupts(")
        .expect("has_ready_work takes its run-queue lock without masking interrupts");
    let lock = check.find("try_remote(").expect("missing the run-queue try-lock");
    assert!(mask < lock, "the run-queue try-lock must be inside the masked section");
}
