//! Tests for stack allocation bounds checking logic
//!
//! These tests verify that the bounds checking in `kernel/src/memory/stack.rs`
//! correctly prevents allocations that would:
//! 1. Extend to or past the end of the kernel stack region
//! 2. Overflow when computing the proposed end address
//! 3. Allow allocation AT the boundary (the >= check prevents this)
//!
//! These tests mirror the logic in `check_kernel_stack_bounds` but run on the
//! host machine rather than within the kernel.

/// Memory layout constants (mirrored from kernel/src/memory/layout.rs)
const KERNEL_STACK_ALLOC_START: u64 = 0xFFFF_C900_0000_0000;
const KERNEL_STACK_REGION_END: u64 = 0xFFFF_CA00_0000_0000;

/// Standard stack sizes for testing
const PAGE_SIZE: u64 = 4096;
const STACK_64K: u64 = 64 * 1024; // 64 KiB stack
const STACK_WITH_GUARD: u64 = STACK_64K + PAGE_SIZE; // Stack + guard page

/// Check if a proposed kernel stack allocation is valid.
///
/// This mirrors the logic in `kernel::memory::stack::check_kernel_stack_bounds`.
fn check_kernel_stack_bounds(current_addr: u64, size: u64) -> Result<u64, &'static str> {
    let proposed_end = current_addr.saturating_add(size);

    if proposed_end >= KERNEL_STACK_REGION_END {
        return Err("Out of virtual address space for kernel stacks");
    }

    if proposed_end < current_addr {
        return Err("Out of virtual address space for kernel stacks");
    }

    Ok(proposed_end)
}

// ============================================================================
// Kernel Stack Bounds Check Tests
// ============================================================================

#[test]
fn test_kernel_stack_bounds_normal_allocation() {
    let current = KERNEL_STACK_ALLOC_START;
    let size = STACK_WITH_GUARD;

    let result = check_kernel_stack_bounds(current, size);
    assert!(result.is_ok(), "Normal kernel allocation should succeed");
}

#[test]
fn test_kernel_stack_bounds_at_boundary_fails() {
    let remaining_space = KERNEL_STACK_REGION_END - KERNEL_STACK_ALLOC_START;
    let current = KERNEL_STACK_ALLOC_START;
    let size = remaining_space;

    let result = check_kernel_stack_bounds(current, size);
    assert!(result.is_err(), "Kernel allocation at boundary should fail");
}

#[test]
fn test_kernel_stack_bounds_one_byte_before_boundary_succeeds() {
    let remaining_space = KERNEL_STACK_REGION_END - KERNEL_STACK_ALLOC_START;
    let current = KERNEL_STACK_ALLOC_START;
    let size = remaining_space - 1;

    let result = check_kernel_stack_bounds(current, size);
    assert!(
        result.is_ok(),
        "Kernel allocation one byte before boundary should succeed"
    );
}
