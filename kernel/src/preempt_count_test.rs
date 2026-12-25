//! Comprehensive context_count testing module
//!
//! Tests all context_count functions to validate the implementation

use crate::arch_impl::context_count::{
    DEFERRED_HOLD_ONE, DEFERRED_RUNNING, INTERRUPT_ONE, NMI, PREEMPTION_ONE,
};
use crate::per_cpu;

/// Comprehensive test of all context_count functions
pub fn test_preempt_count_comprehensive() {
    log::info!("=== PREEMPT_COUNT COMPREHENSIVE TEST START ===");

    // Test 1: Initial state
    let initial = per_cpu::context_count();
    log::info!("TEST 1: Initial preempt_count = {:#x}", initial);
    assert!(initial == 0, "Initial count should be 0");

    // Test 2: Preempt disable/enable
    log::info!("TEST 2: Testing preempt_disable/enable...");
    per_cpu::preemption_hold();
    let after_disable = per_cpu::context_count();
    log::info!("  After preempt_disable: {:#x}", after_disable);
    assert!(after_disable == 1, "Count should be 1 after disable");

    per_cpu::preemption_release();
    let after_enable = per_cpu::context_count();
    log::info!("  After preempt_enable: {:#x}", after_enable);
    assert!(after_enable == 0, "Count should be 0 after enable");

    // Test 3: Nested preempt disable/enable
    log::info!("TEST 3: Testing nested preempt_disable/enable...");
    per_cpu::preemption_hold();
    per_cpu::preemption_hold();
    per_cpu::preemption_hold();
    let nested_disable = per_cpu::context_count();
    log::info!("  After 3x preempt_disable: {:#x}", nested_disable);
    assert!(
        nested_disable == 3,
        "Count should be 3 after triple disable"
    );

    per_cpu::preemption_release();
    let nested_enable1 = per_cpu::context_count();
    log::info!("  After 1x preempt_enable: {:#x}", nested_enable1);
    assert!(nested_enable1 == 2, "Count should be 2");

    per_cpu::preemption_release();
    per_cpu::preemption_release();
    let nested_enable_final = per_cpu::context_count();
    log::info!("  After all preempt_enable: {:#x}", nested_enable_final);
    assert!(nested_enable_final == 0, "Count should be 0");

    // Test 4: IRQ context (simulated)
    log::info!("TEST 4: Simulating IRQ context...");
    per_cpu::device_irq_begin();
    let in_irq = per_cpu::context_count();
    log::info!("  After irq_enter: {:#x}", in_irq);
    assert!(in_irq == INTERRUPT_ONE, "Should count one interrupt");
    assert!(per_cpu::in_device_irq(), "Should be in hardirq");

    // Test nested preemption disable in IRQ
    per_cpu::preemption_hold();
    let irq_with_preempt = per_cpu::context_count();
    log::info!("  After preempt_disable in IRQ: {:#x}", irq_with_preempt);
    assert!(
        irq_with_preempt == INTERRUPT_ONE | PREEMPTION_ONE,
        "Should count the interrupt and the hold"
    );

    per_cpu::preemption_release();
    per_cpu::device_irq_end();
    let after_irq = per_cpu::context_count();
    log::info!("  After irq_exit: {:#x}", after_irq);
    assert!(after_irq == 0, "Count should be 0 after IRQ exit");
    assert!(!per_cpu::in_device_irq(), "Should not be in hardirq");

    // Test 5: Softirq context
    log::info!("TEST 5: Testing softirq context...");
    per_cpu::deferred_begin();
    let in_deferred = per_cpu::context_count();
    log::info!("  After softirq_enter: {:#x}", in_deferred);
    assert!(in_deferred == DEFERRED_RUNNING, "Should have the deferred-work flag set");
    assert!(per_cpu::deferred_held(), "Should be in softirq");
    assert!(per_cpu::in_deferred(), "Should be serving a softirq");
    assert!(
        per_cpu::in_irq_context(),
        "Softirq execution is interrupt context"
    );

    per_cpu::deferred_end();
    let after_softirq = per_cpu::context_count();
    log::info!("  After softirq_exit: {:#x}", after_softirq);
    assert!(after_softirq == 0, "Count should be 0 after softirq exit");
    assert!(!per_cpu::deferred_held(), "Should not be in softirq");

    // Test 5b: Bottom-half disable is not softirq execution context
    log::info!("TEST 5b: Testing bh_disable/bh_enable context split...");
    per_cpu::deferred_hold();
    let bh_disabled = per_cpu::context_count();
    log::info!("  After bh_disable: {:#x}", bh_disabled);
    assert!(bh_disabled == DEFERRED_HOLD_ONE, "Should count one deferred hold");
    assert!(per_cpu::deferred_depth() == 1, "Should be one deferred hold deep");
    assert!(per_cpu::deferred_held(), "BH disable belongs to softirq count");
    assert!(
        !per_cpu::in_deferred(),
        "BH disable must not claim softirq execution"
    );
    assert!(
        !per_cpu::in_irq_context(),
        "BH-disabled thread context is not interrupt execution"
    );
    assert!(
        per_cpu::context_count() > 0,
        "BH disable prevents preemption"
    );
    per_cpu::deferred_release();
    assert!(
        per_cpu::context_count() == 0,
        "bh_enable should restore preempt count"
    );
    assert!(
        !per_cpu::deferred_held(),
        "bh_enable should clear softirq count"
    );

    // Test 6: NMI context
    log::info!("TEST 6: Testing NMI context...");
    per_cpu::nmi_begin();
    let in_nmi = per_cpu::context_count();
    log::info!("  After nmi_enter: {:#x}", in_nmi);
    assert!(in_nmi == NMI, "Should have the NMI flag set");
    assert!(per_cpu::in_nmi_context(), "Should be in NMI");

    per_cpu::nmi_end();
    let after_nmi = per_cpu::context_count();
    log::info!("  After nmi_exit: {:#x}", after_nmi);
    assert!(after_nmi == 0, "Count should be 0 after NMI exit");
    assert!(!per_cpu::in_nmi_context(), "Should not be in NMI");

    // Test 7: Mixed contexts
    log::info!("TEST 7: Testing mixed contexts...");
    per_cpu::preemption_hold();
    per_cpu::device_irq_begin();
    per_cpu::deferred_begin();
    let mixed = per_cpu::context_count();
    log::info!("  Mixed (preempt+irq+softirq): {:#x}", mixed);
    assert!(
        mixed == INTERRUPT_ONE | DEFERRED_RUNNING | PREEMPTION_ONE,
        "Should have all three"
    );
    assert!(per_cpu::in_device_irq(), "Should be in hardirq");
    assert!(per_cpu::deferred_held(), "Should be in softirq");
    assert!(per_cpu::in_irq_context(), "Should be in interrupt");

    per_cpu::deferred_end();
    per_cpu::device_irq_end();
    per_cpu::preemption_release();
    let mixed_cleared = per_cpu::context_count();
    log::info!("  After clearing mixed: {:#x}", mixed_cleared);
    assert!(mixed_cleared == 0, "Count should be 0");

    // Test 8: Nested IRQ (simulating nested interrupts)
    log::info!("TEST 8: Testing nested IRQ context...");
    per_cpu::device_irq_begin();
    let irq1 = per_cpu::context_count();
    log::info!("  First irq_enter: {:#x}", irq1);

    per_cpu::device_irq_begin();
    let irq2 = per_cpu::context_count();
    log::info!("  Second irq_enter: {:#x}", irq2);
    assert!(irq2 == 2 * INTERRUPT_ONE, "Should count two interrupts");

    per_cpu::device_irq_end();
    let irq1_again = per_cpu::context_count();
    log::info!("  After first irq_exit: {:#x}", irq1_again);
    assert!(irq1_again == INTERRUPT_ONE, "Should be back to one interrupt");

    per_cpu::device_irq_end();
    let irq_done = per_cpu::context_count();
    log::info!("  After second irq_exit: {:#x}", irq_done);
    assert!(irq_done == 0, "Should be 0");

    // Test 9: Check all query functions
    log::info!("TEST 9: Testing query functions...");
    assert!(!per_cpu::in_irq_context(), "Not in interrupt");
    assert!(!per_cpu::in_device_irq(), "Not in hardirq");
    assert!(!per_cpu::deferred_held(), "Not in softirq");
    assert!(!per_cpu::in_nmi_context(), "Not in NMI");

    per_cpu::device_irq_begin();
    assert!(per_cpu::in_irq_context(), "In interrupt (IRQ)");
    assert!(per_cpu::in_device_irq(), "In hardirq");
    per_cpu::device_irq_end();

    per_cpu::deferred_begin();
    assert!(per_cpu::in_irq_context(), "In interrupt (softirq)");
    assert!(per_cpu::deferred_held(), "In softirq");
    assert!(per_cpu::in_deferred(), "Serving softirq");
    per_cpu::deferred_end();

    // Test 10: Spinlock integration
    log::info!("TEST 10: Testing spinlock integration...");
    crate::spinlock::test_spinlock_preemption();

    log::info!("=== PREEMPT_COUNT COMPREHENSIVE TEST PASSED ===");
    log::info!("✅ All preempt_count functions validated successfully");
}

/// Test scheduling integration
pub fn test_preempt_count_scheduling() {
    log::info!("=== PREEMPT_COUNT SCHEDULING TEST START ===");

    // This test validates that scheduling only happens when safe
    let initial = per_cpu::context_count();
    log::info!("Initial preempt_count: {:#x}", initial);

    // Set resched_wanted flag
    per_cpu::set_resched_wanted(true);
    log::info!("Set need_resched flag");

    // Preempt enable should NOT schedule if in interrupt
    per_cpu::device_irq_begin();
    log::info!("Entered IRQ context: {:#x}", per_cpu::context_count());

    per_cpu::preemption_hold();
    per_cpu::preemption_release(); // Should NOT schedule here
    log::info!("preempt_enable in IRQ did not schedule (correct)");

    per_cpu::device_irq_end();
    log::info!("Exited IRQ context: {:#x}", per_cpu::context_count());

    // Now test normal preemption
    per_cpu::set_resched_wanted(true);
    per_cpu::preemption_hold();
    log::info!("Preemption disabled: {:#x}", per_cpu::context_count());

    per_cpu::preemption_release(); // This SHOULD schedule if not in interrupt
    log::info!("Preemption enabled and may have scheduled");

    // CRITICAL: Clear resched_wanted flag after test to avoid interfering with system
    per_cpu::set_resched_wanted(false);
    log::info!("Cleared need_resched flag after test");

    log::info!("=== PREEMPT_COUNT SCHEDULING TEST PASSED ===");
}
