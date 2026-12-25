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
        gate.contains("is_resched_wanted()"),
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

/// The byte range from the `(` that opens the call at `name_at` to its
/// matching `)`. Parentheses inside string and character literals do not
/// occur in the bodies this reads; a literal is refused rather than parsed.
fn call_span(body: &str, name_at: usize) -> Result<(usize, usize), String> {
    let open = name_at + body[name_at..].find('(').ok_or("call without arguments")?;
    let mut depth = 0usize;
    for (offset, byte) in body.as_bytes()[open..].iter().enumerate() {
        match byte {
            b'"' | b'\'' => return Err("a literal inside the masked call is not supported".into()),
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return Ok((open, open + offset));
                }
            }
            _ => {}
        }
    }
    Err("unbalanced masked call".into())
}

/// Offsets of the identifier `word` in `text`, not as part of a longer one.
fn word_offsets(text: &str, word: &str) -> Vec<usize> {
    let ident = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
    let bytes = text.as_bytes();
    text.match_indices(word)
        .map(|(offset, _)| offset)
        .filter(|&offset| {
            (offset == 0 || !ident(bytes[offset - 1]))
                && bytes
                    .get(offset + word.len())
                    .is_none_or(|&byte| !ident(byte))
        })
        .collect()
}

/// Whether `has_ready_work` in `source` takes and holds its run-queue
/// try-lock with interrupts masked: the `try_remote(` call and the uses of
/// the guard it binds lie inside one `arch_without_interrupts(...)` call,
/// so the guard is taken, used and dropped before that call restores the
/// interrupt mask. Comment lines are ignored.
fn ready_work_lock_masked(source: &str) -> Result<(), String> {
    let check: String = ready_work_body(source)
        .lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n");
    let lock = check
        .find("try_remote(")
        .ok_or("missing the run-queue try-lock")?;
    let binding = check[..lock]
        .rfind("let Some(")
        .map(|at| at + "let Some(".len())
        .ok_or("the try-lock's guard is not bound by `let Some(..)`")?;
    let guard = check[binding..]
        .split(')')
        .next()
        .filter(|name| {
            !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        })
        .ok_or("the try-lock's guard is not a plain binding")?;
    let span = word_offsets(&check, "arch_without_interrupts")
        .into_iter()
        .map(|at| call_span(&check, at))
        .collect::<Result<Vec<_>, _>>()?
        .into_iter()
        .find(|&(open, close)| open < binding && lock < close)
        .ok_or("has_ready_work takes its run-queue lock outside a masked section")?;
    let uses: Vec<usize> = word_offsets(&check, guard)
        .into_iter()
        .filter(|&at| at > binding)
        .collect();
    if uses.iter().any(|&at| at > span.1) {
        return Err(format!(
            "the guard `{guard}` is used after the masked section ends"
        ));
    }
    // A `move` closure written after the binding can capture the guard by
    // value even through `&guard`, then run after the masked call returns.
    if !word_offsets(&check[binding..span.1], "move").is_empty() {
        return Err(format!(
            "a move closure inside the masked call can carry the guard `{guard}` out of it"
        ));
    }
    // Borrowed, read through, or dropped in place only: a move (`return
    // held`, `Some(held)`) could carry the guard out of the masked call in
    // another name. `drop(held)` releases it before the mask is restored.
    let bytes = check.as_bytes();
    if let Some(&at) = uses.iter().find(|&&at| {
        bytes[at - 1] != b'&'
            && bytes.get(at + guard.len()) != Some(&b'.')
            && !check[..at].ends_with("drop(")
    }) {
        return Err(format!(
            "the guard `{guard}` is moved at byte {at}, so it can outlive the mask"
        ));
    }
    Ok(())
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
        .replacen(
            MASKED_ENTRY,
            "({\n            let cpu = scheduler::current_cpu_id_raw();",
            1,
        )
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

    // Leg 3: the guard is returned out of the masked call under another
    // name and used after the mask is restored.
    let returned = RQ_ARM64
        .replacen(MASKED_ENTRY, "let cpu = scheduler::current_cpu_id_raw();\n        let taken = crate::arch_without_interrupts(|| {", 1)
        .replacen(
            "            let Some(held) = try_remote(cpu) else {\n                return true;\n            };",
            "            try_remote(cpu)\n        });\n        ({\n            let Some(held) = taken else {\n                return true;\n            };",
            1,
        );
    assert_ne!(returned, RQ_ARM64, "leg 3 mutation anchor");
    assert!(
        ready_work_lock_masked(&returned).is_err(),
        "leg 3: a guard returned out of the masked call must be refused"
    );

    // Leg 4: the guard is moved out of the closure in an Option.
    let moved = RQ_ARM64.replacen(
        "            let queue = unsafe",
        "            let _escape = Some(held);\n            let queue = unsafe",
        1,
    );
    assert_ne!(moved, RQ_ARM64, "leg 4 mutation anchor");
    assert!(
        ready_work_lock_masked(&moved).is_err(),
        "leg 4: a guard moved out by value must be refused"
    );

    // Leg 5 (#3553 follow-up review): a `move` closure captures the guard
    // inside the masked call, is stored outside it, and runs, using and
    // dropping the guard, after the mask is restored.
    let deferred = RQ_ARM64
        .replacen(
            "        crate::arch_without_interrupts(|| {\n            let cpu",
            "        let mut check_queue = None;\n        let ready = crate::arch_without_interrupts(|| {\n            let cpu",
            1,
        )
        .replacen(
            "            let queue = unsafe",
            "            check_queue = Some(move || {\n            let queue = unsafe",
            1,
        )
        .replacen(
            "                    && stack_home(&held, tid).is_none_or(|home| home == cpu)\n            })\n        })\n    }",
            "                    && stack_home(&held, tid).is_none_or(|home| home == cpu)\n            })\n            });\n            false\n        });\n        ready || check_queue.is_some_and(|check| check())\n    }",
            1,
        );
    assert_ne!(deferred, RQ_ARM64, "leg 5 mutation anchor");
    assert!(
        deferred.contains("check_queue = Some(move ||")
            && deferred.contains("ready || check_queue"),
        "leg 5: each of its three anchors must apply"
    );
    assert!(
        ready_work_lock_masked(&deferred).is_err(),
        "leg 5: a guard captured by a move closure that runs after the mask must be refused"
    );
}
