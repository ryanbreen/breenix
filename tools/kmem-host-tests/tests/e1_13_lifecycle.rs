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

/// #3369: a deadline wait never grows the timer heap. Every timer heap is a
/// `DeadlineHeap`, every push passes the liveness check its compaction uses,
/// and admission reserves room in every CPU's heap.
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
