#[cfg(not(target_arch = "x86_64"))]
#[allow(unused_imports)] // Stubs - only OffsetPageTable and VirtAddr used on ARM64
use crate::memory::arch_stub::{
    Mapper, OffsetPageTable, Page, PageTableFlags, PhysFrame, Size4KiB, VirtAddr,
};
use crate::memory::layout::{PERCPU_STACK_REGION_BASE, PERCPU_STACK_REGION_SIZE};
#[cfg(target_arch = "x86_64")]
use x86_64::structures::paging::{
    Mapper, OffsetPageTable, Page, PageTableFlags, PhysFrame, Size4KiB,
};
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

/// Base address for kernel stack allocation area
/// Must be in kernel space (high canonical addresses)
/// This is placed AFTER the per-CPU stack region to avoid conflicts.
/// Per-CPU stacks use 0xFFFF_C900_0000_0000 + (256 CPUs * 2 MiB stride) = 512 MiB.
pub const KERNEL_STACK_ALLOC_START: u64 =
    PERCPU_STACK_REGION_BASE + PERCPU_STACK_REGION_SIZE as u64;

/// A kernel stack with a guard page below it. A process's stack is pages that
/// its page table owns (`process_memory::map_new_user_stack`).
pub struct GuardedStack {
    /// Start of the allocated region (including guard page)
    allocation_start: VirtAddr,
    /// Top of the usable stack (highest address)
    stack_top: VirtAddr,
    /// Size of the usable stack area (excluding guard page)
    stack_size: usize,
    /// Physical frames backing the stack, in ascending virtual-page order:
    /// page `i` of the stack is `frames[i]`. Dropping the stack returns them.
    frames: alloc::vec::Vec<PhysFrame>,
}

impl GuardedStack {
    /// Create a new guarded stack
    ///
    /// # Arguments
    /// * `stack_size` - Size of the usable stack in bytes (must be page-aligned)
    /// * `mapper` - Page table mapper for allocating pages
    ///
    /// # Returns
    /// A new GuardedStack with a guard page at the bottom
    pub fn new(
        stack_size: usize,
        mapper: &mut OffsetPageTable,
    ) -> Result<Self, &'static str> {
        // Ensure stack size is page-aligned
        if stack_size % 4096 != 0 {
            return Err("Stack size must be page-aligned");
        }

        // Calculate total allocation size (guard page + stack)
        let total_pages = (stack_size / 4096) + 1; // +1 for guard page
        let total_size = total_pages * 4096;

        let allocation_start = Self::find_free_virtual_space(total_size)?;

        log::debug!(
            "Allocating guarded stack at {:#x}, size {} KiB",
            allocation_start.as_u64(),
            total_size / 1024
        );

        // Map the stack pages (excluding guard page)
        let stack_start = allocation_start + 4096u64; // Skip guard page
        let stack_top = stack_start + stack_size as u64;

        // Room for each frame's record, before the first frame is mapped.
        let mut frames = alloc::vec::Vec::new();
        frames
            .try_reserve_exact(stack_size / 4096)
            .map_err(|_| "out of memory for stack")?;
        // Built before mapping, so an error return drops what was mapped.
        let mut stack = GuardedStack {
            allocation_start,
            stack_top,
            stack_size,
            frames,
        };
        stack.map_stack_pages(mapper)?;

        // Guard page is intentionally left unmapped at allocation_start
        log::debug!("Guard page at {:#x} (unmapped)", allocation_start.as_u64());
        log::debug!(
            "Stack region: {:#x} - {:#x} ({} KiB)",
            stack_start.as_u64(),
            stack_top.as_u64(),
            stack_size / 1024
        );

        Ok(stack)
    }

    /// Get the top of the stack (highest usable address)
    pub fn top(&self) -> VirtAddr {
        self.stack_top
    }

    /// Get the bottom of the stack (lowest usable address, just above guard page)
    pub fn bottom(&self) -> VirtAddr {
        self.allocation_start + 4096u64
    }

    /// Get the guard page address
    pub fn guard_page(&self) -> VirtAddr {
        self.allocation_start
    }

    /// Check if an address is within the guard page
    pub fn is_guard_page_access(&self, addr: VirtAddr) -> bool {
        let guard_start = self.allocation_start.as_u64();
        let guard_end = guard_start + 4096;
        let access_addr = addr.as_u64();

        access_addr >= guard_start && access_addr < guard_end
    }

    /// Check if an address is within the stack region
    pub fn contains(&self, addr: VirtAddr) -> bool {
        let stack_start = self.bottom().as_u64();
        let stack_end = self.stack_top.as_u64();
        let access_addr = addr.as_u64();

        access_addr >= stack_start && access_addr < stack_end
    }

    /// Get the size of the usable stack area
    pub fn size(&self) -> usize {
        self.stack_size
    }

    /// Find free virtual address space for stack allocation
    ///
    /// This function uses a simple incrementing allocator. The bounds checking is
    /// performed BEFORE modifying state, ensuring that on error, the allocation
    /// pointer is not corrupted.
    fn find_free_virtual_space(size: usize) -> Result<VirtAddr, &'static str> {
        // For now, use a simple incrementing allocator
        // TODO: Implement proper virtual memory management
        static mut NEXT_KERNEL_STACK_ADDR: u64 = KERNEL_STACK_ALLOC_START;

        unsafe {
            // Use the extracted bounds check function to verify allocation is valid
            // This check happens BEFORE modifying NEXT_KERNEL_STACK_ADDR
            let proposed_end = check_kernel_stack_bounds(NEXT_KERNEL_STACK_ADDR, size as u64)?;

            // Bounds check passed - now safe to update state
            let addr = VirtAddr::new(NEXT_KERNEL_STACK_ADDR);
            NEXT_KERNEL_STACK_ADDR = proposed_end;
            Ok(addr)
        }
    }

    /// Map stack pages with appropriate permissions
    #[cfg(target_arch = "aarch64")]
    fn map_stack_pages(&mut self, _mapper: &mut OffsetPageTable) -> Result<(), &'static str> {
        // ARM64 stack allocation strategy:
        // - The HHDM (higher-half direct map) created by boot.S maps physical RAM
        //   at HHDM_BASE (0xFFFF_0000_0000_0000)
        // - We allocate fresh physical frames via the frame allocator
        // - These frames are automatically accessible via the HHDM
        // - No explicit page table mapping is needed (would fail with ParentEntryHugePage
        //   anyway, since boot.S uses 1GB block descriptors)
        //
        // The actual frame allocation happens in allocate_stack() which
        // computes the proper HHDM virtual addresses for the allocated frames.
        // This function is a no-op on ARM64 - the work happens elsewhere.
        Ok(())
    }

    /// Map stack pages with appropriate permissions, recording each frame in
    /// `frames` once it is mapped.
    #[cfg(not(target_arch = "aarch64"))]
    fn map_stack_pages(&mut self, mapper: &mut OffsetPageTable) -> Result<(), &'static str> {
        let (start, size) = (self.bottom(), self.stack_size);

        let start_page = Page::<Size4KiB>::containing_address(start);
        let end_page = Page::<Size4KiB>::containing_address(start + size as u64 - 1u64);

        log::trace!(
            "map_stack_pages: start_page={:#x}, end_page={:#x}",
            start_page.start_address(),
            end_page.start_address()
        );

        let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE;

        log::trace!("map_stack_pages: About to iterate over page range");
        for page in Page::range_inclusive(start_page, end_page) {
            log::trace!("map_stack_pages: Got page from iterator, about to log address");
            log::trace!("map_stack_pages: Mapping page {:#x}", page.start_address());

            log::trace!("map_stack_pages: About to call allocate_frame()");
            let frame = crate::memory::frame_allocator::allocate_frame().ok_or("out of memory")?;
            log::trace!("map_stack_pages: allocate_frame() returned successfully");

            log::trace!(
                "map_stack_pages: Allocated frame {:#x} for page {:#x}",
                frame.start_address(),
                page.start_address()
            );

            let mapped = unsafe {
                let mut frame_allocator = crate::memory::frame_allocator::GlobalFrameAllocator;
                log::trace!("map_stack_pages: About to call mapper.map_to...");
                mapper.map_to(page, frame, flags, &mut frame_allocator)
            };
            match mapped {
                Ok(flush) => flush.flush(),
                Err(_) => {
                    crate::memory::frame_allocator::deallocate_frame(frame);
                    return Err("failed to map stack page");
                }
            }
            self.frames.push(frame);

            log::trace!(
                "map_stack_pages: Successfully mapped page {:#x}",
                page.start_address()
            );
        }

        Ok(())
    }

    /// x86_64: unmap the stack's page `index` from the page table it was
    /// mapped in, true when that page mapped `frame`. A page that maps another
    /// frame or is unmapped here (a stack dropped under a root that does not
    /// hold its mapping) keeps its frame, since a mapping may still reach it.
    #[cfg(not(target_arch = "aarch64"))]
    fn unmap_stack_page(&self, index: usize, frame: PhysFrame) -> bool {
        let mut mapper = unsafe { crate::memory::paging::get_mapper() };
        let page = Page::<Size4KiB>::containing_address(self.bottom() + index as u64 * 4096);
        if !matches!(mapper.translate_page(page), Ok(mapped) if mapped == frame) {
            return false;
        }
        match mapper.unmap(page) {
            Ok((_, flush)) => {
                flush.flush();
                true
            }
            Err(_) => false,
        }
    }

    /// ARM64 reaches a stack through the direct map, which stays mapped.
    #[cfg(target_arch = "aarch64")]
    fn unmap_stack_page(&self, _index: usize, _frame: PhysFrame) -> bool {
        true
    }
}

impl Drop for GuardedStack {
    /// Return the stack's frames (issue #583). The owner drops a stack once its
    /// thread is done with it.
    fn drop(&mut self) {
        for (index, frame) in core::mem::take(&mut self.frames).into_iter().enumerate() {
            if self.unmap_stack_page(index, frame) {
                crate::memory::frame_allocator::deallocate_frame(frame);
            }
        }
    }
}

/// Global stack registry to track allocated stacks
static mut STACK_REGISTRY: Option<alloc::vec::Vec<GuardedStack>> = None;

/// Initialize the stack allocation system
pub fn init() {
    unsafe {
        STACK_REGISTRY = Some(alloc::vec::Vec::new());
    }
    log::info!("Stack allocation system initialized");
}

/// Allocate a new guarded stack
#[cfg(not(target_arch = "aarch64"))]
pub fn allocate_stack(size: usize) -> Result<GuardedStack, &'static str> {
    log::debug!(
        "allocate_stack: size={:#x}, KERNEL_STACK_ALLOC_START={:#x}",
        size,
        KERNEL_STACK_ALLOC_START
    );
    let mut mapper = unsafe { crate::memory::paging::get_mapper() };
    GuardedStack::new(size, &mut mapper)
}

/// ARM64-specific stack allocation using frame-allocated memory
///
/// On ARM64, the HHDM is mapped using 1GB block descriptors by boot.S.
/// We cannot create new 4KB page mappings within these blocks.
/// Instead, we allocate physical frames and access them via the HHDM.
#[cfg(target_arch = "aarch64")]
pub fn allocate_stack(size: usize) -> Result<GuardedStack, &'static str> {
    use crate::memory::frame_allocator::allocate_contiguous_frames;

    // Get HHDM base for converting physical to virtual addresses
    const HHDM_BASE: u64 = crate::arch_impl::aarch64::constants::HHDM_BASE;

    // Ensure stack size is page-aligned
    if size % 4096 != 0 || size == 0 {
        return Err("Stack size must be page-aligned");
    }

    // Calculate number of pages needed for the stack (guard page is implicit)
    let stack_pages = size / 4096;

    // CRITICAL: No logging in stack allocation path - timer interrupt + logger lock = deadlock
    // This function is called during process creation which may have interrupts enabled

    // One physically contiguous run: a kernel thread runs on [bottom, top)
    // through the direct map, which is exactly the stack's frames only when
    // they are adjacent.
    let mut run: alloc::vec::Vec<Option<PhysFrame>> = alloc::vec::Vec::new();
    run.try_reserve_exact(stack_pages)
        .map_err(|_| "out of memory for stack")?;
    run.resize(stack_pages, None);
    // Room for the stack's frame records, before any frame is taken.
    let mut frames = alloc::vec::Vec::new();
    frames
        .try_reserve_exact(stack_pages)
        .map_err(|_| "out of memory for stack")?;
    let base =
        allocate_contiguous_frames(stack_pages, crate::memory::zone::Want::Any, &mut run).ok_or("out of memory for stack")?;
    let base_phys = base.start_address().as_u64();

    // Layout: [guard page][stack pages...]; the guard page is not allocated.
    let mut stack = GuardedStack {
        allocation_start: VirtAddr::new(HHDM_BASE + base_phys - 4096),
        stack_top: VirtAddr::new(HHDM_BASE + base_phys + size as u64),
        stack_size: size,
        frames,
    };
    for frame in run.into_iter().flatten() {
        // Zero the frame via HHDM
        let virt = HHDM_BASE + frame.start_address().as_u64();
        unsafe {
            core::ptr::write_bytes(virt as *mut u8, 0, 4096);
        }
        stack.frames.push(frame);
    }

    // No logging here - see comment at function start

    Ok(stack)
}

/// Check if a page fault is due to guard page access
#[allow(dead_code)]
pub fn is_guard_page_fault(fault_addr: VirtAddr) -> Option<&'static GuardedStack> {
    unsafe {
        if let Some(ref stacks) = STACK_REGISTRY {
            for stack in stacks {
                if stack.is_guard_page_access(fault_addr) {
                    return Some(stack);
                }
            }
        }
    }
    None
}

// ============================================================================
// Bounds Check Logic - Extracted for Testing
// ============================================================================
//
// The bounds checking logic is critical for preventing:
// 1. Stack allocations that would extend past the kernel stack region
// 2. Integer overflow when computing proposed_end
// 3. Off-by-one errors at the boundary (>= not > to prevent allocation AT boundary)
//
// These helper functions extract the pure logic for unit testing.

/// Check if a proposed kernel stack allocation is valid: it ends inside the
/// kernel stack region, which ends at 0xFFFF_CA00_0000_0000, and its end did
/// not overflow (saturating_add wraparound detection).
///
/// # Arguments
/// * `current_addr` - The current allocation pointer
/// * `size` - The size of the stack allocation
///
/// # Returns
/// * `Ok(proposed_end)` - The end address if allocation would be valid
/// * `Err(&'static str)` - Error message if allocation would be invalid
#[inline]
pub fn check_kernel_stack_bounds(current_addr: u64, size: u64) -> Result<u64, &'static str> {
    const KERNEL_STACK_REGION_END: u64 = 0xFFFF_CA00_0000_0000;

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
// Unit Tests for Stack Allocation Bounds Checking
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    // Test constants - these mirror the actual values from layout.rs
    const TEST_KERNEL_STACK_REGION_START: u64 = 0xFFFF_C900_0000_0000;
    const TEST_KERNEL_STACK_REGION_END: u64 = 0xFFFF_CA00_0000_0000;

    // Standard stack sizes for testing
    const PAGE_SIZE: u64 = 4096;
    const STACK_64K: u64 = 64 * 1024; // 64 KiB stack
    const STACK_WITH_GUARD: u64 = STACK_64K + PAGE_SIZE; // Stack + guard page

    // ========================================================================
    // Kernel Stack Bounds Check Tests
    // ========================================================================

    #[test]
    fn test_kernel_stack_bounds_normal_allocation() {
        let current = TEST_KERNEL_STACK_REGION_START;
        let size = STACK_WITH_GUARD;

        let result = check_kernel_stack_bounds(current, size);
        assert!(result.is_ok(), "Normal kernel allocation should succeed");
    }

    #[test]
    fn test_kernel_stack_bounds_at_boundary_fails() {
        let remaining_space = TEST_KERNEL_STACK_REGION_END - TEST_KERNEL_STACK_REGION_START;
        let current = TEST_KERNEL_STACK_REGION_START;
        let size = remaining_space;

        let result = check_kernel_stack_bounds(current, size);
        assert!(result.is_err(), "Kernel allocation at boundary should fail");
    }
}
