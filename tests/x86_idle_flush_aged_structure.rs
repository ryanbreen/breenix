//! #3696 and the review of #3701: below `PENDING_FLUSH_BYTES` only the x86
//! idle loop's aged drain (`kva::flush_aged`) gives an unmapped kernel
//! stack's frames back before memory pressure does. The host test
//! `kva_window`'s drain case drives the window's side of it
//! (`Window::unmap`, `Window::take_aged`); a host test cannot reach the idle
//! loop, so this checks its wiring: each pass of the x86 idle loop calls the
//! reclamation hook, and the hook calls the aged drain on each call, not
//! only when a terminated thread waits to be reclaimed.

const SWITCH: &str = include_str!("../kernel/src/interrupts/context_switch.rs");
const SCHEDULER: &str = include_str!("../kernel/src/task/scheduler.rs");
const KVA: &str = include_str!("../kernel/src/memory/kva.rs");

/// The body of the first `fn {name}(` in `source`, to its closing brace at
/// the start of a line.
fn function<'a>(source: &'a str, name: &str) -> &'a str {
    let signature = format!("fn {name}(");
    let start = source.find(&signature).unwrap_or_else(|| panic!("missing {name}"));
    source[start..].split_once("\n}").unwrap_or_else(|| panic!("missing closing brace of {name}")).0
}

/// `body` without its comment lines and without each `if` block that starts
/// at four spaces' indent, so what is left runs on each call.
fn unconditional(body: &str) -> String {
    let mut kept = String::new();
    let mut skipping = false;
    for line in body.lines() {
        let code = line.trim_start();
        if code.starts_with("//") {
            continue;
        }
        if skipping {
            if line == "    }" {
                skipping = false;
            }
            continue;
        }
        if line.starts_with("    if ") && line.ends_with('{') {
            skipping = true;
            continue;
        }
        kept.push_str(line);
        kept.push('\n');
    }
    kept
}

#[test]
fn every_x86_idle_pass_runs_the_aged_drain() {
    let idle = function(SWITCH, "idle_loop");
    let lines: Vec<&str> = idle.lines().map(str::trim).collect();
    let call = lines
        .iter()
        .position(|line| *line == "crate::task::scheduler::reclaim_terminated_threads_from_idle();")
        .expect("the x86 idle loop calls reclaim_terminated_threads_from_idle");
    assert!(!lines[call - 1].starts_with("#[cfg"), "the idle loop's reclamation call is compiled out of some builds");

    let hook = unconditional(function(SCHEDULER, "reclaim_terminated_threads_from_idle"));
    assert!(
        hook.contains("crate::memory::kva::flush_aged(crate::time::get_ticks());"),
        "reclaim_terminated_threads_from_idle must call kva::flush_aged with the current tick on every call:\n{hook}"
    );

    let drain = function(KVA, "flush_aged");
    assert!(drain.contains("window.take_aged(now)"), "kva::flush_aged must drain through Window::take_aged");
}

#[test]
fn the_check_sees_a_drain_removed_or_made_conditional() {
    let hook = "fn reclaim_terminated_threads_from_idle() {\n    if TERMINATED_UNRECLAIMED.load(Ordering::Acquire) != 0 {\n        reclaim_terminated_threads_from_idle_pass();\n        crate::memory::kva::flush_aged(crate::time::get_ticks());\n    }\n";
    assert!(!unconditional(hook).contains("flush_aged("));
    let removed = "fn reclaim_terminated_threads_from_idle() {\n    // crate::memory::kva::flush_aged(crate::time::get_ticks());\n";
    assert!(!unconditional(removed).contains("flush_aged("));
}
