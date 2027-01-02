//! Proper Unix fork() implementation with Copy-on-Write optimization
//!
//! This module implements proper fork semantics. Two modes are available:
//!
//! 1. **Copy-on-Write (CoW)** - `setup_cow_pages()`: Marks pages as shared and
//!    read-only. Pages are only copied when written to (handled by page fault).
//!    This is much faster for fork+exec patterns.
//!
//! 2. **Full Copy** - `copy_user_pages()`: Immediately copies all pages. Used
//!    as fallback and for testing.

use crate::memory::frame_allocator::allocate_frame;
use crate::memory::process_memory::{make_cow_flags, ForkCursor, ProcessPageTable};
use crate::memory::vma::{MmapFlags, Vma};
use crate::memory::vma_index::VmaIndex;
use crate::process::Process;
#[cfg(target_arch = "x86_64")]
use crate::process::ProcessId;
#[cfg(target_arch = "x86_64")]
use crate::task::thread::Thread;

// Import paging types - use x86_64 crate on x86_64, arch_stub on other platforms
#[cfg(target_arch = "x86_64")]
use x86_64::structures::paging::{Page, PageTableFlags, PhysFrame, Size4KiB};
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::{Page, PageTableFlags, PhysFrame, Size4KiB, VirtAddr};

/// Copy all mapped user pages from parent to child
///
/// This implements proper fork() semantics by:
/// 1. Walking parent's page tables to find all mapped user pages
/// 2. Allocating new physical frames for the child
/// 3. Copying the page contents from parent to child
/// 4. Mapping the new frames in child's page table with same flags
///
/// Returns the number of pages copied.
pub fn copy_user_pages(
    parent_page_table: &ProcessPageTable,
    child_page_table: &mut ProcessPageTable,
) -> Result<usize, &'static str> {
    let phys_offset = crate::memory::physical_memory_offset();
    let mut pages_copied = 0;
    let mut copy_error: Option<&'static str> = None;

    log::info!("copy_user_pages: starting to copy parent's address space to child");

    // Walk parent's page tables and copy each mapped page
    parent_page_table.walk_mapped_pages(|virt_addr, parent_phys, flags| {
        // Skip if we've already encountered an error
        if copy_error.is_some() {
            return;
        }

        // Only copy user-accessible pages (skip any kernel pages that slipped through)
        if !flags.contains(PageTableFlags::USER_ACCESSIBLE) {
            log::trace!(
                "copy_user_pages: skipping non-user page at {:#x}",
                virt_addr.as_u64()
            );
            return;
        }

        // The child's constructor already installed the shared clock frame.
        let addr = virt_addr.as_u64();
        if crate::time::user_clock::intersects(addr, addr + 4096) {
            return;
        }

        // Allocate a new physical frame for the child
        let child_frame = match allocate_frame() {
            Some(frame) => frame,
            None => {
                log::error!(
                    "copy_user_pages: out of memory allocating frame for {:#x}",
                    virt_addr.as_u64()
                );
                copy_error = Some("Out of memory during fork");
                return;
            }
        };

        // Copy the page contents from parent to child
        // Access both pages via the kernel's physical memory offset
        let parent_virt = phys_offset + parent_phys.as_u64();
        let child_virt = phys_offset + child_frame.start_address().as_u64();

        unsafe {
            core::ptr::copy_nonoverlapping(
                parent_virt.as_ptr::<u8>(),
                child_virt.as_mut_ptr::<u8>(),
                4096, // PAGE_SIZE
            );
        }

        // Map the new frame in child's page table with the same flags
        let page = Page::<Size4KiB>::containing_address(virt_addr);
        if let Err(e) = child_page_table.map_page(page, child_frame, flags) {
            log::error!(
                "copy_user_pages: failed to map page {:#x} in child: {}",
                virt_addr.as_u64(),
                e
            );
            copy_error = Some("Failed to map page in child");
            return;
        }

        pages_copied += 1;
        log::trace!(
            "copy_user_pages: copied page {:#x} (parent phys {:#x} -> child phys {:#x})",
            virt_addr.as_u64(),
            parent_phys.as_u64(),
            child_frame.start_address().as_u64()
        );
    })?;

    if let Some(err) = copy_error {
        return Err(err);
    }

    log::info!(
        "copy_user_pages: copied {} pages from parent to child",
        pages_copied
    );
    Ok(pages_copied)
}

/// Check if a virtual address falls within a MAP_SHARED VMA.
///
/// The walk goes up through the address space, so `last`, the mapping that held
/// the page before, most often holds this one too.
fn is_in_shared_vma<'a>(virt_addr: VirtAddr, vmas: &'a VmaIndex, last: &mut Option<&'a Vma>) -> bool {
    if !last.is_some_and(|vma| (vma.start.as_u64()..vma.end.as_u64()).contains(&virt_addr.as_u64())) {
        *last = vmas.find(virt_addr.as_u64());
    }
    last.is_some_and(|vma| vma.flags.contains(MmapFlags::SHARED))
}

/// Set up Copy-on-Write sharing between parent and child
///
/// Instead of copying all pages immediately (expensive), this function:
/// 1. Marks writable pages as read-only in BOTH parent and child (CoW flag)
/// 2. Maps the same physical frames in both page tables
/// 3. Tracks shared frames via reference counting
///
/// Pages in MAP_SHARED VMAs are shared directly with full write permissions
/// preserved (no CoW). Both parent and child write to the same physical pages.
///
/// When either process later writes to a CoW page, a page fault occurs,
/// the page is copied, and the writing process gets a private copy.
///
/// Read-only pages (like code sections) are shared directly without CoW
/// overhead since they can never be written.
///
/// Returns the number of pages set up for sharing.
#[allow(dead_code)]
pub fn setup_cow_pages(
    parent_page_table: &ProcessPageTable,
    child_page_table: &mut ProcessPageTable,
) -> Result<usize, &'static str> {
    // No VMAs provided — treat all pages as MAP_PRIVATE (legacy behavior)
    setup_cow_pages_with_vmas(parent_page_table, child_page_table, &VmaIndex::new(), &[])
}

/// Set up Copy-on-Write sharing, respecting MAP_SHARED VMAs.
///
/// Pages in MAP_SHARED VMAs are shared directly (same physical frame,
/// writable in both processes). Pages in the parent ranges `skip` (window
/// mappings, which fork does not copy) are left out. All other pages use CoW.
///
/// Called from both architectures' production fork path, `ForkCopy::copy`
/// under `sys_fork`, so it is dead on no build configuration (#745).
///
/// The parent's table is walked once and each writable private page is
/// write-protected in place as it is shared (`share_user_leaves`). A fork
/// calls this holding the parent's copy claim (`memory::fork_copy`), not
/// PROCESS_MANAGER.
pub fn setup_cow_pages_with_vmas(
    parent_page_table: &ProcessPageTable,
    child_page_table: &mut ProcessPageTable,
    vmas: &VmaIndex,
    skip: &[(u64, u64)],
) -> Result<usize, &'static str> {
    let mut pages_shared = 0;
    let mut cursor = ForkCursor::default();
    let mut last = None;
    let shared = parent_page_table.share_user_leaves(|virt_addr, phys_addr, flags| {
        // A page protected against all access (PROT_NONE) has no user access
        // and is the process's all the same: the child gets its contents
        // (fork(2)). Its custody record tells it from a kernel page.
        if !flags.contains(PageTableFlags::USER_ACCESSIBLE)
            && !parent_page_table.has_leaf_record(virt_addr.as_u64())
        {
            return Ok(None);
        }

        // Do-not-copy ranges (window mappings) give the child no page at all.
        let addr = virt_addr.as_u64();
        if skip.iter().any(|&(start, end)| start <= addr && addr < end) {
            return Ok(None);
        }

        // ARM64 WORKAROUND: Skip huge pages (2MB blocks) from boot page tables.
        // These can't be manipulated as 4KB pages. They use identity mapping
        // which is shared anyway, so CoW isn't needed for them.
        #[cfg(target_arch = "aarch64")]
        if flags.contains(PageTableFlags::HUGE_PAGE) {
            pages_shared += 1;
            return Ok(None);
        }

        let page = Page::<Size4KiB>::containing_address(virt_addr);
        let frame = PhysFrame::containing_address(phys_addr);

        // MAP_SHARED pages: share directly with full write permissions preserved.
        // Both parent and child write to the SAME physical frame — no CoW.
        if is_in_shared_vma(virt_addr, vmas, &mut last) {
            child_page_table
                .map_forked_page(&mut cursor, page, frame, flags)
                .map_err(|_| "Failed to share MAP_SHARED page")?;
            pages_shared += 1;
            return Ok(None);
        }

        if flags.contains(PageTableFlags::WRITABLE) {
            // Writable page - needs CoW protection in both tables. The child
            // maps the frame first; the walk then write-protects the parent's
            // descriptor and flushes the parent's translations of it.
            let cow_flags = make_cow_flags(flags);
            child_page_table
                .map_forked_page(&mut cursor, page, frame, cow_flags)
                .map_err(|_| "Failed to map CoW page in child")?;
            pages_shared += 1;
            return Ok(Some(cow_flags));
        }

        // Read-only page (e.g., code) or one without access - share directly
        // without CoW flag.
        // mprotect(2) copies one before it may be written (`unshare_page`).
        child_page_table
            .map_forked_page(&mut cursor, page, frame, flags)
            .map_err(|_| "Failed to share read-only page")?;
        pages_shared += 1;
        Ok(None)
    });
    child_page_table.finish_forked_pages(cursor);
    shared?;
    // A page in swap gets no frame: the child refers to the same slot, and
    // each process reads a copy of its own.
    if !parent_page_table.swapped.is_empty() {
        let skipped = |addr: u64| skip.iter().any(|&(start, end)| start <= addr && addr < end);
        child_page_table
            .swapped
            .copy_from(&parent_page_table.swapped, skipped, crate::memory::swap::share)
            .map_err(|_| "Failed to share a swapped page")?;
    }
    Ok(pages_shared)
}

/// Copy memory from parent process to child process
///
/// This implements full copy for fork() semantics including:
/// 1. All program code and data pages
/// 2. Stack contents
/// 3. Heap (if any)
/// 4. Other mapped regions
/// Note: Uses architecture-specific register names via copy_stack_state
#[cfg(target_arch = "x86_64")]
#[allow(dead_code)]
pub fn copy_process_memory(
    parent_pid: ProcessId,
    child_process: &mut Process,
    parent_page_table: &ProcessPageTable,
    child_page_table: &mut ProcessPageTable,
    parent_thread: &Thread,
    child_thread: &mut Thread,
) -> Result<(), &'static str> {
    log::info!(
        "copy_process_memory: copying from parent {} to child {}",
        parent_pid.as_u64(),
        child_process.id.as_u64()
    );

    // Copy all user pages from parent to child
    let pages_copied = copy_user_pages(parent_page_table, child_page_table)?;
    log::info!("copy_process_memory: copied {} user pages", pages_copied);


    // Adjust child's stack pointer relative to parent's
    copy_stack_state(parent_thread, child_thread)?;

    log::info!("copy_process_memory: completed successfully");
    Ok(())
}

/// Copy stack state from parent to child
///
/// The actual stack pages are already copied by copy_user_pages().
/// This function adjusts the child's RSP to the same relative position
/// in its stack as the parent's RSP is in the parent's stack.
/// Note: Uses architecture-specific register names
#[cfg(target_arch = "x86_64")]
fn copy_stack_state(parent_thread: &Thread, child_thread: &mut Thread) -> Result<(), &'static str> {
    let parent_stack_top = parent_thread.stack_top.as_u64();
    let child_stack_top = child_thread.stack_top.as_u64();
    let parent_rsp = parent_thread.context.rsp;

    // Calculate how far the parent's RSP is from the top of its stack
    let stack_offset_from_top = parent_stack_top.saturating_sub(parent_rsp);

    // Set child's RSP to the same relative position in its stack
    let child_rsp = child_stack_top.saturating_sub(stack_offset_from_top);
    child_thread.context.rsp = child_rsp;

    log::debug!(
        "copy_stack_state: parent RSP={:#x} (offset {} from top {:#x})",
        parent_rsp,
        stack_offset_from_top,
        parent_stack_top
    );
    log::debug!(
        "copy_stack_state: child RSP={:#x} (top={:#x})",
        child_rsp,
        child_stack_top
    );

    Ok(())
}

/// Copy stack contents from parent to child (for when stacks are at different addresses)
///
/// This is used when the child has a separate stack allocation from the parent.
/// The stack pages need to be copied separately from the main copy_user_pages
/// because they may be at different virtual addresses.
/// Note: Uses architecture-specific register names
#[cfg(target_arch = "x86_64")]
#[allow(dead_code)]
pub fn copy_stack_contents(
    parent_thread: &Thread,
    child_thread: &mut Thread,
    parent_page_table: &ProcessPageTable,
    child_page_table: &ProcessPageTable,
) -> Result<(), &'static str> {
    let phys_offset = crate::memory::physical_memory_offset();

    let parent_stack_top = parent_thread.stack_top.as_u64();
    let parent_stack_bottom = parent_thread.stack_bottom.as_u64();
    let parent_rsp = parent_thread.context.rsp;

    let child_stack_top = child_thread.stack_top.as_u64();
    let child_stack_bottom = child_thread.stack_bottom.as_u64();

    // Calculate stack usage
    let stack_used = parent_stack_top.saturating_sub(parent_rsp);
    let parent_stack_size = parent_stack_top.saturating_sub(parent_stack_bottom);
    let child_stack_size = child_stack_top.saturating_sub(child_stack_bottom);

    log::debug!(
        "copy_stack_contents: parent stack [{:#x}..{:#x}], RSP={:#x}, used={}",
        parent_stack_bottom,
        parent_stack_top,
        parent_rsp,
        stack_used
    );
    log::debug!(
        "copy_stack_contents: child stack [{:#x}..{:#x}]",
        child_stack_bottom,
        child_stack_top
    );

    if parent_stack_size != child_stack_size {
        log::warn!(
            "Stack size mismatch: parent={}, child={}",
            parent_stack_size,
            child_stack_size
        );
    }

    // Set child's RSP to same relative position
    let child_rsp = child_stack_top.saturating_sub(stack_used);
    child_thread.context.rsp = child_rsp;

    // Copy stack pages that are actually in use
    // Start from the page containing RSP to the top of stack
    let start_page_addr = parent_rsp & !0xFFF; // Page-align down
    let mut parent_page_addr = start_page_addr;

    while parent_page_addr < parent_stack_top {
        // Calculate corresponding child page address
        let offset_from_top = parent_stack_top - parent_page_addr;
        let child_page_addr = child_stack_top - offset_from_top;

        // Translate parent page to physical
        let parent_phys = match parent_page_table.translate_page(VirtAddr::new(parent_page_addr)) {
            Some(phys) => phys,
            None => {
                log::warn!(
                    "copy_stack_contents: parent stack page {:#x} not mapped, skipping",
                    parent_page_addr
                );
                parent_page_addr += 4096;
                continue;
            }
        };

        // Translate child page to physical
        let child_phys = match child_page_table.translate_page(VirtAddr::new(child_page_addr)) {
            Some(phys) => phys,
            None => {
                log::error!(
                    "copy_stack_contents: child stack page {:#x} not mapped!",
                    child_page_addr
                );
                return Err("Child stack page not mapped");
            }
        };

        // Copy via kernel physical mapping
        let parent_virt = phys_offset + parent_phys.as_u64();
        let child_virt = phys_offset + child_phys.as_u64();

        unsafe {
            core::ptr::copy_nonoverlapping(
                parent_virt.as_ptr::<u8>(),
                child_virt.as_mut_ptr::<u8>(),
                4096,
            );
        }

        log::trace!(
            "copy_stack_contents: copied stack page {:#x} -> {:#x}",
            parent_page_addr,
            child_page_addr
        );

        parent_page_addr += 4096;
    }

    log::debug!(
        "copy_stack_contents: set child RSP to {:#x}",
        child_thread.context.rsp
    );

    Ok(())
}

/// Copy other process state that should be inherited by fork()
///
/// This function copies the rest of the process state that a child should inherit from its parent
/// according to POSIX fork() semantics:
///
/// The caller supplies the child's descriptor table before copying this state.
///
/// - **Signal handlers**: The mask, with no signal pending, came with the row
///   (`Process::try_fork_child`). The dispositions are the parent's as of this
///   hold of the process manager, in which its descriptors are copied too.
///
/// - **Process group ID (pgid)**: Already copied during Process::new() creation in the
///   fork path. Verified here for consistency.
///
/// - **Session ID (sid)**: Already copied during Process::new() creation in the fork path.
///   Verified here for consistency.
///
/// - **umask and supplementary groups**: Inherited unchanged; exec preserves both.
///
/// - **Current working directory**: Inherited from parent in fork_internal().
///
/// Note: Memory (pages, heap bounds) and stack are copied separately by copy_user_pages()
/// and copy_stack_contents() before this function is called.
pub fn copy_process_state(parent_process: &Process, child_process: &mut Process) -> Result<(), &'static str> {
    // NOTE: No logging — called from fork under PM lock (interrupts disabled on ARM64).

    // The limits came with the row (`Process::try_fork_child`): the child's
    // address space was built with them, and replacing them here would leave
    // it enforcing other limits than the row reports (#3375 review).
    child_process.signals.follow_dispositions(&parent_process.signals);
    // Another thread may have given the forking one its filters meanwhile
    // (SECCOMP_FILTER_FLAG_TSYNC), and the child has those as well.
    child_process.signals.thread.entry.follow(&parent_process.signals.thread.entry);
    child_process.persona = parent_process.persona;

    // Verify/correct process group and session IDs.
    if child_process.pgid != parent_process.pgid {
        child_process.pgid = parent_process.pgid;
    }
    crate::tty::ctty::inherit(child_process, parent_process);

    // Copy the credentials and nice value (the umask travels with the
    // working directory). CPU time is not inherited: the child's account and
    // its children's time start from 0.
    // But not over those of a user namespace made for the child (`Process::enter`).
    if child_process.cred.user_ns == parent_process.cred.user_ns {
        child_process.cred = parent_process.cred.clone();
    }
    child_process.nice = parent_process.nice;
    child_process.oom_score_adj = parent_process.oom_score_adj;

    // The scheduling policy (#1320). Under SCHED_RESET_ON_FORK the child
    // starts with SCHED_OTHER in place of a real-time policy and with no
    // negative nice value.
    if let Some(parent_sched) = parent_process.main_thread.as_ref().map(|thread| thread.sched) {
        if let Some(thread) = child_process.main_thread.as_mut() {
            thread.sched = parent_sched.for_child();
            crate::task::scheduler::publish_rank(thread);
        }
        if parent_sched.reset_on_fork {
            child_process.nice = child_process.nice.max(0);
        }
    }
    // The nice value as the scheduler and CPU accounting read it.
    child_process.signals.thread.usage.set_nice(child_process.nice);
    Ok(())
}

/// Copy page table contents from parent to child (legacy wrapper)
///
/// This is kept for compatibility but now uses the proper copy_user_pages().
#[allow(dead_code)]
pub fn copy_page_table_contents(
    parent_page_table: &ProcessPageTable,
    child_page_table: &mut ProcessPageTable,
) -> Result<(), &'static str> {
    log::info!("copy_page_table_contents: using proper page copying");
    copy_user_pages(parent_page_table, child_page_table)?;
    Ok(())
}
