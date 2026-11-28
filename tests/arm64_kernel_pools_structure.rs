//! The ARM64 kernel heap and kernel stacks are not chosen by platform
//! (audit locals, DEV-29(4), DEV-27(2)), and neither has a physical pool of
//! its own: the heap's layers take their frames from the frame pool (E1-9),
//! and the kernel stacks are buddy blocks mapped into the stack window
//! (E1-10).
//!
//! These checks pin that no platform test chooses the heap size, that no
//! fixed physical address names the heap or a stack pool, and that the frame
//! pool's builder carves neither.

use std::fs;
use std::path::PathBuf;

fn repo_text(relative: &str) -> String {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    fs::read_to_string(root.join(relative)).unwrap_or_else(|_| panic!("read {relative}"))
}

fn code_only(source: &str) -> String {
    source
        .lines()
        .map(|line| line.find("//").map_or(line, |cut| &line[..cut]))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn the_heap_and_stack_pools_are_not_chosen_by_platform() {
    for file in ["kernel/src/memory/heap.rs", "kernel/src/memory/kernel_stack.rs"] {
        let code = code_only(&repo_text(file));
        assert!(!code.contains("is_qemu"), "{file} chooses its layout by platform");
        assert!(!code.contains("QEMU_HEAP_SIZE"), "{file} keeps a QEMU-only heap size");
    }
    let stacks = code_only(&repo_text("kernel/src/memory/kernel_stack.rs"));
    for fixed in ["0x5820_0000", "0x5A20_0000"] {
        assert!(!stacks.contains(fixed), "the kernel-stack pool is pinned at {fixed}");
    }
    let heap = code_only(&repo_text("kernel/src/memory/heap.rs"));
    assert!(!heap.contains("0x5020_0000"), "the ARM64 heap is pinned at 0x5020_0000");
}

/// Both frame-pool paths, the device tree's and the UEFI map's, build the
/// pool through one function, and no function carves a kernel-stack pool out
/// of it: the stacks come from the stack window (E1-10).
#[test]
fn both_frame_pool_paths_carve_no_stack_pool() {
    let config = code_only(&repo_text("kernel/src/platform_config.rs"));
    let built = config.find("fn frame_pool_over").expect("one frame-pool builder");
    let uses = config.matches("frame_pool_over(").count();
    assert!(built > 0 && uses >= 3, "the device-tree and UEFI paths must both build the pool");
    assert!(!config.contains("QEMU_HEAP_SIZE"), "the QEMU path keeps its own heap size");
    for file in [
        "kernel/src/platform_config.rs",
        "kernel/src/memory/boot_ranges_arm64.rs",
        "libs/arm64-boot-contract/src/phys_memory.rs",
    ] {
        let code = code_only(&repo_text(file));
        for pool in ["place_kernel_pools", "KernelPools", "KERNEL_STACK_POOL"] {
            assert!(!code.contains(pool), "{file} still carves a kernel-stack pool ({pool})");
        }
    }
    let stacks = code_only(&repo_text("kernel/src/memory/kernel_stack.rs"));
    assert!(
        stacks.contains("kva::reserve(WindowId::Stack"),
        "kernel stacks must take their VA from the stack window"
    );
}

/// A saved SP can be its stack's top (a user thread that has not run yet),
/// and since E1-10 the word 0x20 above a top is the next slot's guard page.
/// The ERET resume trace reads that word only when it lies inside the
/// thread's own kernel stack.
#[test]
fn the_eret_resume_trace_reads_inside_its_own_stack() {
    let switch = code_only(&repo_text("kernel/src/arch_impl/aarch64/context_switch.rs"));
    let start = switch.find("fn trace_eret_resume(").expect("trace_eret_resume");
    let body = &switch[start..];
    let body = &body[..body.find("\nfn ").unwrap_or(body.len())];
    let bound = body
        .find("kernel_stack::stack_holds_word(")
        .expect("trace_eret_resume must bound its slot read by the thread's kernel stack");
    let read = body
        .find("read_volatile(")
        .expect("trace_eret_resume reads the resume slot");
    assert!(bound < read, "the stack bound must come before the read");
    assert!(!body.contains("sp >= 0x20"), "the old unbounded guard is back");
}
