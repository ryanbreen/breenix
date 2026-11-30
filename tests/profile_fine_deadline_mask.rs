//! The profiler's fine-deadline check reads this CPU's deadline heap with
//! local IRQs masked.
//!
//! Review of #3397: under GICv3 split EOI, `handle_irq` reopens local IRQs
//! before it dispatches the timer PPI, so `fine_deadline_due` can run with
//! IRQs unmasked. A nested timer-rearm SGI then reaches `fine_interval`,
//! which takes a mutable reference to the same per-CPU heap while the
//! sampler holds a shared one. `fine_interval` reads it inside
//! `arch_without_interrupts`; the profiler's read must too.
//!
//! Run: scripts/run-structure-tests.sh profile_fine_deadline_mask

fn function_body<'a>(source: &'a str, signature: &str) -> &'a str {
    let start = source.find(signature).unwrap_or_else(|| panic!("{signature} not found"));
    let open = start + source[start..].find('{').expect("function has a body");
    let mut depth = 0usize;
    for (offset, byte) in source[open..].bytes().enumerate() {
        match byte {
            b'{' => depth += 1,
            b'}' => {
                depth -= 1;
                if depth == 0 {
                    return &source[open..open + offset + 1];
                }
            }
            _ => {}
        }
    }
    panic!("{signature}: unbalanced braces")
}

#[test]
fn fine_deadline_due_masks_local_irqs_around_the_heap_read() {
    let source = include_str!("../kernel/src/arch_impl/aarch64/timer_interrupt.rs");
    let body = function_body(source, "fn fine_deadline_due(");
    let masked = body.find("arch_without_interrupts").expect("the heap read is not inside arch_without_interrupts");
    let read = body.find(".get()").expect("the heap is read through its UnsafeCell");
    assert!(masked < read, "the heap is read before local IRQs are masked");
}
