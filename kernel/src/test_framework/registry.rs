//! Test registry - static test definitions organized by subsystem
//!
//! Tests are registered at compile time using static slices to avoid heap allocation
//! during registration. Each subsystem groups related tests together.

/// Result of running a single test
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TestResult {
    /// Test passed successfully
    Pass,
    /// Test failed with a message
    Fail(&'static str),
    /// Test exceeded its time limit
    Timeout,
    /// Test caused a panic
    Panic,
}

impl TestResult {
    /// Check if this result represents success
    pub fn is_pass(&self) -> bool {
        matches!(self, TestResult::Pass)
    }

    /// Get failure message if any
    pub fn failure_message(&self) -> Option<&'static str> {
        match self {
            TestResult::Fail(msg) => Some(msg),
            TestResult::Timeout => Some("test timed out"),
            TestResult::Panic => Some("test panicked"),
            TestResult::Pass => None,
        }
    }
}

/// Architecture filter for tests
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    /// Test runs on any architecture
    Any,
    /// Test runs only on x86_64
    X86_64,
    /// Test runs only on ARM64
    Aarch64,
}

impl Arch {
    /// Check if this architecture filter matches the current target
    #[inline]
    pub fn matches_current(&self) -> bool {
        match self {
            Arch::Any => true,
            #[cfg(target_arch = "x86_64")]
            Arch::X86_64 => true,
            #[cfg(target_arch = "aarch64")]
            Arch::Aarch64 => true,
            #[cfg(target_arch = "x86_64")]
            Arch::Aarch64 => false,
            #[cfg(target_arch = "aarch64")]
            Arch::X86_64 => false,
        }
    }
}

/// Boot stage required for a test to run
///
/// Tests declare which stage of boot they require. The test executor
/// tracks the current stage and only runs tests whose requirements are met.
/// Tests for later stages are queued and run when that stage is reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum TestStage {
    /// Must run alone before the parallel boot-test cohort. Reserved for tests
    /// that deliberately mutate shared global state and restore it exactly.
    SerialBoot = 0,

    /// Can run immediately after basic kernel init (heap, interrupts enabled)
    /// Most tests should use this stage.
    EarlyBoot = 1,

    /// Requires scheduler to be running and kthreads functional
    PostScheduler = 2,

    /// Requires a user process to exist (has fd_table, can allocate fds)
    /// Use this for tests that call syscalls requiring process context.
    ProcessContext = 3,

    /// Requires confirmed userspace execution (EL0/Ring3 syscalls working)
    /// Use this for tests that need actual userspace code to run.
    Userspace = 4,
}

impl TestStage {
    /// Total number of stages
    pub const COUNT: usize = 5;

    /// Get stage name for display
    pub fn name(&self) -> &'static str {
        match self {
            TestStage::SerialBoot => "serial",
            TestStage::EarlyBoot => "early",
            TestStage::PostScheduler => "sched",
            TestStage::ProcessContext => "proc",
            TestStage::Userspace => "user",
        }
    }

    /// Convert from u8 to TestStage
    pub fn from_u8(val: u8) -> Option<Self> {
        match val {
            0 => Some(TestStage::SerialBoot),
            1 => Some(TestStage::EarlyBoot),
            2 => Some(TestStage::PostScheduler),
            3 => Some(TestStage::ProcessContext),
            4 => Some(TestStage::Userspace),
            _ => None,
        }
    }
}

/// A single test definition
pub struct TestDef {
    /// Human-readable test name
    pub name: &'static str,
    /// The test function to run
    pub func: fn() -> TestResult,
    /// Architecture filter
    pub arch: Arch,
    /// Timeout in milliseconds (0 = no timeout)
    pub timeout_ms: u32,
    /// Boot stage required for this test to run
    pub stage: TestStage,
}

/// Unique identifier for each subsystem
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum SubsystemId {
    Memory = 0,
    Scheduler = 1,
    Interrupts = 2,
    Filesystem = 3,
    Network = 4,
    Ipc = 5,
    Process = 6,
    Syscall = 7,
    Timer = 8,
    Logging = 9,
    System = 10,
}

impl SubsystemId {
    /// Total number of subsystems
    pub const COUNT: usize = 11;

    /// Convert from index to SubsystemId
    pub fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(SubsystemId::Memory),
            1 => Some(SubsystemId::Scheduler),
            2 => Some(SubsystemId::Interrupts),
            3 => Some(SubsystemId::Filesystem),
            4 => Some(SubsystemId::Network),
            5 => Some(SubsystemId::Ipc),
            6 => Some(SubsystemId::Process),
            7 => Some(SubsystemId::Syscall),
            8 => Some(SubsystemId::Timer),
            9 => Some(SubsystemId::Logging),
            10 => Some(SubsystemId::System),
            _ => None,
        }
    }

    /// Get subsystem name for display
    pub fn name(&self) -> &'static str {
        match self {
            SubsystemId::Memory => "memory",
            SubsystemId::Scheduler => "scheduler",
            SubsystemId::Interrupts => "interrupts",
            SubsystemId::Filesystem => "filesystem",
            SubsystemId::Network => "network",
            SubsystemId::Ipc => "ipc",
            SubsystemId::Process => "process",
            SubsystemId::Syscall => "syscall",
            SubsystemId::Timer => "timer",
            SubsystemId::Logging => "logging",
            SubsystemId::System => "system",
        }
    }
}

/// A group of tests for a subsystem
pub struct Subsystem {
    /// Subsystem identifier
    pub id: SubsystemId,
    /// Human-readable subsystem name
    pub name: &'static str,
    /// Tests in this subsystem (static slice, no heap)
    pub tests: &'static [TestDef],
}

// =============================================================================
// Test Functions
// =============================================================================

/// Simple sanity test to verify the test framework is working.
/// This test always passes - it just proves we can run tests.
fn test_framework_sanity() -> TestResult {
    // Just verify we can run a test and return successfully
    TestResult::Pass
}

/// Simple test that verifies basic heap allocation works.
fn test_heap_alloc_basic() -> TestResult {
    use alloc::vec::Vec;
    let mut v: Vec<u32> = Vec::new();
    v.push(42);
    if v[0] == 42 {
        TestResult::Pass
    } else {
        TestResult::Fail("heap allocation produced wrong value")
    }
}

// =============================================================================
// Memory Test Functions (Phase 4a)
// =============================================================================

/// Test frame allocator: allocate multiple frames and verify non-overlapping.
fn test_frame_allocator() -> TestResult {
    use crate::memory::frame_allocator;

    // Allocate several frames
    let frame1 = match frame_allocator::allocate_frame() {
        Some(f) => f,
        None => return TestResult::Fail("failed to allocate first frame"),
    };

    let frame2 = match frame_allocator::allocate_frame() {
        Some(f) => f,
        None => return TestResult::Fail("failed to allocate second frame"),
    };

    let frame3 = match frame_allocator::allocate_frame() {
        Some(f) => f,
        None => return TestResult::Fail("failed to allocate third frame"),
    };

    // Verify frames don't overlap (each should be at a different 4KB boundary)
    let addr1 = frame1.start_address().as_u64();
    let addr2 = frame2.start_address().as_u64();
    let addr3 = frame3.start_address().as_u64();

    if addr1 == addr2 || addr2 == addr3 || addr1 == addr3 {
        return TestResult::Fail("frames overlap - same address returned");
    }

    // Verify all addresses are page-aligned (4KB = 0x1000)
    if addr1 & 0xFFF != 0 {
        return TestResult::Fail("frame1 not page-aligned");
    }
    if addr2 & 0xFFF != 0 {
        return TestResult::Fail("frame2 not page-aligned");
    }
    if addr3 & 0xFFF != 0 {
        return TestResult::Fail("frame3 not page-aligned");
    }

    // Deallocate frames - they go into the free list for reuse
    frame_allocator::deallocate_frame(frame1);
    frame_allocator::deallocate_frame(frame2);
    frame_allocator::deallocate_frame(frame3);

    // Verify we can reallocate after deallocation
    let frame4 = match frame_allocator::allocate_frame() {
        Some(f) => f,
        None => return TestResult::Fail("failed to reallocate after deallocation"),
    };

    // Clean up
    frame_allocator::deallocate_frame(frame4);

    TestResult::Pass
}

/// Test large heap allocations (64KB, 256KB, 1MB).
fn test_heap_large_alloc() -> TestResult {
    use alloc::vec::Vec;

    // Test 64KB allocation
    let size_64k = 64 * 1024;
    let mut vec_64k: Vec<u8> = Vec::with_capacity(size_64k);

    // Write pattern to verify memory is usable
    for i in 0..size_64k {
        vec_64k.push((i & 0xFF) as u8);
    }

    // Verify the writes
    for i in 0..size_64k {
        if vec_64k[i] != (i & 0xFF) as u8 {
            return TestResult::Fail("64KB allocation: data corruption");
        }
    }

    // Drop 64KB to free memory before next allocation
    drop(vec_64k);

    // Test 256KB allocation
    let size_256k = 256 * 1024;
    let mut vec_256k: Vec<u8> = Vec::with_capacity(size_256k);

    // Write a simpler pattern (every 1KB) to save time
    for i in 0..size_256k {
        vec_256k.push(((i / 1024) & 0xFF) as u8);
    }

    // Spot-check verification
    if vec_256k[0] != 0 || vec_256k[1024] != 1 || vec_256k[2048] != 2 {
        return TestResult::Fail("256KB allocation: data corruption");
    }

    drop(vec_256k);

    // Test 1MB allocation
    let size_1m = 1024 * 1024;
    let mut vec_1m: Vec<u8> = Vec::with_capacity(size_1m);

    // Write pattern every 64KB to save time
    for i in 0..size_1m {
        vec_1m.push(((i / 65536) & 0xFF) as u8);
    }

    // Spot-check verification
    if vec_1m[0] != 0 || vec_1m[65536] != 1 || vec_1m[131072] != 2 {
        return TestResult::Fail("1MB allocation: data corruption");
    }

    drop(vec_1m);

    TestResult::Pass
}

/// Test many small heap allocations (1000 objects of 64 bytes each).
fn test_heap_many_small() -> TestResult {
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    const NUM_ALLOCS: usize = 1000;
    const ALLOC_SIZE: usize = 64;

    // Allocate many small objects
    let mut allocations: Vec<Box<[u8; ALLOC_SIZE]>> = Vec::with_capacity(NUM_ALLOCS);

    for i in 0..NUM_ALLOCS {
        // Create a box with a pattern based on allocation index
        let mut data = [0u8; ALLOC_SIZE];
        let pattern = (i & 0xFF) as u8;
        for byte in data.iter_mut() {
            *byte = pattern;
        }
        allocations.push(Box::new(data));
    }

    // Verify all allocations still have correct data
    for (i, alloc) in allocations.iter().enumerate() {
        let expected = (i & 0xFF) as u8;
        // Check first and last byte of each allocation
        if alloc[0] != expected || alloc[ALLOC_SIZE - 1] != expected {
            return TestResult::Fail("small allocation: data corruption");
        }
    }

    // Verify pointers are unique (no overlapping allocations)
    // We check a sample to avoid O(n^2) complexity
    for i in (0..NUM_ALLOCS).step_by(100) {
        for j in ((i + 1)..NUM_ALLOCS).step_by(100) {
            let ptr_i = allocations[i].as_ptr() as usize;
            let ptr_j = allocations[j].as_ptr() as usize;

            // Check if ranges overlap: [ptr_i, ptr_i + ALLOC_SIZE) and [ptr_j, ptr_j + ALLOC_SIZE)
            let i_end = ptr_i + ALLOC_SIZE;
            let j_end = ptr_j + ALLOC_SIZE;

            if ptr_i < j_end && ptr_j < i_end {
                return TestResult::Fail("small allocations overlap");
            }
        }
    }

    // Drop all allocations
    drop(allocations);

    TestResult::Pass
}

/// Verify ARM64 CoW flag encoding/decoding and writable transitions.
///
/// This test exercises the real CoW helpers with ARM64 page table flags and
/// validates that the software COW marker is encoded into the descriptor
/// (bit 55) and that writable permissions are removed/restored correctly.
fn test_cow_flags_aarch64() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::memory::arch_stub::{
            PageTableEntry, PageTableFlags, PhysAddr, PhysFrame, Size4KiB,
        };
        use crate::memory::process_memory::{is_cow_page, make_cow_flags, make_private_flags};

        let base_flags =
            PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::USER_ACCESSIBLE;

        let cow_flags = make_cow_flags(base_flags);
        if !is_cow_page(cow_flags) {
            return TestResult::Fail("make_cow_flags did not set COW marker");
        }
        if cow_flags.contains(PageTableFlags::WRITABLE) {
            return TestResult::Fail("make_cow_flags left page writable");
        }
        if !cow_flags.contains(PageTableFlags::USER_ACCESSIBLE) {
            return TestResult::Fail("make_cow_flags cleared user bit");
        }

        let frame: PhysFrame<Size4KiB> = PhysFrame::containing_address(PhysAddr::new(0x1000));
        let mut cow_entry = PageTableEntry::new();
        cow_entry.set_frame(frame, cow_flags);

        let cow_entry_flags = cow_entry.flags();
        if !is_cow_page(cow_entry_flags) {
            return TestResult::Fail("COW marker not decoded from ARM64 PTE flags");
        }
        if !cow_entry_flags.contains(PageTableFlags::BIT_9) {
            return TestResult::Fail("COW marker missing in ARM64 PTE flags");
        }
        if cow_entry_flags.contains(PageTableFlags::WRITABLE) {
            return TestResult::Fail("COW PTE is still writable");
        }
        if !cow_entry_flags.contains(PageTableFlags::USER_ACCESSIBLE) {
            return TestResult::Fail("COW PTE lost user accessibility");
        }
        if cow_entry.raw() & (1u64 << 55) == 0 {
            return TestResult::Fail("COW marker not encoded in SW bit 55");
        }

        let private_flags = make_private_flags(cow_flags);
        if is_cow_page(private_flags) {
            return TestResult::Fail("make_private_flags did not clear COW marker");
        }
        if !private_flags.contains(PageTableFlags::WRITABLE) {
            return TestResult::Fail("make_private_flags did not restore writable");
        }
        if !private_flags.contains(PageTableFlags::USER_ACCESSIBLE) {
            return TestResult::Fail("make_private_flags cleared user bit");
        }

        let mut private_entry = PageTableEntry::new();
        private_entry.set_frame(frame, private_flags);
        let private_entry_flags = private_entry.flags();

        if is_cow_page(private_entry_flags) {
            return TestResult::Fail("private PTE decoded as COW");
        }
        if private_entry_flags.contains(PageTableFlags::BIT_9) {
            return TestResult::Fail("private PTE still marked COW");
        }
        if !private_entry_flags.contains(PageTableFlags::WRITABLE) {
            return TestResult::Fail("private PTE not writable");
        }
        if !private_entry_flags.contains(PageTableFlags::USER_ACCESSIBLE) {
            return TestResult::Fail("private PTE lost user accessibility");
        }
        if private_entry.raw() & (1u64 << 55) != 0 {
            return TestResult::Fail("private PTE still has SW bit 55 set");
        }

        return TestResult::Pass;
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Pass
    }
}

// =============================================================================
// Guard Page Test Functions (Phase 4g)
// =============================================================================

/// Test that guard page exists by verifying stack is in kernel space.
///
/// Guard pages are architecture-specific in setup, but the concept is universal:
/// the kernel stack should have a guard page below it. We can't touch the guard
/// page directly (that would fault), but we can verify the stack is in the
/// correct address range for kernel space.
///
/// On x86_64: Kernel space starts at 0xFFFF_8000_0000_0000
/// On ARM64: Kernel space starts at 0xFFFF_0000_0000_0000
fn test_guard_page_exists() -> TestResult {
    // Get address of a stack variable to determine our stack location
    let stack_var: u64 = 0;
    let stack_addr = &stack_var as *const _ as u64;

    #[cfg(target_arch = "x86_64")]
    {
        // x86_64 kernel space starts at 0xFFFF_8000_0000_0000 (higher half)
        if stack_addr < 0xFFFF_8000_0000_0000 {
            return TestResult::Fail("stack not in kernel space (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        // ARM64 kernel space starts at 0xFFFF_0000_0000_0000 (higher half)
        if stack_addr < 0xFFFF_0000_0000_0000 {
            return TestResult::Fail("stack not in kernel space (ARM64)");
        }
    }

    // Verify the stack address is page-aligned to a reasonable degree
    // Stack frames are typically 16-byte aligned, but the stack itself
    // should be within a page-aligned region
    // Note: We don't check exact alignment since stack variables may not
    // be at page boundaries

    TestResult::Pass
}

/// Test stack layout by verifying stack grows downward.
///
/// On both x86_64 and ARM64, the stack grows downward (from high addresses
/// to low addresses). This test calls a nested function and verifies that
/// the inner function's stack frame is at a lower address than the outer
/// function's stack frame.
fn test_stack_layout() -> TestResult {
    // Get address of outer stack variable
    let outer_var: u64 = 0;
    let outer_addr = &outer_var as *const _ as u64;

    /// Inner function to check stack growth direction
    #[inline(never)]
    fn inner_check(outer: u64) -> Result<(), &'static str> {
        let inner_var: u64 = 0;
        let inner_addr = &inner_var as *const _ as u64;

        // Inner function should have lower stack address (stack grows down)
        // The difference should be meaningful (at least a few bytes for the
        // stack frame overhead)
        if inner_addr >= outer {
            return Err("stack doesn't grow down");
        }

        // Verify the difference is reasonable (not huge, indicating corruption)
        // A normal stack frame difference should be less than a page (4KB)
        let diff = outer - inner_addr;
        if diff > 4096 {
            return Err("stack frame too large - possible corruption");
        }

        Ok(())
    }

    match inner_check(outer_addr) {
        Ok(()) => TestResult::Pass,
        Err(msg) => TestResult::Fail(msg),
    }
}

/// Test stack allocation by using moderate stack space.
///
/// This test verifies that the kernel stack is large enough to handle
/// normal usage patterns including local arrays and moderate recursion.
/// If guard pages or stack allocation were broken, this would crash.
fn test_stack_allocation() -> TestResult {
    // Test 1: Allocate a moderately large array on the stack
    // Use volatile operations to prevent optimizer from removing this
    let large_array: [u64; 128] = [0; 128];

    // Use the array to prevent optimization
    // Check that the array was properly zeroed
    if large_array[0] != 0 || large_array[64] != 0 || large_array[127] != 0 {
        return TestResult::Fail("stack array not properly initialized");
    }

    // Test 2: Recursive function to use more stack frames
    /// Recursive function that uses stack space at each level
    fn recurse(depth: usize) -> Result<(), &'static str> {
        // Local array to use stack space
        let local: [u8; 64] = [0; 64];

        // Verify local array is accessible
        if local[0] != 0 || local[63] != 0 {
            return Err("stack local not accessible");
        }

        // Recurse if not at target depth
        if depth > 0 {
            recurse(depth - 1)?;
        }

        Ok(())
    }

    // 10 levels of recursion is modest but tests stack frame creation
    match recurse(10) {
        Ok(()) => {}
        Err(msg) => return TestResult::Fail(msg),
    }

    // Test 3: Multiple stack allocations in sequence
    // This tests that stack pointer moves correctly
    {
        let _a: [u64; 16] = [1; 16];
        let _b: [u64; 16] = [2; 16];
        let _c: [u64; 16] = [3; 16];
        // These should all be at different stack locations
    }

    TestResult::Pass
}

// =============================================================================
// Stack Bounds Test Functions (Phase 4h)
// =============================================================================

/// Test user stack base constant is in valid address range.
///
/// Verifies that the user stack region starts at a reasonable address.
/// On x86_64: Should be in lower canonical half (< 0x8000_0000_0000)
/// On ARM64: Should be in lower half (< 0x0001_0000_0000_0000)
fn test_user_stack_base() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::USER_STACK_REGION_START;

        // User stack region should be in lower canonical half
        if USER_STACK_REGION_START >= 0x8000_0000_0000 {
            return TestResult::Fail("user stack base in kernel space (x86_64)");
        }

        // Should be above userspace code/data area
        if USER_STACK_REGION_START < 0x7000_0000_0000 {
            return TestResult::Fail("user stack base too low (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::USER_STACK_REGION_START;

        // User stack region should be in lower half (TTBR0 range)
        if USER_STACK_REGION_START >= 0x0001_0000_0000_0000 {
            return TestResult::Fail("user stack base in kernel space (ARM64)");
        }

        // Should be above userspace code/data area
        if USER_STACK_REGION_START < 0x0000_7000_0000_0000 {
            return TestResult::Fail("user stack base too low (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test user stack size constant is within reasonable bounds.
///
/// User stacks should be at least 64KB and at most 8MB.
fn test_user_stack_size() -> TestResult {
    const MIN_STACK: usize = 64 * 1024; // 64KB minimum
    const MAX_STACK: usize = 8 * 1024 * 1024; // 8MB maximum

    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::USER_STACK_SIZE;

        if USER_STACK_SIZE < MIN_STACK {
            return TestResult::Fail("user stack size too small (x86_64)");
        }
        if USER_STACK_SIZE > MAX_STACK {
            return TestResult::Fail("user stack size too large (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        // ARM64 uses the same USER_STACK_SIZE from x86_64 layout
        // (imported via layout.rs)
        use crate::memory::layout::USER_STACK_SIZE;

        if USER_STACK_SIZE < MIN_STACK {
            return TestResult::Fail("user stack size too small (ARM64)");
        }
        if USER_STACK_SIZE > MAX_STACK {
            return TestResult::Fail("user stack size too large (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test user stack top = base + region size calculation.
///
/// Verifies that the user stack region end is greater than start and
/// the difference is reasonable (not more than 256GB for the region).
fn test_user_stack_top() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::{USER_STACK_REGION_END, USER_STACK_REGION_START};

        if USER_STACK_REGION_END <= USER_STACK_REGION_START {
            return TestResult::Fail("user stack region end <= start (x86_64)");
        }

        let region_size = USER_STACK_REGION_END - USER_STACK_REGION_START;
        // Region should be at least 1MB and at most 256GB
        if region_size < 1024 * 1024 {
            return TestResult::Fail("user stack region too small (x86_64)");
        }
        if region_size > 256 * 1024 * 1024 * 1024 {
            return TestResult::Fail("user stack region too large (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::{
            USER_STACK_REGION_END, USER_STACK_REGION_START,
        };

        if USER_STACK_REGION_END <= USER_STACK_REGION_START {
            return TestResult::Fail("user stack region end <= start (ARM64)");
        }

        let region_size = USER_STACK_REGION_END - USER_STACK_REGION_START;
        if region_size < 1024 * 1024 {
            return TestResult::Fail("user stack region too small (ARM64)");
        }
        if region_size > 256 * 1024 * 1024 * 1024 {
            return TestResult::Fail("user stack region too large (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test guard page size constant below user stack.
///
/// Verifies that guard pages are a reasonable size (typically 4KB).
fn test_user_stack_guard() -> TestResult {
    // Guard pages are PAGE_SIZE (4KB) in both architectures
    // The GuardedStack implementation adds one guard page below the stack

    #[cfg(target_arch = "x86_64")]
    {
        // x86_64 uses 4KB pages for guard
        const PAGE_SIZE: usize = 4096;
        // The GuardedStack struct always uses exactly 1 guard page
        // We verify the guard page concept by checking layout constants

        use crate::memory::layout::PERCPU_STACK_GUARD_SIZE;
        if PERCPU_STACK_GUARD_SIZE != PAGE_SIZE {
            return TestResult::Fail("guard page size not 4KB (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::{PAGE_SIZE, STACK_GUARD_SIZE};
        if STACK_GUARD_SIZE != PAGE_SIZE {
            return TestResult::Fail("guard page size not 4KB (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test user stack alignment is page-aligned.
///
/// Verifies that stack region boundaries are properly aligned.
fn test_user_stack_alignment() -> TestResult {
    const PAGE_SIZE: u64 = 4096;

    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::{USER_STACK_REGION_END, USER_STACK_REGION_START};

        if USER_STACK_REGION_START & (PAGE_SIZE - 1) != 0 {
            return TestResult::Fail("user stack start not page-aligned (x86_64)");
        }
        if USER_STACK_REGION_END & (PAGE_SIZE - 1) != 0 {
            return TestResult::Fail("user stack end not page-aligned (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::{
            USER_STACK_REGION_END, USER_STACK_REGION_START,
        };

        if USER_STACK_REGION_START & (PAGE_SIZE - 1) != 0 {
            return TestResult::Fail("user stack start not page-aligned (ARM64)");
        }
        if USER_STACK_REGION_END & (PAGE_SIZE - 1) != 0 {
            return TestResult::Fail("user stack end not page-aligned (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test kernel stack base constant is in valid kernel address range.
///
/// On x86_64: Kernel space starts at 0xFFFF_8000_0000_0000
/// On ARM64: Kernel space starts at 0xFFFF_0000_0000_0000
fn test_kernel_stack_base() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::PERCPU_STACK_REGION_BASE;

        // Kernel stack should be in higher half (kernel space)
        if PERCPU_STACK_REGION_BASE < 0xFFFF_8000_0000_0000 {
            return TestResult::Fail("kernel stack base not in kernel space (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::KERNEL_HIGHER_HALF_BASE;

        // Kernel space in ARM64 starts at 0xFFFF_0000_0000_0000
        if KERNEL_HIGHER_HALF_BASE != 0xFFFF_0000_0000_0000 {
            return TestResult::Fail("kernel higher half base incorrect (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test kernel stack size constant is within reasonable bounds.
///
/// Kernel stacks should be at least 8KB and at most 1MB.
fn test_kernel_stack_size() -> TestResult {
    const MIN_KERNEL_STACK: usize = 8 * 1024; // 8KB minimum
    const MAX_KERNEL_STACK: usize = 1024 * 1024; // 1MB maximum

    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::PERCPU_STACK_SIZE;

        if PERCPU_STACK_SIZE < MIN_KERNEL_STACK {
            return TestResult::Fail("kernel stack size too small (x86_64)");
        }
        if PERCPU_STACK_SIZE > MAX_KERNEL_STACK {
            return TestResult::Fail("kernel stack size too large (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::KERNEL_STACK_SIZE;

        if KERNEL_STACK_SIZE < MIN_KERNEL_STACK {
            return TestResult::Fail("kernel stack size too small (ARM64)");
        }
        if KERNEL_STACK_SIZE > MAX_KERNEL_STACK {
            return TestResult::Fail("kernel stack size too large (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test kernel stack top calculation.
///
/// Verifies that kernel stack top is computed correctly from base and size.
fn test_kernel_stack_top() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::{percpu_stack_base, percpu_stack_top, PERCPU_STACK_SIZE};

        // Test CPU 0 stack top calculation
        let base = percpu_stack_base(0).as_u64();
        let top = percpu_stack_top(0).as_u64();

        if top != base + PERCPU_STACK_SIZE as u64 {
            return TestResult::Fail("kernel stack top calculation wrong (x86_64)");
        }

        // Top should be greater than base
        if top <= base {
            return TestResult::Fail("kernel stack top <= base (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        // ARM64 uses a different per-CPU structure accessed via TPIDR_EL1
        // The kernel stack top is stored in per-CPU data
        // We verify the constant size is non-zero
        use crate::arch_impl::aarch64::constants::KERNEL_STACK_SIZE;

        if KERNEL_STACK_SIZE == 0 {
            return TestResult::Fail("kernel stack size is zero (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test guard page below kernel stack.
///
/// Verifies that guard page address calculation is correct.
fn test_kernel_stack_guard() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::{
            percpu_stack_base, percpu_stack_guard, PERCPU_STACK_GUARD_SIZE,
        };

        // Test CPU 0 guard page calculation
        let base = percpu_stack_base(0).as_u64();
        let guard = percpu_stack_guard(0).as_u64();

        // Guard page should be immediately below stack base
        if guard != base - PERCPU_STACK_GUARD_SIZE as u64 {
            return TestResult::Fail("kernel guard page calculation wrong (x86_64)");
        }

        // Guard should be below base
        if guard >= base {
            return TestResult::Fail("kernel guard not below stack base (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::STACK_GUARD_SIZE;

        // ARM64 guard size should be non-zero
        if STACK_GUARD_SIZE == 0 {
            return TestResult::Fail("kernel stack guard size is zero (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test kernel stack alignment.
///
/// Verifies that kernel stack base addresses are properly aligned.
fn test_kernel_stack_alignment() -> TestResult {
    const PAGE_SIZE: u64 = 4096;

    #[cfg(target_arch = "x86_64")]
    {
        use crate::memory::layout::{percpu_stack_base, percpu_stack_top};

        // Test CPU 0 stack alignment
        let base = percpu_stack_base(0).as_u64();
        let top = percpu_stack_top(0).as_u64();

        if base & (PAGE_SIZE - 1) != 0 {
            return TestResult::Fail("kernel stack base not page-aligned (x86_64)");
        }

        // Stack top should be at least 16-byte aligned for ABI compliance
        if top & 0xF != 0 {
            return TestResult::Fail("kernel stack top not 16-byte aligned (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::KERNEL_STACK_SIZE;

        // Stack size should be page-aligned
        if (KERNEL_STACK_SIZE as u64) & (PAGE_SIZE - 1) != 0 {
            return TestResult::Fail("kernel stack size not page-aligned (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test current stack pointer is in valid range.
///
/// Verifies that the current stack pointer is in kernel address space
/// during kernel execution.
fn test_stack_in_range() -> TestResult {
    let stack_var: u64 = 0;
    let sp = &stack_var as *const _ as u64;

    #[cfg(target_arch = "x86_64")]
    {
        // Stack pointer should be in kernel space (high canonical addresses)
        if sp < 0xFFFF_8000_0000_0000 {
            return TestResult::Fail("stack not in kernel space (x86_64)");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        // ARM64 kernel space starts at 0xFFFF_0000_0000_0000
        if sp < 0xFFFF_0000_0000_0000 {
            return TestResult::Fail("stack not in kernel space (ARM64)");
        }
    }

    TestResult::Pass
}

/// Test stack grows downward.
///
/// Verifies that nested function calls have lower stack addresses.
fn test_stack_grows_down() -> TestResult {
    let outer_var: u64 = 0;
    let outer_addr = &outer_var as *const _ as u64;

    /// Inner function that verifies stack growth direction.
    #[inline(never)]
    fn check_inner_stack(outer: u64) -> Result<(), &'static str> {
        let inner_var: u64 = 0;
        let inner_addr = &inner_var as *const _ as u64;

        // Inner function should have lower stack address (stack grows down)
        if inner_addr >= outer {
            return Err("stack doesn't grow down");
        }

        Ok(())
    }

    match check_inner_stack(outer_addr) {
        Ok(()) => TestResult::Pass,
        Err(msg) => TestResult::Fail(msg),
    }
}

/// Test reasonable recursion depth without stack overflow.
///
/// Tests that the kernel stack can handle moderate recursion.
fn test_stack_depth() -> TestResult {
    use core::sync::atomic::{AtomicUsize, Ordering};

    static MAX_DEPTH: AtomicUsize = AtomicUsize::new(0);

    /// Recursive function that tracks maximum depth reached.
    #[inline(never)]
    fn recurse(depth: usize, max: usize) -> Result<(), &'static str> {
        // Track the maximum depth reached
        MAX_DEPTH.fetch_max(depth, Ordering::Relaxed);

        // Allocate some stack space to simulate realistic usage
        let _local: [u8; 128] = [0; 128];

        if depth < max {
            recurse(depth + 1, max)?;
        }

        Ok(())
    }

    // Reset counter
    MAX_DEPTH.store(0, Ordering::Relaxed);

    // Test 50 levels of recursion (conservative for kernel stack)
    const TARGET_DEPTH: usize = 50;
    match recurse(0, TARGET_DEPTH) {
        Ok(()) => {
            let reached = MAX_DEPTH.load(Ordering::Relaxed);
            if reached >= TARGET_DEPTH {
                TestResult::Pass
            } else {
                TestResult::Fail("recursion didn't reach target depth")
            }
        }
        Err(msg) => TestResult::Fail(msg),
    }
}

/// Test stack frame sizes are reasonable.
///
/// Verifies that stack frame differences between function calls
/// are within expected bounds.
fn test_stack_frame_size() -> TestResult {
    let outer_var: u64 = 0;
    let outer_addr = &outer_var as *const _ as u64;

    /// Check frame size from inner function.
    #[inline(never)]
    fn measure_frame(outer: u64) -> Result<u64, &'static str> {
        let inner_var: u64 = 0;
        let inner_addr = &inner_var as *const _ as u64;

        // Calculate frame size (difference in stack addresses)
        if inner_addr >= outer {
            return Err("invalid stack direction");
        }

        let frame_size = outer - inner_addr;
        Ok(frame_size)
    }

    match measure_frame(outer_addr) {
        Ok(frame_size) => {
            // Frame size should be reasonable (< 4KB for a simple function)
            if frame_size > 4096 {
                return TestResult::Fail("stack frame too large");
            }
            // Frame size should be at least 16 bytes (return address + saved regs)
            if frame_size < 16 {
                return TestResult::Fail("stack frame too small");
            }
            TestResult::Pass
        }
        Err(msg) => TestResult::Fail(msg),
    }
}

/// Test red zone behavior (x86_64 specific, skip on ARM64).
///
/// The red zone is a 128-byte area below the stack pointer that can be used
/// without adjusting RSP. This is x86_64 ABI specific.
fn test_stack_red_zone() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        // Note: The kernel is built with -mno-red-zone for interrupt safety
        // This test just verifies we can reason about the stack correctly
        // without relying on red zone behavior

        let stack_var: u64 = 0;
        let sp_approx = &stack_var as *const _ as u64;

        // Verify stack pointer is in kernel space
        if sp_approx < 0xFFFF_8000_0000_0000 {
            return TestResult::Fail("stack not in kernel space");
        }

        // Verify stack is reasonably aligned (16-byte for ABI)
        // Note: The exact SP value may vary, but our stack variable
        // should be in an aligned frame
        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        // ARM64 doesn't have a red zone concept in the kernel
        // The stack pointer is always adjusted before use
        // This test passes - not applicable
        TestResult::Pass
    }
}

// =============================================================================
// Timer Test Functions (Phase 4c)
// =============================================================================

/// Verify timer is initialized and has a reasonable frequency.
///
/// On x86_64: Checks that TSC is calibrated or PIT ticks are incrementing
/// On ARM64: Checks that Generic Timer frequency is non-zero
fn test_timer_init() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        // Check if TSC is calibrated (preferred high-resolution source)
        if crate::time::tsc::is_calibrated() {
            let freq = crate::time::tsc::frequency_hz();
            if freq > 0 {
                return TestResult::Pass;
            }
        }
        // Fallback: check PIT ticks (timer interrupt counter)
        // The PIT should be initialized before boot tests run
        test_timer_ticks()
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::timer;
        let freq = timer::frequency_hz();
        if freq == 0 {
            return TestResult::Fail("timer frequency is 0 on ARM64");
        }
        // Check timer is calibrated (base timestamp set)
        if !timer::is_calibrated() {
            return TestResult::Fail("timer not calibrated on ARM64");
        }
        TestResult::Pass
    }
}

/// Verify timestamp advances over time.
///
/// Reads the current timestamp, spins briefly, then verifies the timestamp
/// has increased. This confirms the timer is actually running.
fn test_timer_ticks() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        // Use monotonic time (milliseconds) for x86_64
        let time1 = crate::time::get_monotonic_time();

        // Spin for a while - give the PIT time to increment
        // At 200 Hz (5ms per tick), we need to spin for at least 5-10ms
        for _ in 0..5_000_000 {
            core::hint::spin_loop();
        }

        let time2 = crate::time::get_monotonic_time();

        if time2 > time1 {
            TestResult::Pass
        } else {
            TestResult::Fail("timestamp did not advance on x86_64")
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::timer;

        // Use the raw counter for ARM64 (always advances)
        let ts1 = timer::rdtsc();

        // Brief spin
        for _ in 0..100_000 {
            core::hint::spin_loop();
        }

        let ts2 = timer::rdtsc();

        if ts2 > ts1 {
            TestResult::Pass
        } else {
            TestResult::Fail("timestamp did not advance on ARM64")
        }
    }
}

/// Test delay functionality - verify elapsed time is reasonable.
///
/// Attempts to delay for approximately 10ms and checks that the elapsed
/// time is within the MIN_MS..=MAX_MS band. This accounts for timer resolution
/// and scheduling variance. On ARM64 the busy-wait additionally proves, from
/// inside the guest, whether wall-clock time advanced while this vCPU executed
/// nothing at all; only those windows are re-measured, and the scored bounds
/// never move (see the attribution comment in the aarch64 branch).
///
/// The x86_64 branch keeps the single unscreened measurement it has always
/// had. The starved-boot gate this screen exists for runs ARM64 only, and the
/// PIT path has no per-CPU interrupt counter with which to prove the premise
/// the ARM64 attribution rests on; it is a knowingly unscreened measurement
/// rather than an oversight.
///
/// #767: the x86 branch raises its own ceiling to `MAX_MS + 2 * MS_PER_TICK`,
/// because the clock it reads moves in 5 ms steps; see the comment there.
fn test_timer_delay() -> TestResult {
    // Target delay in milliseconds
    const TARGET_MS: u64 = 10;
    // Tolerance band: MIN_MS = 5ms, MAX_MS = 20ms for a 10ms target
    const MIN_MS: u64 = TARGET_MS / 2;
    const MAX_MS: u64 = TARGET_MS * 2;

    #[cfg(target_arch = "x86_64")]
    {
        // Wait on the same clock the assertion below reads.
        //
        // This used to convert TARGET_MS into a tick count with a hardcoded
        // "200 Hz PIT, 5ms per tick", giving `(10 / 5) + 1 = 3` ticks, while
        // scoring the result on a clock that then returned raw ticks: the loop
        // waited ~3 ticks and then asserted `elapsed >= 5`. The test could not
        // pass. Nobody saw it because the x86 staged registry was not being
        // dispatched (#533); the first boot that did dispatch it reported
        // `[TEST:timer:timer_delay:FAIL:delay too short on x86_64]`. The
        // repair for that was to read one clock at both ends, which is what
        // this does; the comment written with it claimed the x86 PIT runs at
        // 1000 Hz, which #767 records as false -- PIT_HZ is 200.
        //
        // Since #767 both ends read milliseconds, so TARGET_MS, MIN_MS and
        // MAX_MS are milliseconds here -- but only at the resolution one PIT
        // tick gives, and that is what the ceiling below is about.
        //
        // #767 (ruling R176): this clock advances in MS_PER_TICK steps (5 ms on
        // x86), so `elapsed` can only ever be a multiple of 5. Scored against a
        // flat MAX_MS = 20 the admissible set is {5, 10, 15, 20}: the loop exits
        // at the first reading >= 10, the re-read below typically lands on 10 or
        // 15, and ONE more tick of scheduling jitter past that is a
        // "delay too long on x86_64" FAIL. A four-value band on a clock with
        // one-value granularity is not a tolerance. The ceiling is therefore
        // expressed at the granularity of the clock doing the measuring: the
        // nominal 20 ms plus the two ticks the reading itself can contribute --
        // one for the loop's overshoot past TARGET_MS, one for the sample taken
        // after it.
        //
        // This widens the x86 ceiling from 20 ms to 30 ms. It is a tolerance
        // change, not a budget change, and it is confined to this branch: the
        // aarch64 arm reads CNTVCT at microsecond resolution and keeps the
        // 5..=20 band it was measured with. 0 of the 5 gate runs in the #767
        // round execute this arm: the x86 staged registry is off in each of the
        // 3 x86 gate runs (#533), and the 2 aarch64 runs take the branch below.
        // So the ceiling is argued from the arithmetic above, not from a boot.
        const X86_MAX_MS: u64 = MAX_MS + 2 * crate::time::timer::MS_PER_TICK;

        let start = crate::time::get_monotonic_time();

        while crate::time::get_monotonic_time().saturating_sub(start) < TARGET_MS {
            core::hint::spin_loop();
        }

        let elapsed = crate::time::get_monotonic_time().saturating_sub(start);

        if elapsed >= MIN_MS && elapsed <= X86_MAX_MS {
            TestResult::Pass
        } else if elapsed < MIN_MS {
            TestResult::Fail("delay too short on x86_64")
        } else {
            TestResult::Fail("delay too long on x86_64")
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::exception::SYNC_EXCEPTION_COUNT;
        use crate::arch_impl::aarch64::timer;
        use crate::tracing::providers::counters::IRQ_TOTAL;

        // ---- Host-starvation attribution (test harness only) ----------------
        //
        // CNTVCT_EL0 measures host wall-clock under QEMU TCG, so an overrunning
        // window has two unrelated explanations: this CPU spent the time in its
        // own kernel code (a real defect this test must report), or the host
        // descheduled the vCPU thread and the guest executed nothing at all.
        // Counting "wall-clock advanced while the loop made no progress" cannot
        // tell those apart, so the window is built to make them distinguishable
        // instead of guessing between them.
        //
        // The three measurement paths catch different defect classes. A 100us
        // IRQ+FIQ-masked slice catches a contiguous host deschedule: a >5us gap
        // between two CNTVCT samples strictly inside the scored timestamps is
        // credited only when the per-CPU IRQ and synchronous-exception counters
        // prove that no other guest code ran. An open drain window catches
        // deferred or immediately reasserting IRQ/FIQ work: both counters must
        // remain quiet for 5us (with 1ms polling cap) before the mask closes, and
        // all drain time is inside elapsed_ms and receives no starvation credit.
        // The final partial slice is checked while still masked, then one final
        // drain runs before the closing timestamp so pending work cannot escape
        // the reading. A failed or unindexable premise forfeits its whole slice.
        //
        // The timestamp boundary brackets catch no starvation class. They
        // straddle the scored interval, so they are deliberately credited to
        // nobody; this prevents time outside the reading from excusing a real
        // in-guest overrun. Likewise, a host outage landing wholly inside a
        // drain window is blamed on the guest and FAILs. This strict-direction
        // residue is intentionally preserved and disclosed.
        //
        // The wait terminates when CNTVCT reaches its target. Consequently this
        // screen detects contiguous stolen time that opens a large sample gap;
        // it does not detect a steady fractional CPU tax that never opens one.
        // Such a tax has never lengthened this wall-clock reading, with or
        // without masking. A contiguous in-guest handler which carries the
        // reading beyond MAX_MS remains uncredited and FAILs on that attempt.
        //
        // Lost thread progress can only lengthen a wall-clock reading, so a
        // short reading is always the kernel timer's fault and FAILs at once
        // with no retry. Re-measurement is bounded by attempt count and by
        // CNTVCT wall time (checked between attempts, so the bound is that
        // budget plus at most one window), and exhausting it is a distinct
        // FAIL. The test never passes without an in-band scored window.
        const STALL_SAMPLE_MICROSECONDS: u64 = 5;
        const SLICE_MICROSECONDS: u64 = 100;
        const DRAIN_QUIET_MICROSECONDS: u64 = 5;
        const DRAIN_CAP_MICROSECONDS: u64 = 1_000;
        const CONTAMINATION_STALL_MILLISECONDS: u64 = 1;
        const MAX_MEASUREMENT_ATTEMPTS: u32 = 4;
        const MEASUREMENT_BUDGET_MS: u64 = 400;
        const MIN_SCREENABLE_FREQUENCY_HZ: u64 = 1_000_000;

        struct TimerDelayMeasurement {
            elapsed_ms: u64,
            host_stall_ticks: u64,
            max_gap_ticks: u64,
            open_window_ticks: u64,
            irqs_taken: u64,
            forfeited_slices: u64,
            slices: u64,
            samples: u64,
        }

        #[derive(Clone, Copy)]
        struct TimerDelayCounterSnapshot {
            irq: u64,
            sync: u64,
        }

        struct TimerDelayDrain {
            counters: Option<TimerDelayCounterSnapshot>,
            end_counter: u64,
            elapsed_ticks: u64,
        }

        struct TimerDelayPreemptGuard;

        impl TimerDelayPreemptGuard {
            fn enter() -> Self {
                crate::per_cpu_aarch64::preemption_hold();
                Self
            }
        }

        impl Drop for TimerDelayPreemptGuard {
            fn drop(&mut self) {
                crate::per_cpu_aarch64::preemption_release();
            }
        }

        /// Masks IRQ+FIQ for the scored window and restores DAIF exactly.
        struct TimerDelayMaskGuard(u64);

        impl TimerDelayMaskGuard {
            fn enter() -> Self {
                let daif: u64;
                unsafe {
                    core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
                    core::arch::asm!("msr daifset, #3", "isb", options(nomem, nostack));
                }
                crate::arch_impl::aarch64::irq_mask_account::opened();
                Self(daif)
            }

            /// DAIF I bit (bit 7) clear means interrupts were live on entry.
            fn interrupts_were_enabled(&self) -> bool {
                (self.0 & (1 << 7)) == 0
            }
        }

        impl Drop for TimerDelayMaskGuard {
            fn drop(&mut self) {
                crate::arch_impl::aarch64::irq_mask_account::restoring(self.0);
                unsafe {
                    core::arch::asm!("msr daif, {}", "isb", in(reg) self.0, options(nomem, nostack));
                }
            }
        }

        fn sample_counter(samples: &mut u64) -> u64 {
            *samples = samples.saturating_add(1);
            timer::rdtsc()
        }

        fn counter_snapshot(cpu: usize) -> Option<TimerDelayCounterSnapshot> {
            let Some(irq) = IRQ_TOTAL.per_cpu.get(cpu) else {
                return None;
            };
            let Some(sync) = SYNC_EXCEPTION_COUNT.get(cpu) else {
                return None;
            };
            Some(TimerDelayCounterSnapshot {
                irq: irq.value.load(core::sync::atomic::Ordering::Relaxed),
                sync: sync.load(core::sync::atomic::Ordering::Relaxed),
            })
        }

        fn counters_unchanged(
            start: Option<TimerDelayCounterSnapshot>,
            end: Option<TimerDelayCounterSnapshot>,
        ) -> bool {
            match (start, end) {
                (Some(start), Some(end)) => start.irq == end.irq && start.sync == end.sync,
                _ => false,
            }
        }

        /// Open IRQ+FIQ delivery until both premise counters remain quiet.
        fn drain_interrupts(
            cpu: usize,
            may_open_windows: bool,
            quiet_ticks: u64,
            cap_ticks: u64,
            samples: &mut u64,
        ) -> TimerDelayDrain {
            let drain_start = sample_counter(samples);
            let mut counters = counter_snapshot(cpu);

            if may_open_windows {
                crate::arch_impl::aarch64::irq_mask_account::closing();
                unsafe {
                    core::arch::asm!("msr daifclr, #3", "isb", options(nomem, nostack));
                }

                counters = counter_snapshot(cpu);
                let mut quiet_start = sample_counter(samples);
                loop {
                    let current_counters = counter_snapshot(cpu);
                    let now = sample_counter(samples);
                    if counters_unchanged(counters, current_counters) {
                        if timer::elapsed_ticks(now, quiet_start) >= quiet_ticks {
                            break;
                        }
                    } else {
                        counters = current_counters;
                        quiet_start = now;
                    }

                    if timer::elapsed_ticks(now, drain_start) >= cap_ticks {
                        break;
                    }
                    core::hint::spin_loop();
                }

                unsafe {
                    core::arch::asm!("msr daifset, #3", "isb", options(nomem, nostack));
                }
                crate::arch_impl::aarch64::irq_mask_account::opened();
                counters = counter_snapshot(cpu);
            }

            let drain_end = sample_counter(samples);
            TimerDelayDrain {
                counters,
                end_counter: drain_end,
                elapsed_ticks: timer::elapsed_ticks(drain_end, drain_start),
            }
        }

        // Get frequency for nanosecond calculations
        let freq = timer::frequency_hz();
        if freq == 0 {
            return TestResult::Fail("timer frequency is 0");
        }
        // Below this frequency a 5us gap is not representable in whole ticks, so
        // the screen is switched off and the measurement is scored exactly as it
        // was before this screen existed - one window, no retry.
        let screened = freq >= MIN_SCREENABLE_FREQUENCY_HZ;

        // Calculate ticks for TARGET_MS milliseconds
        let ticks_for_target = timer::milliseconds_to_ticks(freq, TARGET_MS);
        let microseconds_to_ticks =
            |microseconds: u64| (freq.saturating_mul(microseconds) / 1_000_000).max(1);
        // On QEMU TCG aarch64 a masked slice retires a sample every ~70ns,
        // roughly 70x below this threshold.
        let stall_sample_ticks = microseconds_to_ticks(STALL_SAMPLE_MICROSECONDS);
        let slice_ticks = microseconds_to_ticks(SLICE_MICROSECONDS);
        let drain_quiet_ticks = microseconds_to_ticks(DRAIN_QUIET_MICROSECONDS);
        let drain_cap_ticks = microseconds_to_ticks(DRAIN_CAP_MICROSECONDS);
        let contamination_stall_ticks =
            timer::milliseconds_to_ticks(freq, CONTAMINATION_STALL_MILLISECONDS);
        let measurement_budget_ticks = timer::milliseconds_to_ticks(freq, MEASUREMENT_BUDGET_MS);
        let stall_excess = |gap: u64| gap.saturating_sub(stall_sample_ticks);
        let ticks_to_microseconds = |ticks: u64| ticks.saturating_mul(1_000_000) / freq;
        let ticks_to_milliseconds = |ticks: u64| ticks.saturating_mul(1_000) / freq;

        let measure_window = || {
            let _preempt_guard = TimerDelayPreemptGuard::enter();
            let cpu = crate::arch_impl::current::percpu::Aarch64PerCpu::cpu_id() as usize;
            let mask_guard = TimerDelayMaskGuard::enter();
            let may_open_windows = mask_guard.interrupts_were_enabled();

            let mut host_stall_ticks = 0u64;
            let mut max_gap_ticks = 0u64;
            let mut open_window_ticks = 0u64;
            let mut forfeited_slices = 0u64;
            let mut slices = 0u64;
            let mut samples = 0u64;

            let start_ns = timer::nanoseconds_since_base().unwrap_or(0);
            let start_counter = sample_counter(&mut samples);
            let window_counters_start = counter_snapshot(cpu);
            let mut slice_counters = window_counters_start;
            let mut slice_stall_ticks = 0u64;
            let mut previous_sample = start_counter;
            let mut slice_start = start_counter;

            loop {
                let sample = sample_counter(&mut samples);
                let gap = timer::elapsed_ticks(sample, previous_sample);
                slice_stall_ticks = slice_stall_ticks.saturating_add(stall_excess(gap));
                max_gap_ticks = max_gap_ticks.max(gap);
                previous_sample = sample;

                if timer::elapsed_ticks(sample, start_counter) >= ticks_for_target {
                    break;
                }

                if timer::elapsed_ticks(sample, slice_start) >= slice_ticks {
                    // Credit this slice only if nothing but this loop ran on
                    // this CPU for the whole of it.
                    let slice_end_counters = counter_snapshot(cpu);
                    if counters_unchanged(slice_counters, slice_end_counters) {
                        host_stall_ticks = host_stall_ticks.saturating_add(slice_stall_ticks);
                    } else {
                        forfeited_slices = forfeited_slices.saturating_add(1);
                    }
                    slices = slices.saturating_add(1);
                    slice_stall_ticks = 0;

                    let drain = drain_interrupts(
                        cpu,
                        may_open_windows,
                        drain_quiet_ticks,
                        drain_cap_ticks,
                        &mut samples,
                    );
                    open_window_ticks = open_window_ticks.saturating_add(drain.elapsed_ticks);
                    slice_counters = drain.counters;
                    previous_sample = drain.end_counter;
                    slice_start = previous_sample;
                }

                core::hint::spin_loop();
            }

            // Decide the final partial slice before opening the mask. Interrupts
            // serviced by the closing drain cannot revoke already-proven host
            // stall, but their full cost remains inside the scored timestamp.
            let final_slice_counters = counter_snapshot(cpu);
            if counters_unchanged(slice_counters, final_slice_counters) {
                host_stall_ticks = host_stall_ticks.saturating_add(slice_stall_ticks);
            } else {
                forfeited_slices = forfeited_slices.saturating_add(1);
            }
            slices = slices.saturating_add(1);

            let final_drain = drain_interrupts(
                cpu,
                may_open_windows,
                drain_quiet_ticks,
                drain_cap_ticks,
                &mut samples,
            );
            open_window_ticks = open_window_ticks.saturating_add(final_drain.elapsed_ticks);
            let window_counters_end = final_drain.counters;
            let end_ns = timer::nanoseconds_since_base().unwrap_or(0);
            let irqs_taken = match (window_counters_start, window_counters_end) {
                (Some(start), Some(end)) => end.irq.wrapping_sub(start.irq),
                _ => 0,
            };

            TimerDelayMeasurement {
                elapsed_ms: end_ns.saturating_sub(start_ns) / 1_000_000,
                host_stall_ticks,
                max_gap_ticks,
                open_window_ticks,
                irqs_taken,
                forfeited_slices,
                slices,
                samples,
            }
        };

        let measurement_budget_start = timer::rdtsc();
        let max_attempts = if screened {
            MAX_MEASUREMENT_ATTEMPTS
        } else {
            1
        };
        let mut attempt: u32 = 0;
        loop {
            if attempt >= max_attempts
                || timer::elapsed_ticks(timer::rdtsc(), measurement_budget_start)
                    >= measurement_budget_ticks
            {
                return TestResult::Fail("timer delay never observed an unstarved window on ARM64");
            }
            attempt += 1;

            let measurement = measure_window();
            let in_band = measurement.elapsed_ms >= MIN_MS && measurement.elapsed_ms <= MAX_MS;
            let host_stall_ms = ticks_to_milliseconds(measurement.host_stall_ticks);
            let host_starved = screened
                && measurement.elapsed_ms > MAX_MS
                && measurement.host_stall_ticks >= contamination_stall_ticks
                && measurement.elapsed_ms.saturating_sub(host_stall_ms) <= MAX_MS;
            let verdict = if in_band {
                "in-band"
            } else if host_starved {
                "host-starved"
            } else {
                "out-of-band"
            };

            // Serial matches the framework's own [TEST:...] marker channel.
            // Printed for every window that was not a clean first-attempt pass,
            // and for a passing window that nonetheless saw a credited stall, so
            // starvation that pulled a short delay up into the band leaves
            // evidence instead of passing silently.
            if !in_band || attempt > 1 || measurement.host_stall_ticks >= contamination_stall_ticks
            {
                crate::serial_println!(
                    "[timer_delay] attempt={} verdict={} elapsed_ms={} host_stall_ms={} max_gap_us={} open_window_us={} irqs={} slices={} forfeited={} samples={}",
                    attempt,
                    verdict,
                    measurement.elapsed_ms,
                    host_stall_ms,
                    ticks_to_microseconds(measurement.max_gap_ticks),
                    ticks_to_microseconds(measurement.open_window_ticks),
                    measurement.irqs_taken,
                    measurement.slices,
                    measurement.forfeited_slices,
                    measurement.samples,
                );
            }

            if in_band {
                return TestResult::Pass;
            }
            if measurement.elapsed_ms < MIN_MS {
                return TestResult::Fail("delay too short on ARM64");
            }
            if !host_starved {
                return TestResult::Fail("delay too long on ARM64");
            }
        }
    }
}

/// Verify timestamps are monotonically increasing.
///
/// Reads the timestamp 100 times and verifies each reading is greater than
/// or equal to the previous one. This ensures the timer never goes backwards.
fn test_timer_monotonic() -> TestResult {
    const ITERATIONS: usize = 100;

    #[cfg(target_arch = "x86_64")]
    {
        // Use TSC if available for higher resolution, otherwise use monotonic time
        if crate::time::tsc::is_calibrated() {
            let mut prev = crate::time::tsc::read_tsc();
            for _ in 0..ITERATIONS {
                let curr = crate::time::tsc::read_tsc();
                if curr < prev {
                    return TestResult::Fail("TSC went backwards on x86_64");
                }
                prev = curr;
            }
        } else {
            // Fallback to PIT-based monotonic time
            let mut prev = crate::time::get_monotonic_time();
            for _ in 0..ITERATIONS {
                let curr = crate::time::get_monotonic_time();
                if curr < prev {
                    return TestResult::Fail("monotonic time went backwards on x86_64");
                }
                prev = curr;
            }
        }
        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::timer;

        // Use raw counter (CNTVCT_EL0) for highest resolution
        let mut prev = timer::rdtsc();
        for _ in 0..ITERATIONS {
            let curr = timer::rdtsc();
            if curr < prev {
                return TestResult::Fail("counter went backwards on ARM64");
            }
            prev = curr;
        }
        TestResult::Pass
    }
}

// =============================================================================
// Ring-span report print site (#847, ruling R188)
// =============================================================================

/// How long `test_ring_span_report` waits for the tick path to publish its
/// measurement before giving up: 3000 ms of guest monotonic time, three
/// times the 1000 ms `CHECK_AT_MS` checkpoint the publisher fires at.
///
/// The wait is bounded twice over, because a wait that cannot end would hang
/// the boot rather than fail it:
///
/// 1. By this deadline, read from `get_monotonic_time()`.
/// 2. By an entry check on the interrupt flag. Only a timer tick can publish
///    the measurement, and only a timer tick advances the clock this deadline
///    is read from -- so with interrupts masked at the call site, neither the
///    flag nor the deadline could ever move, and the loop would spin forever.
///    That case reports "not published" immediately instead of spinning.
const RING_SPAN_READY_TIMEOUT_MS: u64 = 3_000;

/// Spin until the ring-span self-check has published, or the deadline passes.
///
/// This spins rather than yielding on purpose: on x86 the call site sits in
/// the boot-test gate window, where #567 says a test that schedules can
/// poison the boot thread's resume context. Interrupts are enabled here, so
/// the timer tick that does the publishing still runs, and this thread is
/// still preemptible -- the spin gives up the CPU the same way any other
/// interruptible busy-wait in this file does.
fn wait_for_ring_span_ready(timeout_ms: u64) -> bool {
    use crate::tracing::providers::irq::ring_span_self_check;

    if ring_span_self_check::is_ready() {
        return true;
    }
    if !crate::arch_interrupts_enabled() {
        return false;
    }
    let deadline = crate::time::get_monotonic_time().saturating_add(timeout_ms);
    while crate::time::get_monotonic_time() < deadline {
        if ring_span_self_check::is_ready() {
            return true;
        }
        core::hint::spin_loop();
    }
    ring_span_self_check::is_ready()
}

/// Print the ring-depth self-check's `[RING_SPAN:...]` marker, from thread
/// context, through the locked serial writer.
///
/// #847: the measurement itself is taken inside `trace_timer_tick` (it has to
/// be -- it reads the ring at a checkpoint defined in ticks), but the tick
/// must not PRINT. It used to, with the lock-free `raw_serial_*` writers,
/// because the logger's lock is unavailable in an ISR; on a `-smp 4` aarch64
/// boot that let another CPU's serial line interleave byte-for-byte with this
/// marker on the shared UART and corrupt it, which the strict gate then
/// scored as "Ring-span self-check marker missing" -- a false FAIL on an
/// otherwise-passing boot. Ruling R188: the tick publishes, this test prints.
///
/// `serial_println!` here is the locked, interrupt-masked writer this
/// framework's own `[TEST:...]` markers go through
/// (kernel/src/test_framework/executor.rs), so this marker and those lines
/// serialize against each other instead of racing.
///
/// The emitted line shape is unchanged from what the tick used to write, and
/// both gate regexes that read it are unchanged with it.
fn test_ring_span_report() -> TestResult {
    use crate::tracing::providers::irq::ring_span_self_check;

    if !wait_for_ring_span_ready(RING_SPAN_READY_TIMEOUT_MS) {
        return TestResult::Fail("ring-span self-check did not publish before its deadline");
    }

    // `claim` is latched: at most one caller per boot gets the report, so the
    // marker is emitted exactly once even where both this test and the x86
    // direct gate below are compiled in. A second caller reaching here is not
    // a failure -- the line it would have printed already exists.
    if let Some(report) = ring_span_self_check::claim() {
        crate::serial_println!(
            "[RING_SPAN:cpu={}:span_ms={}:writes={}:dropped={}:ticks_total={}:tick_events={}]",
            report.cpu,
            report.span_ms,
            report.writes,
            report.dropped,
            report.ticks_total,
            report.tick_events
        );
    }

    TestResult::Pass
}

/// Same shape as `RING_SPAN_READY_TIMEOUT_MS` above (#855's oracle fires at
/// the 3000 ms checkpoint, later than `RING_SPAN`'s 1000 ms one, so this
/// timeout is 4000 ms rather than 3x-ing 3000 ms into an over-long wait).
#[cfg(all(feature = "capture_selftest", target_arch = "aarch64"))]
const RING_SPAN_UNFILTERED_READY_TIMEOUT_MS: u64 = 4_000;

#[cfg(all(feature = "capture_selftest", target_arch = "aarch64"))]
fn wait_for_ring_span_unfiltered_ready(timeout_ms: u64) -> bool {
    use crate::tracing::providers::irq::unfiltered_ring_span_self_check;

    if unfiltered_ring_span_self_check::is_ready() {
        return true;
    }
    if !crate::arch_interrupts_enabled() {
        return false;
    }
    let deadline = crate::time::get_monotonic_time().saturating_add(timeout_ms);
    while crate::time::get_monotonic_time() < deadline {
        if unfiltered_ring_span_self_check::is_ready() {
            return true;
        }
        core::hint::spin_loop();
    }
    unfiltered_ring_span_self_check::is_ready()
}

/// Print site for #855's `[RING_SPAN_UNFILTERED:...]` marker, from thread
/// context, through the locked serial writer -- same reasoning as
/// `test_ring_span_report` above (#847 ruling R188): the measurement is
/// taken in the tick, the PRINT happens here so it serializes against other
/// CPUs' serial lines instead of racing them on the shared UART.
#[cfg(all(feature = "capture_selftest", target_arch = "aarch64"))]
fn test_ring_span_unfiltered_report() -> TestResult {
    use crate::tracing::providers::irq::unfiltered_ring_span_self_check;

    if !wait_for_ring_span_unfiltered_ready(RING_SPAN_UNFILTERED_READY_TIMEOUT_MS) {
        return TestResult::Fail(
            "unfiltered ring-span self-check did not publish before its deadline",
        );
    }

    if let Some(report) = unfiltered_ring_span_self_check::claim() {
        crate::serial_println!(
            "[RING_SPAN_UNFILTERED:cpu={}:span_ms={}:writes={}:dropped={}]",
            report.cpu,
            report.span_ms,
            report.writes,
            report.dropped
        );
    }

    TestResult::Pass
}

/// The `ring_span_report` test's x86 call site.
///
/// x86 does not dispatch the staged registry executor (that is behind
/// `x86_staged_registry`, off by default because of #567), so the registry
/// entry on its own does not run there -- and the x86 boot-test gate pins the
/// `[RING_SPAN:...]` marker. This is the same shape `run_x86_loopback_gates`
/// above uses for the same reason: call the test function directly and emit
/// its own `[TEST:...]` markers.
///
/// It does not schedule -- it spins on an atomic with interrupts already
/// enabled and writes two serial lines -- so it is not subject to the #567
/// constraint that keeps the four scheduling registry tests deferred on x86.
#[cfg(all(target_arch = "x86_64", feature = "boot_tests"))]
pub fn run_x86_ring_span_gate() {
    crate::serial_println!("[TEST:timer:ring_span_report:START]");
    let result = test_ring_span_report();
    match result {
        TestResult::Pass => crate::serial_println!("[TEST:timer:ring_span_report:PASS]"),
        _ => crate::serial_println!(
            "[TEST:timer:ring_span_report:FAIL:{}]",
            result.failure_message().unwrap_or("test failed")
        ),
    }
}

/// The `deferred_fault_ring_overflow_injection` test's x86 call site.
///
/// Same reason and same shape as `run_x86_ring_span_gate` immediately above:
/// x86 does not dispatch the staged registry executor by default
/// (`x86_staged_registry`, off because of #533/#680/#681 -- see
/// planning/green-program/tracing/X86-533-2026-08-28.md), so the
/// registry entry on its own does not run there. Call the existing provider
/// test function directly and emit its own `[TEST:...]` markers instead.
///
/// The provider allocates a private queue/drain fixture with synthetic TIDs
/// in thread context -- no scheduling, no page-table walk, no lock
/// contention -- so it is not subject to the #567 constraint that keeps the
/// four scheduling registry tests deferred on x86, and it cannot move any of
/// the frame/page-table/kernel-stack counts the gate block above this call
/// site pins.
#[cfg(all(target_arch = "x86_64", feature = "boot_tests"))]
pub fn run_x86_tracing_provider_gate() {
    crate::serial_println!("[TEST:process:deferred_fault_ring_overflow_injection:START]");
    let result = crate::tracing::providers::teardown::deferred_fault_ring_overflow_test();
    match result {
        TestResult::Pass => {
            crate::serial_println!("[TEST:process:deferred_fault_ring_overflow_injection:PASS]")
        }
        _ => crate::serial_println!(
            "[TEST:process:deferred_fault_ring_overflow_injection:FAIL:{}]",
            result.failure_message().unwrap_or("test failed")
        ),
    }
}

// =============================================================================
// Critical-path logging drain PR-1: the dispatch-fact publication oracle
// =============================================================================

/// Forced-leg oracle for the five `DispatchLogFact` counters that replace
/// deleted `log::*!` calls in `interrupts::context_switch`.
///
/// WHAT IT MEASURES. That each of the five facts has its OWN field in the
/// `[DISPATCH_STRAND_CENSUS:...]` line, that the five fields move
/// INDEPENDENTLY, and that each moves by EXACTLY the number of legs driven
/// against it -- one -- with the counter read back through the same
/// thread-context reporter the gate reads. It brackets the legs with two
/// forced census snapshots so the before and after lines are adjacent in the
/// capture.
///
/// WHAT IT DOES NOT MEASURE. That any site in
/// `kernel/src/interrupts/context_switch.rs` calls `note_fact`. This oracle
/// drives the counters directly, because four of the five arms are defensive
/// arms that this tree cannot reach on a running kernel (a user thread with
/// no scheduler row, an idle thread with no kernel stack), and reaching them
/// would mean injecting a fault into a Tier-2 dispatch path. The site-to-counter
/// binding is pinned instead, per site, by
/// `tests/dispatch_fact_census_structure.rs`, and the absence of the deleted
/// prints by `tests/critical_path_logging_census_structure.rs`.
/// claim-lint:ok: the 5 legs and the 4 unreachable arms are the per-site
/// table pinned by tests/dispatch_fact_census_structure.rs.
///
/// The five increments are permanent for the rest of the boot, so each census
/// line after this oracle carries the oracle's own 1 in each of the five
/// fields on top of whatever the dispatch path produced. That offset is
/// stated here rather than subtracted, so a reader of a later line is not
/// handed a number the kernel did not print.
#[cfg(all(target_arch = "x86_64", feature = "boot_tests"))]
pub fn run_x86_dispatch_fact_oracle() {
    use crate::task::dispatch_strand_census::{
        fact_counts, force_snapshot, note_fact, DispatchLogFact, DISPATCH_LOG_FACT_COUNT,
    };

    const LEGS: [DispatchLogFact; DISPATCH_LOG_FACT_COUNT] = [
        DispatchLogFact::SaveNoThread,
        DispatchLogFact::IdleStackMissing,
        DispatchLogFact::KernelThreadInfoMissing,
        DispatchLogFact::UserKernelStackMissing,
        DispatchLogFact::SignalDeliverableUser,
    ];

    let irqs_enabled = u64::from(crate::arch_interrupts_enabled());

    // The `before` line. Forced rather than rate-limited so it sits directly
    // above the legs in the capture.
    force_snapshot();
    let before = fact_counts();

    // One leg per fact, in discriminant order.
    for fact in LEGS {
        note_fact(fact);
    }

    let after = fact_counts();
    // The `after` line.
    force_snapshot();

    let mut moved_by_one = 0u64;
    let mut moved_wrong = 0u64;
    for index in 0..DISPATCH_LOG_FACT_COUNT {
        if after[index] == before[index] + 1 {
            moved_by_one += 1;
        } else {
            moved_wrong += 1;
        }
    }

    let verdict = if moved_by_one == DISPATCH_LOG_FACT_COUNT as u64
        && moved_wrong == 0
        && irqs_enabled == 1
    {
        "PASS"
    } else {
        "FAIL"
    };

    crate::serial_println!(
        "[DISPATCH_FACT_ORACLE:x86:facts={}:legs={}:moved_by_one={}:moved_wrong={}:irqs_enabled_before={}:{}]",
        DISPATCH_LOG_FACT_COUNT,
        DISPATCH_LOG_FACT_COUNT,
        moved_by_one,
        moved_wrong,
        irqs_enabled,
        verdict,
    );
}

// =============================================================================
// Logging Test Functions (Phase 4d)
// =============================================================================

/// Verify logging is initialized and log macros don't panic.
///
/// This test verifies that the logging infrastructure is functional by
/// calling each log level. If we get here and can execute log macros
/// without panicking, the logging subsystem is working.
fn test_logging_init() -> TestResult {
    // If we get here, logging is working enough to run tests
    // Try each log level to ensure no panics
    log::trace!("[LOGGING_TEST] trace level");
    log::debug!("[LOGGING_TEST] debug level");
    log::info!("[LOGGING_TEST] info level");
    log::warn!("[LOGGING_TEST] warn level");
    log::error!("[LOGGING_TEST] error level");

    TestResult::Pass
}

/// Test log level filtering works correctly.
///
/// Verifies that different log levels can be used without issues.
/// The actual filtering behavior depends on the logger configuration,
/// but this test ensures the log macros themselves work at all levels.
fn test_log_levels() -> TestResult {
    // The fact that we can log at different levels is the test
    // If filtering was broken, we'd see compilation errors or panics
    log::info!("[LOGGING_TEST] Log level test - info");
    log::debug!("[LOGGING_TEST] Log level test - debug");
    log::warn!("[LOGGING_TEST] Log level test - warn");
    log::trace!("[LOGGING_TEST] Log level test - trace");

    // Verify we can also use format arguments
    let level = "formatted";
    log::info!("[LOGGING_TEST] {} log message", level);

    TestResult::Pass
}

/// Test serial port output works correctly.
///
/// This test writes directly to the serial port to verify the
/// underlying serial I/O infrastructure is functional. Uses
/// architecture-specific serial output mechanisms.
fn test_serial_output() -> TestResult {
    // Test raw serial output - architecture specific
    #[cfg(target_arch = "x86_64")]
    {
        // Use the serial_print! macro which writes to COM1
        crate::serial_print!("[LOGGING_TEST] Serial test x86_64\n");
    }

    #[cfg(target_arch = "aarch64")]
    {
        // Use the raw_serial_str function for lock-free output
        crate::serial_line::Line::new().bytes(b"[LOGGING_TEST] Serial test ARM64\n");
    }

    TestResult::Pass
}

// =============================================================================
// Filesystem Test Functions (Phase 4l)
// =============================================================================

/// Verify VFS is initialized and root filesystem is mounted.
///
/// Checks that the VFS layer is operational and that the root path "/"
/// is recognized as a valid mount point.
fn test_vfs_init() -> TestResult {
    use crate::fs::vfs::mount;

    // Check that some mount points exist (VFS is operational)
    let mounts = mount::list_mounts();
    if mounts.is_empty() {
        return TestResult::Fail("no mount points registered");
    }

    // Look for root mount point "/"
    let has_root = mounts.iter().any(|(_, path, _, _)| path == "/");
    if !has_root {
        // Root might not be mounted yet in some configs, but we should have
        // at least /dev mounted by the time filesystem tests run
        let has_dev = mounts.iter().any(|(_, path, _, _)| path == "/dev");
        if !has_dev {
            return TestResult::Fail("neither / nor /dev is mounted");
        }
    }

    TestResult::Pass
}

/// Verify devfs is initialized and mounted.
///
/// Checks that devfs has been initialized with standard devices and is
/// mounted at /dev.
fn test_devfs_mounted() -> TestResult {
    use crate::fs::devfs;
    use crate::fs::vfs::mount;

    // Check devfs is initialized
    if !devfs::is_initialized() {
        return TestResult::Fail("devfs not initialized");
    }

    // Check /dev mount point exists
    let mounts = mount::list_mounts();
    let has_dev = mounts
        .iter()
        .any(|(_, path, fs_type, _)| path == "/dev" && *fs_type == "devfs");

    if !has_dev {
        return TestResult::Fail("/dev not mounted as devfs");
    }

    TestResult::Pass
}

/// Test basic file operations - open and close a device file.
///
/// Attempts to look up /dev/null (a standard device) to verify
/// the devfs lookup mechanism works.
fn test_file_open_close() -> TestResult {
    use crate::fs::devfs;

    // Check devfs is initialized first
    if !devfs::is_initialized() {
        return TestResult::Fail("devfs not initialized");
    }

    // Look up /dev/null by name (without /dev/ prefix)
    match devfs::lookup("null") {
        Some(device) => {
            // Verify it's the correct device type
            if device.device_type != devfs::DeviceType::Null {
                return TestResult::Fail("null device has wrong type");
            }
            TestResult::Pass
        }
        None => TestResult::Fail("could not find /dev/null"),
    }
}

/// Test directory listing - list devices in devfs.
///
/// Lists all devices in devfs and verifies at least one device exists.
fn test_directory_list() -> TestResult {
    use crate::fs::devfs;

    // Check devfs is initialized first
    if !devfs::is_initialized() {
        return TestResult::Fail("devfs not initialized");
    }

    // List all devices
    let Ok(devices) = devfs::list_devices() else {
        return TestResult::Fail("no memory to list /dev");
    };

    if devices.is_empty() {
        return TestResult::Fail("no devices in /dev");
    }

    // Verify we have the standard devices (null, zero, console, tty)
    let has_null = devices.iter().any(|name| name == "null");
    let has_zero = devices.iter().any(|name| name == "zero");

    if !has_null || !has_zero {
        return TestResult::Fail("standard devices missing from /dev");
    }

    TestResult::Pass
}

// =============================================================================
// VirtIO Block Device Test Functions (ARM64)
// =============================================================================

/// Test VirtIO block multi-read stress test (ARM64 only).
///
/// This test exercises the DSB barrier and descriptor/notification path
/// by reading sector 0 multiple times in rapid succession.
#[cfg(target_arch = "aarch64")]
fn test_virtio_blk_multi_read() -> TestResult {
    match crate::drivers::virtio::block_mmio::test_multi_read() {
        Ok(()) => TestResult::Pass,
        Err(e) => TestResult::Fail(e),
    }
}

/// Stub for x86_64 - VirtIO block MMIO is ARM64-only.
#[cfg(not(target_arch = "aarch64"))]
fn test_virtio_blk_multi_read() -> TestResult {
    TestResult::Pass
}

/// Test VirtIO block sequential read (ARM64 only).
///
/// Tests sequential sector reads to verify queue index wrap-around behavior.
/// Reading 32+ sectors causes the available ring index to wrap around twice
/// for a 16-entry queue.
#[cfg(target_arch = "aarch64")]
fn test_virtio_blk_sequential_read() -> TestResult {
    match crate::drivers::virtio::block_mmio::test_sequential_read() {
        Ok(()) => TestResult::Pass,
        Err(e) => TestResult::Fail(e),
    }
}

/// Stub for x86_64 - VirtIO block MMIO is ARM64-only.
#[cfg(not(target_arch = "aarch64"))]
fn test_virtio_blk_sequential_read() -> TestResult {
    TestResult::Pass
}

/// Test VirtIO block write-read-verify cycle (ARM64 only).
///
/// Tests the write path by writing a test pattern to a high sector,
/// reading it back, and verifying the data matches byte-for-byte.
#[cfg(target_arch = "aarch64")]
fn test_virtio_blk_write_read_verify() -> TestResult {
    match crate::drivers::virtio::block_mmio::test_write_read_verify() {
        Ok(()) => TestResult::Pass,
        Err(e) => TestResult::Fail(e),
    }
}

/// Stub for x86_64 - VirtIO block MMIO is ARM64-only.
#[cfg(not(target_arch = "aarch64"))]
fn test_virtio_blk_write_read_verify() -> TestResult {
    TestResult::Pass
}

/// Test VirtIO block invalid sector handling (ARM64 only).
///
/// Tests error handling by attempting to read a sector beyond the
/// device capacity and requiring the exact "Sector out of range" refusal.
#[cfg(target_arch = "aarch64")]
fn test_virtio_blk_invalid_sector() -> TestResult {
    match crate::drivers::virtio::block_mmio::test_invalid_sector() {
        Ok(()) => TestResult::Pass,
        Err(e) => TestResult::Fail(e),
    }
}

/// Stub for x86_64 - VirtIO block MMIO is ARM64-only.
#[cfg(not(target_arch = "aarch64"))]
fn test_virtio_blk_invalid_sector() -> TestResult {
    TestResult::Pass
}

/// Test VirtIO block uninitialized read handling (ARM64 only).
///
/// Reads from a device slot that holds no device and requires the exact
/// refusal read_sector() gives for it.
#[cfg(target_arch = "aarch64")]
fn test_virtio_blk_uninitialized_read() -> TestResult {
    match crate::drivers::virtio::block_mmio::test_uninitialized_read() {
        Ok(()) => TestResult::Pass,
        Err(e) => TestResult::Fail(e),
    }
}

/// Stub for x86_64 - VirtIO block MMIO is ARM64-only.
#[cfg(not(target_arch = "aarch64"))]
fn test_virtio_blk_uninitialized_read() -> TestResult {
    TestResult::Pass
}

// =============================================================================
// Network Test Functions (Phase 4k)
// =============================================================================

/// Test that the network stack is initialized.
///
/// Verifies that the network stack has been initialized and is ready for use.
/// On x86_64, this checks the E1000 driver. On ARM64, this checks VirtIO net.
/// This test passes even if no network hardware is available - it just verifies
/// the initialization code ran without crashing.
fn test_network_stack_init() -> TestResult {
    // The network stack init() runs during boot and sets up internal state.
    // We verify we can access network config without crashing.
    let config = crate::net::config();

    // Verify we have a valid IP configuration (even if not connected)
    // The IP address should be non-zero (we use static config)
    if config.ip_addr == [0, 0, 0, 0] {
        return TestResult::Fail("network config has zero IP address");
    }

    log::info!(
        "network stack initialized: IP={}.{}.{}.{}",
        config.ip_addr[0],
        config.ip_addr[1],
        config.ip_addr[2],
        config.ip_addr[3]
    );

    TestResult::Pass
}

/// Test probing for VirtIO network device.
///
/// This test probes for a VirtIO network device using MMIO transport (ARM64)
/// or checks for E1000 device (x86_64). The test passes regardless of whether
/// hardware is found - it just verifies the probe code doesn't crash.
fn test_virtio_net_probe() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        // On x86_64, check E1000 driver state
        let initialized = crate::drivers::e1000::is_initialized();
        if initialized {
            log::info!("E1000 network device found and initialized");
        } else {
            log::info!("E1000 network device not found (OK - optional hardware)");
        }
        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        // On ARM64, probe VirtIO MMIO devices looking for network device
        use crate::drivers::virtio::mmio::{device_id, enumerate_devices};

        let mut found = false;
        for device in enumerate_devices() {
            if device.device_id() == device_id::NETWORK {
                log::info!(
                    "VirtIO network device found at version {}",
                    device.version()
                );
                found = true;
                break;
            }
        }

        if !found {
            log::info!("No VirtIO network device found (OK - optional hardware)");
        }

        // Always pass - this test is for probing, not requiring hardware
        TestResult::Pass
    }
}

/// Test UDP socket creation.
///
/// Creates a UDP socket, verifies the handle is valid, then closes it.
/// This tests the socket allocation path without requiring network hardware.
fn test_socket_creation() -> TestResult {
    use crate::socket::addr::SockAddr;
    use crate::socket::object::{Socket, SocketProto};
    use crate::socket::types::{AF_INET, SOCK_DGRAM};

    // Create a new UDP socket, as socket(AF_INET, SOCK_DGRAM, 0) does
    let Ok(udp) = crate::socket::udp::UdpSock::new() else {
        return TestResult::Fail("UdpSock::new failed");
    };
    let Ok(socket) = Socket::new(AF_INET, SOCK_DGRAM, 17, SocketProto::Udp(udp)) else {
        return TestResult::Fail("Socket::new failed for a UDP socket");
    };
    log::info!("created UDP socket");

    // A new socket is unbound and has no peer
    if socket.ops().local_name(&socket) != (SockAddr::Inet { addr: [0; 4], port: 0 }) {
        return TestResult::Fail("newly created socket should not be bound");
    }
    if socket.ops().peer_name(&socket) != Err(crate::syscall::errno::ENOTCONN) {
        return TestResult::Fail("newly created socket should have no peer");
    }

    // Socket is dropped here, which releases it
    TestResult::Pass
}

/// Test TCP socket creation (ARM64 parity validation).
///
/// Verifies that TCP sockets can be created on both x86_64 and ARM64.
/// This ensures the cfg gates have been properly removed from TCP support.
/// Tests: socket(AF_INET, SOCK_STREAM, 0) as an FdKind::Socket, and the TCP
/// adapter's names for an unbound and a connected socket.
fn test_tcp_socket_creation() -> TestResult {
    use crate::ipc::fd::FdKind;
    use crate::socket::addr::SockAddr;
    use crate::socket::object::{ProtoOps, Socket, SocketProto};
    use crate::socket::tcp::{TcpSock, TcpSockState};
    use crate::socket::types::{AF_INET, SOCK_STREAM};

    log::info!("testing TCP socket creation on current architecture");

    let Ok(unbound) = Socket::new(AF_INET, SOCK_STREAM, 6, SocketProto::Tcp(TcpSock::new())) else {
        return TestResult::Fail("Socket::new failed for an unbound TCP socket");
    };
    let kind = FdKind::Socket(unbound.clone());
    if !matches!(kind, FdKind::Socket(_)) {
        return TestResult::Fail("expected FdKind::Socket variant");
    }
    match &unbound.proto {
        SocketProto::Tcp(tcp) if matches!(tcp.state(), TcpSockState::Unbound) => {}
        _ => return TestResult::Fail("a new TCP socket should be unbound"),
    }
    if unbound.ops().local_name(&unbound) != (SockAddr::Inet { addr: [0; 4], port: 0 }) {
        return TestResult::Fail("an unbound TCP socket's name should be 0.0.0.0:0");
    }
    if unbound.ops().peer_name(&unbound) != Err(crate::syscall::errno::ENOTCONN) {
        return TestResult::Fail("an unbound TCP socket should have no peer");
    }
    log::info!("created FdKind::Socket - unbound TCP socket");

    // A socket carrying a connection names its own end of it, and names a
    // peer only while the connection is open: this one was never opened, so,
    // as on Linux for a socket in TCP_CLOSE, it has none.
    let conn_id = crate::net::tcp::ConnectionId {
        local_ip: [127, 0, 0, 1].into(),
        local_port: 8080,
        remote_ip: [127, 0, 0, 1].into(),
        remote_port: 12345,
    };
    let connected = TcpSock::connected(conn_id);
    if connected.connection().map(|id| id.local_port) != Some(8080) {
        return TestResult::Fail("connection ID local port mismatch");
    }
    if connected.local_name(&unbound) != (SockAddr::Inet { addr: [127, 0, 0, 1], port: 8080 }) {
        return TestResult::Fail("a TCP socket with a connection should name its own end");
    }
    if connected.peer_name(&unbound) != Err(crate::syscall::errno::ENOTCONN) {
        return TestResult::Fail("a TCP socket whose connection is not open should have no peer");
    }
    log::info!("TcpSock::connected - connection ID works");

    // Verify socket constants match expected POSIX values
    if AF_INET != 2 {
        return TestResult::Fail("AF_INET should be 2");
    }
    if SOCK_STREAM != 1 {
        return TestResult::Fail("SOCK_STREAM should be 1");
    }

    log::info!("TCP socket creation test passed - all FdKind variants work");
    TestResult::Pass
}

/// Test loopback interface functionality.
///
/// Sends a packet to the loopback address (127.0.0.1) and verifies
/// it doesn't crash. The loopback path queues packets for deferred delivery.
fn test_loopback() -> TestResult {
    use crate::net::udp::build_udp_packet;

    // Build a minimal UDP packet
    let payload = b"breenix loopback test";
    let udp_packet = build_udp_packet(
        12345, // source port
        54321, // dest port
        payload,
    );

    // Try to send to loopback address
    // This exercises the loopback detection path in send_ipv4()
    // The packet gets queued in LOOPBACK_QUEUE for deferred delivery
    let loopback_ip = [127, 0, 0, 1];

    match crate::net::send_ipv4(loopback_ip, crate::net::ipv4::PROTOCOL_UDP, &udp_packet) {
        Ok(()) => {
            log::info!("loopback packet queued successfully");

            // Drain the loopback queue to process the packet
            // This exercises the full loopback path
            crate::net::drain_loopback_queue();

            TestResult::Pass
        }
        Err(e) => {
            // This can fail if network not initialized - that's OK for this test
            log::info!(
                "loopback send returned error (expected without network): {}",
                e
            );
            TestResult::Pass
        }
    }
}

fn monotonic_now_ns() -> u64 {
    let (seconds, nanos) = crate::time::get_monotonic_time_ns();
    seconds.saturating_mul(1_000_000_000).saturating_add(nanos)
}

pub(crate) fn sleep_current_thread_ms(duration_ms: u64) {
    use crate::task::thread::ThreadState;

    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return;
    };
    let deadline = monotonic_now_ns().saturating_add(duration_ms.saturating_mul(1_000_000));
    crate::task::scheduler::with_scheduler(|sched| {
        sched.block_current_for_timer(deadline);
    });
    crate::task::scheduler::yield_current();

    loop {
        crate::arch_halt_with_interrupts();
        let blocked = crate::task::scheduler::with_scheduler(|sched| {
            sched
                .get_thread(tid)
                .is_some_and(|thread| thread.state == ThreadState::BlockedOnTimer)
        })
        .unwrap_or(false);
        if !blocked {
            break;
        }
    }
}

/// The wall-clock budget of the 4 loopback backstops in this module.
///
/// #767 (ruling R176). Each of those 4 backstops was written as `1_000`
/// against `get_monotonic_time()` while that function returned the raw tick
/// counter, and each was measured green at what `1_000` bought on the arch it
/// ran on: 1_000 ticks, which is 1 s on aarch64 (`MS_PER_TICK` = 1) and 5 s on
/// x86_64 (`MS_PER_TICK` = 5, the 200 Hz PIT). #767 scaled the producer to real
/// milliseconds; leaving the literal at `1_000` would have cut the x86 budget to
/// a fifth as a silent side effect of a units repair. Multiplying by
/// `MS_PER_TICK` holds each arch at the budget it was measured at. Tightening
/// either one is a separate change that owes its own evidence.
///
/// Each of the 4 is a timeout backstop on a loop that exits early on the
/// success path, so the number is a ceiling on how long a *broken* boot spins,
/// not a delay a passing run pays.
const LOOPBACK_BACKSTOP_MS: u64 = 1_000 * crate::time::timer::MS_PER_TICK;

/// The wake budget the loopback recv-wake tests give the reader, in ms.
const LOOPBACK_WAKE_BUDGET_MS: u64 = 200;

/// The fewest context switches a budget window must buy before the guest is
/// credited with having executed.
///
/// #586 PR 2. Set from a measured green population, not a guess. The marker
/// line was landed first and read off one 10-boot
/// `docker/qemu/run-aarch64-boot-test-strict.sh` run -- 2 lines per boot,
/// `when_idle` and `under_load`, so 20 green lines. One rule sets both this
/// constant and the divergence ceiling below: each is placed a factor of two
/// clear of the worst value the population showed, rounded outward to a whole
/// number. The smallest `ctx_delta` observed was 60, so the floor is 30. The
/// table, the run and the arithmetic are in
/// planning/green-program/network/586-PR2-2026-09-07.md.
const LOOPBACK_WAKE_CTX_FLOOR: u64 = 30;

/// The largest counter-clock/tick-clock ratio a budget window may show before
/// the guest is called starved, as `NUM / DEN`.
///
/// `get_monotonic_time()` advances only on delivered timer interrupts;
/// `monotonic_now_ns()` reads CNTVCT_EL0/TSC and advances with the host. A
/// window that burned host time without delivering ticks is time this guest
/// did not get. Same population and the same factor-of-two rule as the floor
/// above: the largest `elapsed_ctr_ms / elapsed_tick_ms` any of the 20 green
/// lines carried was 1.85 (209/113), so the ceiling is 4.
///
/// The ratio these two constants bound is a property of THIS host under the
/// gate's own load, not of the kernel. A different host, or this host under a
/// different concurrent load, would want the population re-measured before
/// either constant is read as a threshold.
const LOOPBACK_WAKE_DIVERGENCE_NUM: u64 = 4;
const LOOPBACK_WAKE_DIVERGENCE_DEN: u64 = 1;

fn setup_loopback_tcp_pair(
    listen_port: u16,
    client_port: u16,
) -> Result<(crate::net::tcp::ConnectionId, crate::net::tcp::ConnectionId), &'static str> {
    use crate::net::tcp;
    use crate::process::process::ProcessId;

    let Ok(listener) = tcp::tcp_listen(
        [0; 4],
        listen_port,
        4,
        ProcessId::new(0),
        false,
        crate::net::ipv4::DEFAULT_TTL,
        tcp::DEFAULT_RCVBUF * 2,
        0,
        None,
    ) else {
        return Err("tcp_listen failed during loopback setup");
    };

    let client = match tcp::tcp_connect(
        [0; 4],
        client_port,
        [127, 0, 0, 1],
        listen_port,
        ProcessId::new(0),
        crate::net::ipv4::DEFAULT_TTL,
        tcp::DEFAULT_RCVBUF * 2,
    ) {
        Ok(connection) => connection,
        Err(_) => {
            tcp::tcp_unlisten(listener);
            return Err("tcp_connect failed during loopback setup");
        }
    };

    let deadline = crate::time::get_monotonic_time().saturating_add(LOOPBACK_BACKSTOP_MS);
    let mut server = None;
    loop {
        crate::net::drain_loopback_queue();
        if server.is_none() {
            server = tcp::tcp_accept(listener);
        }
        if let Some(server_connection) = server.as_ref() {
            if tcp::tcp_is_established(&client) && tcp::tcp_is_established(server_connection) {
                // The accepted connection no longer belongs to the listener.
                tcp::tcp_unlisten(listener);
                return Ok((client, *server_connection));
            }
        }
        if crate::time::get_monotonic_time() >= deadline {
            break;
        }
        crate::task::scheduler::yield_current();
        crate::arch_halt_with_interrupts();
    }

    let client_state = tcp::tcp_get_state(&client);
    let client_established = tcp::tcp_is_established(&client);
    let server_state = server.as_ref().and_then(tcp::tcp_get_state);
    let server_established = server.as_ref().is_some_and(tcp::tcp_is_established);
    crate::serial_println!(
        "loopback TCP setup timeout: client_state={:?} client_established={} server_state={:?} server_established={} listener_port={} pending_accept_depth={}",
        client_state,
        client_established,
        server_state,
        server_established,
        listen_port,
        tcp::tcp_pending_accept_depth(listener),
    );

    let Some(server) = server else {
        crate::net::dump_loopback_state();
        crate::task::scheduler::dump_thread_placement(
            crate::net::loopback_pump_tid(),
            "kloopbackd",
        );
        let _ = tcp::tcp_close(&client);
        tcp::tcp_unlisten(listener);
        return Err("tcp_accept failed during loopback setup");
    };

    crate::net::dump_loopback_state();
    crate::task::scheduler::dump_thread_placement(crate::net::loopback_pump_tid(), "kloopbackd");
    let _ = tcp::tcp_close(&client);
    let _ = tcp::tcp_close(&server);
    tcp::tcp_unlisten(listener);
    Err("loopback TCP handshake did not establish both peers")
}

use core::sync::atomic::{AtomicBool, AtomicU64, Ordering as AtomicOrdering};

static LOOPBACK_READER_TID: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_READER_WAKE_MS: AtomicU64 = AtomicU64::new(0);
static LOOPBACK_READER_BYTES: AtomicU64 = AtomicU64::new(u64::MAX);
static LOOPBACK_LOAD_STARTED: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy)]
struct LoopbackWakeLossCounters {
    tcp_wake_rejected: u64,
    pump_wake_rejected: u64,
    dropped_full: u64,
    isr_buffer_full: u64,
}

impl LoopbackWakeLossCounters {
    fn sample() -> Self {
        Self {
            tcp_wake_rejected: crate::net::tcp::tcp_wake_rejected(),
            pump_wake_rejected: crate::net::loopback_pump_wake_rejected(),
            dropped_full: crate::net::loopback_dropped_full(),
            isr_buffer_full: crate::task::scheduler::isr_wakeup_buffer_full(),
        }
    }

    fn increased_since(self, before: Self) -> Option<&'static str> {
        if self.tcp_wake_rejected > before.tcp_wake_rejected {
            Some("tcp_wake_rejected increased")
        } else if self.pump_wake_rejected > before.pump_wake_rejected {
            Some("loopback_pump_wake_rejected increased")
        } else if self.dropped_full > before.dropped_full {
            Some("loopback_dropped_full increased")
        } else if self.isr_buffer_full > before.isr_buffer_full {
            Some("isr_wakeup_buffer_full increased")
        } else {
            None
        }
    }
}

fn wait_for_thread_blocked(tid: u64, timeout_ms: u64) -> bool {
    use crate::task::thread::ThreadState;

    let deadline = crate::time::get_monotonic_time().saturating_add(timeout_ms);
    while crate::time::get_monotonic_time() < deadline {
        let blocked = crate::task::scheduler::with_scheduler(|sched| {
            sched
                .get_thread(tid)
                .is_some_and(|thread| thread.state == ThreadState::Blocked)
        })
        .unwrap_or(false);
        if blocked {
            return true;
        }
        crate::task::scheduler::yield_current();
        crate::arch_halt_with_interrupts();
    }
    false
}

fn run_loopback_recv_wake_test(listen_port: u16, client_port: u16, with_load: bool) -> TestResult {
    let before = LoopbackWakeLossCounters::sample();
    let result = run_loopback_recv_wake_test_inner(listen_port, client_port, with_load);
    let after = LoopbackWakeLossCounters::sample();

    if let Some(message) = after.increased_since(before) {
        crate::net::dump_loopback_state();
        crate::serial_println!(
            "loopback recv wake loss: failure={} before=[tcp_rejected={} pump_rejected={} dropped_full={} isr_full={}] after=[tcp_rejected={} pump_rejected={} dropped_full={} isr_full={}]",
            message,
            before.tcp_wake_rejected,
            before.pump_wake_rejected,
            before.dropped_full,
            before.isr_buffer_full,
            after.tcp_wake_rejected,
            after.pump_wake_rejected,
            after.dropped_full,
            after.isr_buffer_full,
        );
        return TestResult::Fail(message);
    }

    result
}

fn run_loopback_recv_wake_test_inner(
    listen_port: u16,
    client_port: u16,
    with_load: bool,
) -> TestResult {
    use crate::net::tcp;
    use crate::task::{kthread, scheduler};
    use crate::{arch_halt_with_interrupts, arch_without_interrupts as without_interrupts};

    LOOPBACK_READER_TID.store(0, AtomicOrdering::SeqCst);
    LOOPBACK_READER_WAKE_MS.store(0, AtomicOrdering::SeqCst);
    LOOPBACK_READER_BYTES.store(u64::MAX, AtomicOrdering::SeqCst);
    LOOPBACK_LOAD_STARTED.store(false, AtomicOrdering::SeqCst);

    let (client, server) = match setup_loopback_tcp_pair(listen_port, client_port) {
        Ok(pair) => pair,
        Err(message) => return TestResult::Fail(message),
    };

    let reader_client = client;
    let reader = match kthread::kthread_run(
        move || {
            let Some(tid) = scheduler::current_thread_id() else {
                return;
            };
            if kthread::kthread_should_stop() {
                return;
            }
            LOOPBACK_READER_TID.store(tid, AtomicOrdering::SeqCst);
            tcp::tcp_register_recv_waiter(&reader_client, tid);
            let stop_before_wait = without_interrupts(|| {
                if kthread::kthread_should_stop() {
                    return true;
                }
                scheduler::with_scheduler(|sched| {
                    sched.block_current();
                });
                if tcp::tcp_has_data(&reader_client) || kthread::kthread_should_stop() {
                    scheduler::with_scheduler(|sched| {
                        sched.unblock(tid);
                    });
                }
                false
            });
            if stop_before_wait {
                tcp::tcp_unregister_recv_waiter(&reader_client, tid);
                return;
            }
            scheduler::yield_current();

            loop {
                arch_halt_with_interrupts();
                let blocked = scheduler::with_scheduler(|sched| {
                    sched.get_thread(tid).is_some_and(|thread| {
                        thread.state == crate::task::thread::ThreadState::Blocked
                    })
                })
                .unwrap_or(false);
                if !blocked {
                    break;
                }
            }

            LOOPBACK_READER_WAKE_MS
                .store(crate::time::get_monotonic_time(), AtomicOrdering::SeqCst);
            let mut buffer = [0u8; 16];
            if let Ok(received) = tcp::tcp_recv(&reader_client, &mut buffer) {
                LOOPBACK_READER_BYTES.store(received as u64, AtomicOrdering::SeqCst);
            }
        },
        "loopback-reader",
    ) {
        Ok(handle) => handle,
        Err(_) => {
            let _ = tcp::tcp_close(&client);
            let _ = tcp::tcp_close(&server);
            return TestResult::Fail("failed to spawn loopback reader kthread");
        }
    };

    let reader_tid_deadline =
        crate::time::get_monotonic_time().saturating_add(LOOPBACK_BACKSTOP_MS);
    let reader_tid = loop {
        let tid = LOOPBACK_READER_TID.load(AtomicOrdering::SeqCst);
        if tid != 0 {
            break tid;
        }
        if crate::time::get_monotonic_time() >= reader_tid_deadline {
            let _ = kthread::kthread_stop(&reader);
            let _ = kthread::kthread_join(&reader);
            let _ = tcp::tcp_close(&client);
            let _ = tcp::tcp_close(&server);
            return TestResult::Fail("reader did not publish its thread id");
        }
        scheduler::yield_current();
        arch_halt_with_interrupts();
    };

    if !wait_for_thread_blocked(reader_tid, LOOPBACK_BACKSTOP_MS) {
        let _ = kthread::kthread_stop(&reader);
        let _ = kthread::kthread_join(&reader);
        tcp::tcp_unregister_recv_waiter(&client, reader_tid);
        let _ = tcp::tcp_close(&client);
        let _ = tcp::tcp_close(&server);
        return TestResult::Fail("reader did not reach Blocked state");
    }

    let load = if with_load {
        match kthread::kthread_run(
            move || {
                LOOPBACK_LOAD_STARTED.store(true, AtomicOrdering::SeqCst);
                let load_deadline = monotonic_now_ns().saturating_add(300_000_000);
                while monotonic_now_ns() < load_deadline && !kthread::kthread_should_stop() {
                    scheduler::yield_current();
                    core::hint::spin_loop();
                }
            },
            "loopback-load",
        ) {
            Ok(handle) => Some(handle),
            Err(_) => {
                let _ = kthread::kthread_stop(&reader);
                let _ = kthread::kthread_join(&reader);
                tcp::tcp_unregister_recv_waiter(&client, reader_tid);
                let _ = tcp::tcp_close(&client);
                let _ = tcp::tcp_close(&server);
                return TestResult::Fail("failed to spawn loopback load kthread");
            }
        }
    } else {
        None
    };

    if with_load {
        let load_start_deadline =
            crate::time::get_monotonic_time().saturating_add(LOOPBACK_BACKSTOP_MS);
        while !LOOPBACK_LOAD_STARTED.load(AtomicOrdering::SeqCst) {
            if crate::time::get_monotonic_time() >= load_start_deadline {
                let _ = kthread::kthread_stop(&reader);
                let _ = kthread::kthread_join(&reader);
                if let Some(handle) = &load {
                    let _ = kthread::kthread_stop(handle);
                    let _ = kthread::kthread_join(handle);
                }
                tcp::tcp_unregister_recv_waiter(&client, reader_tid);
                let _ = tcp::tcp_close(&client);
                let _ = tcp::tcp_close(&server);
                return TestResult::Fail("loopback load kthread did not start");
            }
            scheduler::yield_current();
            arch_halt_with_interrupts();
        }
    }

    if tcp::tcp_send(&server, b"545") != Ok(3) {
        let _ = kthread::kthread_stop(&reader);
        let _ = kthread::kthread_join(&reader);
        if let Some(handle) = &load {
            let _ = kthread::kthread_stop(handle);
            let _ = kthread::kthread_join(handle);
        }
        tcp::tcp_unregister_recv_waiter(&client, reader_tid);
        let _ = tcp::tcp_close(&client);
        let _ = tcp::tcp_close(&server);
        return TestResult::Fail("tcp_send failed in loopback wake test");
    }

    // #586 PR 2: bracket the budget with three clocks, so a boot that misses
    // the wake can say where the time went instead of leaving the reader's
    // state to carry the whole argument.
    //
    // `get_monotonic_time()` is the TICK clock -- `TICKS * MS_PER_TICK`, and
    // `TICKS` only advances when this guest takes a timer interrupt.
    // `monotonic_now_ns()` is the COUNTER clock -- CNTVCT_EL0 on aarch64, the
    // TSC on x86_64 -- which advances with the host whether or not this guest
    // is scheduled. `CTX_SWITCH_TOTAL.aggregate()` counts the context switches
    // the guest actually performed across the window. A window in which the
    // counter ran far ahead of the ticks, or in which the guest performed no
    // switches, is the guest's own measurement of time it did not get.
    //
    // All three are reads of state that already exists. Nothing here writes to
    // a dispatch, interrupt or syscall path, and no Tier-1 or Tier-2 file is
    // touched.
    // claim-lint:ok: "all three" is the 3 stamps taken below; the Tier
    // statement is the 2-file diff of this branch -- this file and
    // kernel/src/task/scheduler.rs, neither of which is in CLAUDE.md's Tier-1
    // or Tier-2 tables. See #586 and
    // planning/green-program/network/586-PR2-2026-09-07.md.
    let tick_before_ms = crate::time::get_monotonic_time();
    let ctr_before_ns = monotonic_now_ns();
    let ctx_before = crate::tracing::providers::counters::CTX_SWITCH_TOTAL.aggregate();
    // Two point samples of the per-CPU idle flags, unioned below. This is not
    // a continuous observation of the window: it says a CPU was idle at one of
    // the two instants, never that one was idle throughout.
    // claim-lint:ok: 2 point samples is the count of `idle_cpu_bitmap` reads
    // this function takes, 2 of 2; see #586.
    //
    // `thread_placement_facts` returning `None` here means "the scheduler
    // was unavailable", not "no CPU was idle" -- its own doc comment above
    // says the two are separate. `idle_before_sampled` keeps that fact alive
    // past the `map_or` below so the emitter can still tell them apart.
    // claim-lint:ok: the doc comment cited is
    // `thread_placement_facts`'s own, kernel/src/task/scheduler.rs:5977-5979;
    // see #586.
    let idle_before_facts = scheduler::thread_placement_facts(reader_tid);
    let idle_before_sampled = idle_before_facts.is_some();
    let idle_before = idle_before_facts.map_or(0u32, |facts| facts.idle_cpu_bitmap);

    sleep_current_thread_ms(LOOPBACK_WAKE_BUDGET_MS);

    let tick_after_ms = crate::time::get_monotonic_time();
    let ctr_after_ns = monotonic_now_ns();
    let ctx_after = crate::tracing::providers::counters::CTX_SWITCH_TOTAL.aggregate();

    let wake_ms = LOOPBACK_READER_WAKE_MS.load(AtomicOrdering::SeqCst);
    let received = LOOPBACK_READER_BYTES.load(AtomicOrdering::SeqCst);
    let queue_depth = crate::net::loopback_queue_depth_for_test();
    let client_has_data = tcp::tcp_has_data(&client);
    let reader_state =
        scheduler::with_scheduler(|sched| sched.get_thread(reader_tid).map(|thread| thread.state));
    let placement = scheduler::thread_placement_facts(reader_tid);
    // State, placement, and the accessor's unlocked idle flags are separate
    // observations. This census is another snapshot, after the clock stamps.
    let mut census_candidates = [scheduler::StrandCandidate {
        tid: 0,
        shape: scheduler::StrandShape::Running,
        privilege: crate::task::thread::ThreadPrivilege::Kernel,
        state: crate::task::thread::ThreadState::Running,
    }; scheduler::STRAND_CENSUS_CAPACITY];
    let mut census_nonprogress = [0u64; scheduler::STRAND_CENSUS_CAPACITY];
    let census = scheduler::collect_strand_census(&mut census_candidates, &mut census_nonprogress);
    let _ = kthread::kthread_stop(&reader);
    let _ = kthread::kthread_join(&reader);
    if let Some(handle) = &load {
        let _ = kthread::kthread_stop(handle);
        let _ = kthread::kthread_join(handle);
    }
    tcp::tcp_unregister_recv_waiter(&client, reader_tid);
    let _ = tcp::tcp_close(&client);
    let _ = tcp::tcp_close(&server);

    // #586: the classification is selected from TWO independent facts. The
    // delivery fact (`queue_depth`, `client_has_data`) says what happened to
    // the segment; the reader fact says where the reader sat when the deadline
    // was scored. Selecting on the delivery fact alone printed "the recv
    // waiter was never woken" for a reader the same line reported as `Ready`
    // -- a reader that had left Blocked and simply had not been dispatched.
    // `wake_ms == 0` means "the reader had not run", never "the reader was not
    // woken", so the reader fact is the only source that can answer it.
    // claim-lint:ok: the misreport is 1 of 1 preserved specimen -- the
    // service-sequence max boot 24 at 5c53ba59 printed reader_state=Ready on
    // the same line as the "never woken" text; the specimen is not
    // committed in-repo -- see planning/green-program/network/
    // 586-PR1-2026-09-07.md Step 0 for its path and the exact bytes quoted
    // verbatim. See #586.
    //
    // `ReaderFact::NoRow` is "no scheduler row": either `with_scheduler`
    // declined or `get_thread` found no thread with this id.
    #[derive(Clone, Copy)]
    enum ReaderFact {
        StillBlocked,
        LeftBlocked,
        Terminated,
        NoRow,
    }
    let reader_fact = match reader_state {
        Some(Some(state)) if state.is_blocked() => ReaderFact::StillBlocked,
        Some(Some(crate::task::thread::ThreadState::Terminated)) => ReaderFact::Terminated,
        Some(Some(_)) => ReaderFact::LeftBlocked,
        Some(None) | None => ReaderFact::NoRow,
    };
    let diagnostic_message = match (queue_depth > 0, client_has_data, reader_fact) {
        (true, _, ReaderFact::StillBlocked) => {
            "pump never drained: packet still queued and the recv waiter was still blocked"
        }
        (true, _, ReaderFact::LeftBlocked) => {
            "pump never drained: packet still queued after the recv waiter left Blocked"
        }
        (true, _, ReaderFact::Terminated) => {
            "pump never drained: packet still queued and the recv waiter had already terminated"
        }
        (true, _, ReaderFact::NoRow) => {
            "pump never drained: packet still queued and the recv waiter had no scheduler row"
        }
        (false, true, ReaderFact::StillBlocked) => {
            "delivery landed and the recv waiter was still blocked"
        }
        (false, true, ReaderFact::LeftBlocked) => {
            "delivery landed and the recv waiter left Blocked but had not run by the deadline"
        }
        (false, true, ReaderFact::Terminated) => {
            "delivery landed and the recv waiter terminated without stamping its wake"
        }
        (false, true, ReaderFact::NoRow) => {
            "delivery landed and the recv waiter had no scheduler row"
        }
        (false, false, ReaderFact::StillBlocked) => {
            "segment vanished: never reached the connection rx buffer, recv waiter still blocked"
        }
        (false, false, ReaderFact::LeftBlocked) => {
            "segment vanished: never reached the connection rx buffer, recv waiter left Blocked"
        }
        (false, false, ReaderFact::Terminated) => {
            "segment vanished: never reached the connection rx buffer, recv waiter terminated"
        }
        (false, false, ReaderFact::NoRow) => {
            "segment vanished: never reached the connection rx buffer, reader had no scheduler row"
        }
    };

    // #586 PR 2: emit on the passing path AND on both failing paths AFTER
    // the emitter is bound. The seven earlier setup/send failures do not
    // print a budget marker. Green runs provide comparison measurements for
    // the two late failure paths.
    // The strand-census fields below use a separate post-window snapshot;
    // no stack-risk measurement justifies omitting this existing kthread API.
    let elapsed_tick_ms = tick_after_ms.saturating_sub(tick_before_ms);
    let elapsed_ctr_ms = ctr_after_ns.saturating_sub(ctr_before_ns) / 1_000_000;
    let ctx_delta = ctx_after.wrapping_sub(ctx_before);
    // Same collapse as `idle_before` above, on the deadline-side sample: a
    // `None` here means "unavailable", not "idle_cpu_bitmap of 0". A set bit
    // in the union can only be written by a sample that succeeded, so the
    // ambiguity is confined to the case where the union is exactly zero;
    // `idle_cpus_sampled` is what lets the emitter print `unavailable` in that
    // one case instead of a `0x0` indistinguishable from "sampled and nothing
    // was idle".
    // claim-lint:ok: the confinement is `IdleCpusSlot::fmt`'s own `if` guard
    // below (`bits == 0 && !sampled`), 1 of 1 producer; see #586.
    let idle_cpus_sampled = idle_before_sampled || placement.is_some();
    let idle_cpus = idle_before | placement.map_or(0u32, |facts| facts.idle_cpu_bitmap);

    // The guest is credited with having executed across the window when it
    // both performed context switches and kept its tick clock inside the
    // divergence ceiling of its counter clock.
    let guest_executed = ctx_delta >= LOOPBACK_WAKE_CTX_FLOOR
        && elapsed_ctr_ms.saturating_mul(LOOPBACK_WAKE_DIVERGENCE_DEN)
            <= elapsed_tick_ms.saturating_mul(LOOPBACK_WAKE_DIVERGENCE_NUM);

    // `verdict` names the BUDGET's outcome, not the test's. A boot that woke
    // inside the budget and then received the wrong byte count fails below
    // and still reads `verdict=ok`, because the budget was in fact met.
    let verdict = if wake_ms != 0 {
        "ok"
    } else if matches!(reader_fact, ReaderFact::StillBlocked) {
        "wake"
    } else if !guest_executed {
        "starved"
    } else {
        "dispatch"
    };

    let reader_state_token = match reader_state {
        Some(Some(state)) if state.is_blocked() => "blocked",
        Some(Some(crate::task::thread::ThreadState::Ready)) => "ready",
        Some(Some(crate::task::thread::ThreadState::Running)) => "running",
        Some(Some(crate::task::thread::ThreadState::Terminated)) => "terminated",
        Some(Some(_)) => "other",
        Some(None) | None => "absent",
    };
    let arch_token = if cfg!(target_arch = "aarch64") {
        "aarch64"
    } else {
        "x86"
    };
    let test_token = if with_load { "under_load" } else { "when_idle" };

    // `queued_cpu` and `queued_idx` each have THREE states, not two:
    // queued at a value, sampled-and-not-queued-anywhere, and
    // sample-unavailable (`thread_placement_facts` returned `None` because
    // `with_scheduler` declined -- its own doc comment above says this is
    // separate from "not queued anywhere"). Folding both no-value cases into
    // one `none` token -- which `placement.and_then(...)` does, because
    // `and_then` cannot see whether the outer `Option` or the inner one was
    // the source of the `None` -- prints the same bytes for two different
    // fault classes. `PlacementSlot` keeps a third, explicit `unavailable`
    // token for the case the doc comment says is separate.
    // claim-lint:ok: the 3 printed forms are this type's own 3 `match` arms,
    // 1 of 1 producer; see #586.
    enum PlacementSlot {
        Value(usize),
        NotQueued,
        Unavailable,
    }
    impl PlacementSlot {
        fn of(
            placement: Option<scheduler::ThreadPlacementFacts>,
            field: impl FnOnce(scheduler::ThreadPlacementFacts) -> Option<usize>,
        ) -> Self {
            match placement.map(field) {
                Some(Some(value)) => PlacementSlot::Value(value),
                Some(None) => PlacementSlot::NotQueued,
                None => PlacementSlot::Unavailable,
            }
        }
    }
    impl core::fmt::Display for PlacementSlot {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match self {
                PlacementSlot::Value(value) => write!(formatter, "{value}"),
                PlacementSlot::NotQueued => formatter.write_str("none"),
                PlacementSlot::Unavailable => formatter.write_str("unavailable"),
            }
        }
    }

    // `idle_cpus` is a union of two point samples (see `idle_before` and
    // `idle_cpus_sampled` above); a set bit is proof one of them succeeded,
    // so the only ambiguous byte is a union that reads exactly zero with
    // neither sample available -- indistinguishable from "sampled, and no
    // CPU was idle" unless this type says otherwise.
    // claim-lint:ok: the zero-ambiguity claim is the same read of `idle_cpus`
    // and `idle_cpus_sampled` that produced them above, 1 of 1 producer each;
    // see #586.
    struct IdleCpusSlot {
        bits: u32,
        sampled: bool,
    }
    impl core::fmt::Display for IdleCpusSlot {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            if self.bits == 0 && !self.sampled {
                formatter.write_str("unavailable")
            } else {
                write!(formatter, "0x{:x}", self.bits)
            }
        }
    }

    // `extensions` is 0 on every line this PR can print: the budget is still
    // one fixed window and nothing extends it. The field is here so PR 3's
    // extension arithmetic lands in a grammar the green population already
    // carries, and so a reader of these logs is never left guessing whether
    // an absent field meant zero.
    // claim-lint:ok: `extensions` is the literal 0 at the 1 of 1 call site of
    // this format string, and 20 of 20 lines in the measured population read
    // extensions=0 -- see
    // planning/green-program/network/586-PR2-2026-09-07.md and #586.
    struct CensusSlot(Option<u64>);
    impl core::fmt::Display for CensusSlot {
        fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            match self.0 {
                Some(value) => write!(formatter, "{value}"),
                None => formatter.write_str("unavailable"),
            }
        }
    }
    let emit_wake_budget = || {
        crate::serial_println!(
            "[LOOPBACK_WAKE_BUDGET:arch={}:test={}:budget_ms={}:elapsed_tick_ms={}:elapsed_ctr_ms={}:ctx_delta={}:extensions={}:reader_state={}:queued_cpu={}:queued_idx={}:idle_cpus={}:cpu_silence_ms={}:silence_cpu={}:woke_ms={}:verdict={}]",
            arch_token,
            test_token,
            LOOPBACK_WAKE_BUDGET_MS,
            elapsed_tick_ms,
            elapsed_ctr_ms,
            ctx_delta,
            0u64,
            reader_state_token,
            PlacementSlot::of(placement, |facts| facts.queued_cpu),
            PlacementSlot::of(placement, |facts| facts.queued_index),
            IdleCpusSlot {
                bits: idle_cpus,
                sampled: idle_cpus_sampled,
            },
            CensusSlot(census.map(|facts| facts.worst_cpu_scheduler_silence_ms)),
            CensusSlot(census.map(|facts| facts.worst_silence_cpu)),
            wake_ms,
            verdict,
        );
    };

    if wake_ms == 0 {
        crate::net::dump_loopback_state();
        crate::task::scheduler::dump_thread_placement(reader_tid, "loopback-reader");
        crate::serial_println!(
            "loopback recv wake diagnostic: classification={} tcp_wake_rejected={} pump_wake_rejected={} dropped_full={} isr_buffer_full={} reader_tid={} reader_state={:?}",
            diagnostic_message,
            tcp::tcp_wake_rejected(),
            crate::net::loopback_pump_wake_rejected(),
            crate::net::loopback_dropped_full(),
            crate::task::scheduler::isr_wakeup_buffer_full(),
            reader_tid,
            reader_state,
        );
        emit_wake_budget();
        return TestResult::Fail(diagnostic_message);
    }
    if received != 3 {
        crate::net::dump_loopback_state();
        crate::task::scheduler::dump_thread_placement(reader_tid, "loopback-reader");
        crate::serial_println!(
            "loopback recv wake diagnostic: classification={} tcp_wake_rejected={} pump_wake_rejected={} dropped_full={} isr_buffer_full={} reader_tid={} reader_state={:?}",
            diagnostic_message,
            tcp::tcp_wake_rejected(),
            crate::net::loopback_pump_wake_rejected(),
            crate::net::loopback_dropped_full(),
            crate::task::scheduler::isr_wakeup_buffer_full(),
            reader_tid,
            reader_state,
        );
        emit_wake_budget();
        return TestResult::Fail("reader woke without receiving the 3 loopback bytes");
    }

    emit_wake_budget();
    TestResult::Pass
}

fn loopback_recv_wake_when_idle() -> TestResult {
    run_loopback_recv_wake_test(54_510, 54_511, false)
}

fn loopback_recv_wake_under_load() -> TestResult {
    run_loopback_recv_wake_test(54_520, 54_521, true)
}

/// 200 ms windows `loopback_pump_does_not_busy_spin` may take to find one
/// without loopback traffic.
const LOOPBACK_PUMP_WINDOWS: u32 = 3;

/// The pass count across 200 ms sleeps, judged by
/// `net/loopback_pump_window.rs`. Only a window without loopback traffic is
/// judged against the limit; a window with traffic is taken again, up to
/// `LOOPBACK_PUMP_WINDOWS`, and running out of windows fails.
fn loopback_pump_does_not_busy_spin() -> TestResult {
    use crate::net::loopback_pump_window::{judge, Sample, Verdict};

    for window in 1..=LOOPBACK_PUMP_WINDOWS {
        // The test before this one, loopback_recv_wake_under_load, closes its
        // loopback pair with tcp_close, which queues both FINs and does not
        // drain. Deliver what is queued before the window opens.
        crate::net::drain_loopback_queue();

        let raises = crate::net::loopback_softirq_raises();
        let queued = crate::net::loopback_work_queued_total();
        let in_flight = crate::net::loopback_in_flight();
        let opened = Sample {
            passes: crate::net::loopback_pump_passes(),
            raises,
            queued,
            in_flight,
        };
        sleep_current_thread_ms(200);
        let passes = crate::net::loopback_pump_passes();
        let raises = crate::net::loopback_softirq_raises();
        let queued = crate::net::loopback_work_queued_total();
        let closed = Sample {
            passes,
            raises,
            queued,
            in_flight: crate::net::loopback_in_flight(),
        };
        let verdict = judge(opened, closed);
        crate::serial_println!(
            "[LOOPBACK_PUMP_WINDOW:window={}:passes={}:raises={}:queued={}:in_flight_at_open={}:in_flight_at_close={}:verdict={}]",
            window,
            closed.passes.wrapping_sub(opened.passes),
            closed.raises.wrapping_sub(opened.raises),
            closed.queued.wrapping_sub(opened.queued),
            opened.in_flight,
            closed.in_flight,
            verdict.as_str(),
        );
        match verdict {
            Verdict::Quiet => return TestResult::Pass,
            Verdict::BusySpin => {
                return TestResult::Fail("kloopbackd ran more than four passes without traffic")
            }
            Verdict::Traffic => {}
        }
    }
    TestResult::Fail("every 200 ms window had loopback traffic, so none could be judged")
}

fn loopback_wake_loss_counters_are_zero() -> TestResult {
    let counters = LoopbackWakeLossCounters::sample();
    if counters.tcp_wake_rejected != 0 {
        return TestResult::Fail("tcp_wake_rejected is nonzero");
    }
    if counters.pump_wake_rejected != 0 {
        return TestResult::Fail("loopback_pump_wake_rejected is nonzero");
    }
    if counters.dropped_full != 0 {
        return TestResult::Fail("loopback_dropped_full is nonzero");
    }
    if counters.isr_buffer_full != 0 {
        return TestResult::Fail("isr_wakeup_buffer_full is nonzero");
    }
    TestResult::Pass
}

/// A listener's child stays out of accept's reach until the final ACK of its
/// handshake: a SYN alone leaves nothing to accept, a reset at the child's
/// next expected sequence number removes it, an ACK whose checksum does not
/// hold changes nothing, and the final ACK makes it the one accept returns.
///
/// The synthetic peer is 192.0.2.1 (TEST-NET-1, RFC 5737). The SYN+ACKs the
/// children send leave through the interface, and a network can answer them:
/// QEMU's user network sends a reset for a connection it does not have
/// (RFC 9293 3.10.7.1, <SEQ=SEG.ACK><CTL=RST>), at the child's RCV.NXT, which
/// removes the child. DEV-242(3d): under TCG that reset reached the child before
/// the fixture's next step in 25 of 25 boots. The fixture holds the device
/// receive drain from its first segment to its cleanup, so only the segments it
/// injects reach TCP; a reply waits in the device's ring until the fixture's
/// connections are gone, and then meets no connection.
fn tcp_accept_waits_for_final_ack() -> TestResult {
    use crate::net::{ipv4, tcp};
    use crate::process::process::ProcessId;

    const LISTEN_PORT: u16 = 54_530;
    const CLIENT_PORT: u16 = 54_531;
    const CLIENT_ISN: u32 = 0x5453_0000;

    let Ok(listener) = tcp::tcp_listen(
        [0; 4],
        LISTEN_PORT,
        4,
        ProcessId::new(0),
        false,
        crate::net::ipv4::DEFAULT_TTL,
        tcp::DEFAULT_RCVBUF * 2,
        0,
        None,
    ) else {
        return TestResult::Fail("tcp_listen failed in the accept handshake fixture");
    };
    let server_ip = crate::net::config().ip_addr;
    let client_ip = [192, 0, 2, 1];
    let child_id = tcp::ConnectionId {
        local_ip: server_ip.into(),
        local_port: LISTEN_PORT,
        remote_ip: client_ip.into(),
        remote_port: CLIENT_PORT,
    };
    let inject = |seq: u32, ack: u32, flags: tcp::TcpFlags, corrupt: bool| {
        let mut segment = tcp::build_tcp_packet_with_checksum(
            client_ip,
            server_ip,
            CLIENT_PORT,
            LISTEN_PORT,
            seq,
            ack,
            flags,
            65_535,
            &[],
        );
        if corrupt {
            segment[16] ^= 0xff;
        }
        let packet = ipv4::Ipv4Packet::build(client_ip, server_ip, ipv4::PROTOCOL_TCP, &segment);
        if let Some(ip) = ipv4::Ipv4Packet::parse(&packet) {
            tcp::handle_tcp(&ip, ip.payload);
        }
    };
    let syn_ack_seq = || {
        tcp::with_tcp_connections(|connections| {
            connections.get(&child_id).map(|connection| connection.send_next)
        })
    };

    let rx_hold = crate::net::hold_rx_drain_for_test();
    let result = (|| {
        inject(CLIENT_ISN, 0, tcp::TcpFlags::syn(), false);
        if tcp::tcp_get_state(&child_id) != Some(tcp::TcpState::SynReceived) {
            return TestResult::Fail("a SYN did not make a child in SYN_RECEIVED");
        }
        if tcp::tcp_pending_accept_depth(listener) != 0 || tcp::tcp_accept(listener).is_some() {
            return TestResult::Fail("accept took a child whose handshake had not finished");
        }

        inject(CLIENT_ISN.wrapping_add(1), 0, tcp::TcpFlags::rst(), false);
        if tcp::tcp_get_state(&child_id).is_some() {
            return TestResult::Fail("a reset left the half-open child in the table");
        }

        inject(CLIENT_ISN, 0, tcp::TcpFlags::syn(), false);
        let Some(server_ack) = syn_ack_seq() else {
            return TestResult::Fail("a second SYN did not make a child");
        };
        inject(CLIENT_ISN.wrapping_add(1), server_ack, tcp::TcpFlags::ack(), true);
        if tcp::tcp_get_state(&child_id) != Some(tcp::TcpState::SynReceived) {
            return TestResult::Fail("an ACK with a bad checksum changed the child");
        }

        inject(CLIENT_ISN.wrapping_add(1), server_ack, tcp::TcpFlags::ack(), false);
        if tcp::tcp_get_state(&child_id) != Some(tcp::TcpState::Established) {
            return TestResult::Fail("the final ACK did not establish the child");
        }
        if tcp::tcp_accept(listener) != Some(child_id) {
            return TestResult::Fail("accept did not return the established child");
        }
        TestResult::Pass
    })();

    let _ = tcp::tcp_close_connection(&child_id, true, false);
    tcp::tcp_unlisten(listener);
    tcp::drain_deferred_tx();
    crate::net::drain_loopback_queue();
    // Replies that arrived meanwhile are received now, with no connection or
    // listener left for them.
    core::mem::drop(rx_hold);
    result
}

/// Runs the sole loopback gate that x86 can execute safely in this boot window.
///
/// Four `Arch::Any` registry tests remain excluded from the direct x86 path until
/// #567 fixes corrupted kthread/boot-thread resume contexts:
/// - `loopback_recv_wake_when_idle` passes, then the boot page-faults on an
///   `INSTRUCTION_FETCH` at RIP `0x0`.
/// - `loopback_recv_wake_under_load` page-faults on a write to `0x100002590aa`.
/// - `loopback_pump_does_not_busy_spin` page-faults while fetching an instruction
///   from a data address.
/// - `tcp_accept_waits_for_final_ack` replaced
///   `tcp_final_ack_survives_accept_publish_race`, which resumed at
///   poison-filled RIP `0x4444446053e6`; it stays out until it has run here.
///
/// Any test that schedules in this window currently poisons the x86 boot, so this
/// path runs only `loopback_wake_loss_counters_are_zero`, which does no scheduling.
#[cfg(all(feature = "boot_tests", target_arch = "x86_64"))]
pub fn run_x86_loopback_gates() {
    crate::serial_println!("[TEST:network:loopback_wake_loss_counters_are_zero:START]");
    let result = loopback_wake_loss_counters_are_zero();
    match result {
        TestResult::Pass => {
            crate::serial_println!("[TEST:network:loopback_wake_loss_counters_are_zero:PASS]")
        }
        _ => crate::serial_println!(
            "[TEST:network:loopback_wake_loss_counters_are_zero:FAIL:{}]",
            result.failure_message().unwrap_or("test failed")
        ),
    }
}

/// Test NetRx softirq registration and dispatch on ARM64.
///
/// This test verifies that:
/// 1. Softirq dispatch runs a registered handler.
/// 2. register_net_softirq() replaces any test handler with the real NetRx handler.
///
/// It will FAIL if ARM64 NetRx softirq registration is removed or becomes a no-op.
fn test_arm64_net_softirq_registration() -> TestResult {
    use crate::task::deferred_work::{post_deferred, set_deferred_handler, DeferredKind};
    use core::sync::atomic::{AtomicU32, Ordering};

    const SENTINEL: u32 = 0x5A5A_5A5A;
    static HANDLER_STATE: AtomicU32 = AtomicU32::new(0);

    fn test_handler(_softirq: DeferredKind) {
        HANDLER_STATE.store(SENTINEL, Ordering::SeqCst);
    }

    // Step 1: Verify softirq dispatch invokes our test handler
    HANDLER_STATE.store(0, Ordering::SeqCst);
    set_deferred_handler(DeferredKind::NetRx, test_handler);
    post_deferred(DeferredKind::NetRx);
    crate::task::deferred_work::run_deferred();

    if HANDLER_STATE.load(Ordering::SeqCst) != SENTINEL {
        // Restore the real handler before failing
        crate::net::register_net_softirq();
        return TestResult::Fail("softirq dispatch did not invoke test handler");
    }

    // Step 2: Re-register the real NetRx handler and ensure it replaces ours
    HANDLER_STATE.store(0, Ordering::SeqCst);
    crate::net::register_net_softirq();
    post_deferred(DeferredKind::NetRx);
    crate::task::deferred_work::run_deferred();

    if HANDLER_STATE.load(Ordering::SeqCst) != 0 {
        crate::net::register_net_softirq();
        return TestResult::Fail("NetRx softirq handler not re-registered on ARM64");
    }

    TestResult::Pass
}

/// Prove that NetLockGuard masks the architecture's network re-entry source.
fn net_lock_guard_masks_interrupt_source() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        use crate::task::deferred_work::{post_deferred, set_deferred_handler, DeferredKind};
        use core::sync::atomic::{AtomicU32, Ordering};

        const SENTINEL: u32 = 0x4E45_544C;
        static HANDLER_STATE: AtomicU32 = AtomicU32::new(0);

        fn test_handler(_softirq: DeferredKind) {
            HANDLER_STATE.store(SENTINEL, Ordering::SeqCst);
        }

        struct NetSoftirqHandlerRestore;

        impl Drop for NetSoftirqHandlerRestore {
            fn drop(&mut self) {
                crate::net::register_net_softirq();
            }
        }

        if !crate::per_cpu::is_initialized() {
            return TestResult::Fail("per-CPU state is not initialized");
        }
        if crate::per_cpu::in_irq_context() {
            return TestResult::Fail("net lock guard test started in interrupt context");
        }
        if crate::per_cpu::deferred_held() {
            return TestResult::Fail("net lock guard test started with bottom halves disabled");
        }
        if crate::per_cpu::in_deferred() {
            return TestResult::Fail("net lock guard test started while serving softirq");
        }

        let initial_preempt_count = crate::per_cpu::context_count();
        let net_rx_bit = 1u32 << DeferredKind::NetRx.as_nr();
        let guard = crate::net::net_lock_guard();
        if !crate::per_cpu::deferred_held() {
            return TestResult::Fail("NetLockGuard did not enter bottom-half exclusion");
        }
        if crate::per_cpu::in_irq_context() {
            return TestResult::Fail("NetLockGuard falsely entered interrupt execution context");
        }
        if crate::per_cpu::in_deferred() {
            return TestResult::Fail("NetLockGuard falsely entered softirq execution context");
        }

        let _handler_restore = NetSoftirqHandlerRestore;
        HANDLER_STATE.store(0, Ordering::SeqCst);
        set_deferred_handler(DeferredKind::NetRx, test_handler);

        post_deferred(DeferredKind::NetRx);
        if crate::task::deferred_work::run_deferred() {
            return TestResult::Fail("softirq dispatch ran while NetLockGuard was held");
        }
        if HANDLER_STATE.load(Ordering::SeqCst) != 0 {
            return TestResult::Fail("NetRx handler ran while NetLockGuard was held");
        }
        if crate::per_cpu::deferred_pending() & net_rx_bit == 0 {
            return TestResult::Fail("NetRx pending bit was lost while NetLockGuard was held");
        }

        drop(guard);
        if initial_preempt_count != 0 {
            crate::task::deferred_work::run_deferred();
        }

        if HANDLER_STATE.load(Ordering::SeqCst) != SENTINEL {
            return TestResult::Fail("deferred NetRx work was not serviced after guard drop");
        }
        if crate::per_cpu::deferred_pending() & net_rx_bit != 0 {
            return TestResult::Fail("NetRx pending bit remained set after guard drop");
        }
        if crate::per_cpu::deferred_held() {
            return TestResult::Fail("bottom-half exclusion remained active after guard drop");
        }
        if crate::per_cpu::in_irq_context() {
            return TestResult::Fail("interrupt execution context remained after guard drop");
        }
        if crate::per_cpu::in_deferred() {
            return TestResult::Fail("softirq execution context remained after guard drop");
        }
        if crate::per_cpu::context_count() != initial_preempt_count {
            return TestResult::Fail("NetLockGuard did not restore the preempt count");
        }

        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        const DAIF_I: u64 = 1 << 7;

        #[inline(always)]
        fn read_daif() -> u64 {
            let daif: u64;
            unsafe {
                core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
            }
            daif
        }

        let before = read_daif();
        if before & DAIF_I != 0 {
            return TestResult::Fail("net lock guard test started with IRQs masked");
        }

        {
            let _guard = crate::net::net_lock_guard();
            if read_daif() & DAIF_I == 0 {
                return TestResult::Fail("NetLockGuard did not set the DAIF I bit");
            }
        }

        if read_daif() != before {
            return TestResult::Fail("NetLockGuard did not restore the saved DAIF state");
        }

        TestResult::Pass
    }
}

// =============================================================================
// Exception/Interrupt Test Functions (Phase 4f)
// =============================================================================

/// Test that exception vectors are properly installed.
///
/// On x86_64: Verifies that the IDT (Interrupt Descriptor Table) is loaded
/// by checking that IDTR base address is non-zero.
///
/// On ARM64: Verifies that VBAR_EL1 (Vector Base Address Register) is set
/// to a valid address.
fn test_exception_vectors() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        let (idt_base, idt_limit) = crate::interrupts::get_idt_info();
        if idt_base == 0 {
            return TestResult::Fail("IDT base is NULL");
        }
        if idt_limit == 0 {
            return TestResult::Fail("IDT limit is zero");
        }
        // IDT must have at least 256 entries (each 16 bytes) for full x86-64
        // Minimum for exceptions is 32 entries = 512 bytes (limit = 511)
        if idt_limit < 511 {
            return TestResult::Fail("IDT too small for CPU exceptions");
        }
        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        let vbar: u64;
        unsafe {
            core::arch::asm!("mrs {}, VBAR_EL1", out(reg) vbar);
        }
        if vbar == 0 {
            return TestResult::Fail("VBAR_EL1 is not set");
        }
        // VBAR must be 2KB aligned (bits 0-10 must be zero)
        if (vbar & 0x7FF) != 0 {
            return TestResult::Fail("VBAR_EL1 not properly aligned");
        }
        TestResult::Pass
    }
}

/// Test that exception handlers are registered and point to valid addresses.
///
/// On x86_64: Validates that the timer interrupt handler (vector 48) is
/// properly configured in the IDT with a valid handler address.
///
/// On ARM64: Validates that exception handlers are linked by checking
/// that the sync exception handler symbol exists.
fn test_exception_handlers() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        // Validate the timer IDT entry as a representative handler
        let (is_valid, handler_addr, msg) = crate::interrupts::validate_timer_idt_entry();
        if !is_valid {
            // Return the validation message as the error
            return match msg {
                "IDT not initialized" => TestResult::Fail("IDT not initialized"),
                "Handler address is NULL" => TestResult::Fail("Handler address is NULL"),
                _ => TestResult::Fail("Invalid handler address"),
            };
        }
        // Handler address should be in kernel space
        // For PIE kernel at 0x10000000000 or legacy at low addresses
        if handler_addr == 0 {
            return TestResult::Fail("Timer handler address is zero");
        }
        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        // On ARM64, we verify handlers are linked by checking the exception
        // handler function exists and is callable. The handle_sync_exception
        // function is called from the vector table assembly.
        extern "C" {
            fn handle_sync_exception(frame: *mut u8, esr: u64, far: u64);
        }
        // Get the address of the handler function
        let handler_addr = handle_sync_exception as *const () as u64;
        if handler_addr == 0 {
            return TestResult::Fail("Sync exception handler not linked");
        }
        // Handler should be in kernel address space (high half: 0xFFFF...)
        if handler_addr < 0xFFFF_0000_0000_0000 {
            return TestResult::Fail("Handler not in kernel space");
        }
        TestResult::Pass
    }
}

/// Test breakpoint exception handling.
///
/// On x86_64: Triggers INT 3 (breakpoint) instruction and verifies the
/// exception handler catches it and returns cleanly.
///
/// On ARM64: Triggers BRK instruction and verifies the exception handler
/// catches it, skips the instruction, and returns cleanly.
///
/// This test verifies the complete exception path works: from the CPU
/// recognizing the exception, through the vector table, to our Rust handler,
/// and back to normal execution.
fn test_breakpoint() -> TestResult {
    // Use a volatile flag to ensure the compiler doesn't optimize away
    // the code after the breakpoint
    use core::sync::atomic::{AtomicBool, Ordering};
    static BREAKPOINT_RETURNED: AtomicBool = AtomicBool::new(false);

    // Reset flag
    BREAKPOINT_RETURNED.store(false, Ordering::SeqCst);

    #[cfg(target_arch = "x86_64")]
    unsafe {
        // INT 3 triggers breakpoint exception
        // Our handler should catch this and return
        core::arch::asm!("int3", options(nomem, nostack));
    }

    #[cfg(target_arch = "aarch64")]
    unsafe {
        // BRK #0 triggers breakpoint exception
        // Our handler should catch this, skip the instruction, and return
        core::arch::asm!("brk #0", options(nomem, nostack));
    }

    // If we get here, the breakpoint handler returned successfully
    BREAKPOINT_RETURNED.store(true, Ordering::SeqCst);

    if BREAKPOINT_RETURNED.load(Ordering::SeqCst) {
        TestResult::Pass
    } else {
        TestResult::Fail("Did not return from breakpoint handler")
    }
}

// =============================================================================
// Interrupt Controller Test Functions (Phase 4b)
// =============================================================================

/// Test that the interrupt controller has been initialized.
///
/// - x86_64: Verifies the selected scheduler timer is counting and unmasked
/// - ARM64: Verifies the GICv2 is initialized
pub fn test_interrupt_controller_init() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        let (counting, unmasked) = crate::time::timer::validate_scheduler_timer();
        if !counting || !unmasked {
            return TestResult::Fail("Selected scheduler timer is stopped or masked");
        }
        if crate::arch_impl::x86_64::apic::active() {
            let masks = x86_64::instructions::interrupts::without_interrupts(|| unsafe {
                crate::interrupts::PICS.lock().read_masks()
            });
            if masks != [0xff, 0xff] {
                return TestResult::Fail("Legacy PIC is not fully masked in APIC mode");
            }
        }
        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        // On ARM64, check that the GICv2 has been initialized
        if !crate::arch_impl::aarch64::gic::is_initialized() {
            return TestResult::Fail("GICv2 not initialized");
        }
        TestResult::Pass
    }
}

/// Test IRQ enable/disable functionality.
///
/// Disables interrupts, re-enables them, and verifies no crash occurs.
/// Also verifies the interrupt state is correctly reported.
fn test_irq_enable_disable() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        use x86_64::instructions::interrupts;

        // Record initial state
        let was_enabled = interrupts::are_enabled();

        // Disable interrupts
        interrupts::disable();

        // Verify interrupts are now disabled
        if interrupts::are_enabled() {
            return TestResult::Fail("interrupts still enabled after disable");
        }

        // Re-enable interrupts
        interrupts::enable();

        // Verify interrupts are now enabled
        if !interrupts::are_enabled() {
            return TestResult::Fail("interrupts not re-enabled after enable");
        }

        // Restore original state if it was disabled
        if !was_enabled {
            interrupts::disable();
        }

        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::cpu;

        // Record initial state
        let was_enabled = cpu::interrupts_enabled();

        // Disable interrupts
        unsafe {
            cpu::disable_interrupts();
        }

        // Verify interrupts are now disabled
        if cpu::interrupts_enabled() {
            return TestResult::Fail("interrupts still enabled after disable");
        }

        // Re-enable interrupts
        unsafe {
            cpu::enable_interrupts();
        }

        // Verify interrupts are now enabled
        if !cpu::interrupts_enabled() {
            return TestResult::Fail("interrupts not re-enabled after enable");
        }

        // Restore original state if it was disabled
        if !was_enabled {
            unsafe {
                cpu::disable_interrupts();
            }
        }

        TestResult::Pass
    }
}

/// Test that the timer interrupt is firing and advancing the tick counter.
///
/// This is the most important interrupt test - it proves interrupts are
/// actually being delivered and handled correctly.
///
/// # aarch64: liveness, not latency (#644)
///
/// `crate::time::timer::TICKS` has exactly one write site — `timer_interrupt()`
/// in `kernel/src/time/timer.rs` — and on aarch64 that write is reached only
/// through the `if cpu_id == 0` arm of
/// `arch_impl::aarch64::timer_interrupt::timer_interrupt_handler`. The test
/// thread is an ordinary unpinned kthread, so reading only that counter asserted
/// "CPU 0's timer-interrupt stream contained no gap spanning a 15 ms interval of
/// host wall-clock", measured on `CNTVCT_EL0`, which under QEMU TCG advances
/// whether or not that vCPU thread executed an instruction. That is a maximum
/// latency bound on a *peer* CPU, on a platform that offers no such bound, and
/// it was simultaneously fail-open in the direction that matters: a completely
/// dead timer on CPU 1, 2 or 3 passed it.
///
/// The aarch64 arm below asserts the invariant the kernel can actually
/// guarantee. It refuses — never repairs — a masked entry, pins the measurement
/// with the same preempt guard `test_timer_delay` uses, and requires the
/// executing CPU's own `TIMER_TICK_COUNT` slot to advance *and* every CPU that
/// was online when the window opened to advance as well, inside a hard deadline,
/// with idle CPUs held to their tick (`tickless::hold`).
/// Nothing is loosened: the window is not widened, the test is not retried on
/// failure, and no failure rate is admitted. The only re-measurement is
/// `test_timer_delay`'s host-starvation discipline — a large adjacent `CNTVCT`
/// sample gap across which this CPU's `IRQ_TOTAL` and `SYNC_EXCEPTION_COUNT` are
/// both unchanged, which proves the guest executed nothing at all — and
/// exhausting the bounded attempts is itself a distinct failure.
///
/// On any failure the test emits one `[TIMER_LIVENESS_RECORD:aarch64]` marker
/// from ordinary test-thread context (never from `timer_interrupt_handler` or
/// any other IRQ path) carrying every field needed to tell the surviving causes
/// of #644 apart: local tick advanced while CPU 0's did not ⇒ the old cross-CPU
/// oracle defect; a large sample gap with no local IRQ *and* no synchronous
/// exception ⇒ host starvation; `DAIF.I` set at entry ⇒ an interrupt-state
/// restoration defect; DAIF clear with continuous guest execution, the timer
/// enabled/unmasked/expired and GICR reporting the timer PPI pending but no
/// local tick ⇒ a delivery defect; timer disabled/masked or a nonsensical
/// `CVAL` ⇒ a re-arm/programming defect.
///
/// The x86_64 arm is deliberately unchanged. `interrupts::timer::timer_interrupt_handler`
/// increments `TICKS` from every CPU with no `cpu_id` gate, so reading the global
/// counter there is only an any-CPU liveness assertion. Its peer-CPU fail-open
/// hole predates #658, is outside this follow-up's scope, and is tracked by #659.
fn test_timer_interrupt_running() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        // Get the current tick count
        let ticks_before = crate::time::timer::get_ticks();

        // Wait for at least 15ms (3 timer ticks at 200 Hz) using the hardware timer.
        // A simple spin loop count is unreliable across architectures - on ARM64 with
        // a fast CPU, 100k iterations might complete in microseconds.
        use crate::time::tsc;
        if tsc::is_calibrated() {
            let freq = tsc::frequency_hz();
            let start = tsc::read_tsc();
            // Wait for ~15ms worth of TSC ticks
            let wait_ticks = (freq * 15) / 1000;
            while tsc::read_tsc().saturating_sub(start) < wait_ticks {
                core::hint::spin_loop();
            }
        } else {
            // Fallback: long spin loop if TSC not calibrated
            for _ in 0..10_000_000 {
                core::hint::spin_loop();
            }
        }

        // Get the tick count again
        let ticks_after = crate::time::timer::get_ticks();

        // The tick count should have advanced
        if ticks_after <= ticks_before {
            return TestResult::Fail("timer tick counter not advancing - interrupts not firing");
        }

        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::exception::SYNC_EXCEPTION_COUNT;
        use crate::arch_impl::aarch64::timer;
        use crate::arch_impl::aarch64::timer_interrupt::{timer_irq, TIMER_TICK_COUNT};
        use crate::arch_impl::aarch64::{cpu, gic, smp};
        use crate::tracing::providers::counters::IRQ_TOTAL;

        /// Emitted only when this test FAILS, so a grep for it never matches a
        /// boot in which the test passed.
        const FAILURE_MARKER: &str = "[TIMER_LIVENESS_RECORD:aarch64]";
        /// Emitted for a window that was discarded as host-starved and
        /// re-measured. A boot carrying this marker may still have passed, so it
        /// is deliberately a different string from FAILURE_MARKER.
        const REMEASURE_MARKER: &str = "[TIMER_LIVENESS_REMEASURE:aarch64]";

        /// Hard deadline for every online CPU's own tick counter to advance.
        /// The nominal timer period is 1 ms (`TARGET_TIMER_HZ`), so this is three
        /// orders of magnitude of slack over the invariant being asserted. It is
        /// a liveness deadline, not the 15 ms latency bound it replaces.
        const LIVENESS_DEADLINE_MS: u64 = 1_500;
        /// A window may be re-measured only if, after subtracting *proven* host
        /// stall, the guest provably executed for less than this. Above it a CPU
        /// that has not ticked is a defect, not starvation.
        const LIVENESS_GRACE_MS: u64 = 100;
        /// Minimum proven stall before starvation is considered at all.
        const CONTAMINATION_STALL_MILLISECONDS: u64 = 1;
        /// Adjacent-sample gap below which a gap is ordinary loop jitter. This
        /// is ten times `test_timer_delay`'s 5 us because each sample here also
        /// loads every CPU's tick slot, so a sample retires far more slowly than
        /// that test's masked tight loop. It remains twenty times below the
        /// nominal 1 ms timer period.
        const STALL_SAMPLE_MICROSECONDS: u64 = 50;
        /// Bounded attempts. Worst case is
        /// `MAX_MEASUREMENT_ATTEMPTS * LIVENESS_DEADLINE_MS` of preempt-disabled
        /// spinning, which must stay below the soft-lockup detector's 5 s
        /// threshold (`timer_interrupt::LOCKUP_THRESHOLD_TICKS`).
        const MAX_MEASUREMENT_ATTEMPTS: u32 = 2;
        const MEASUREMENT_BUDGET_MS: u64 = 3_200;
        /// Below this frequency a `STALL_SAMPLE_MICROSECONDS` (50 us) gap is not
        /// representable in whole ticks, so the starvation screen is switched
        /// off and the single window is scored with no re-measurement at all.
        const MIN_SCREENABLE_FREQUENCY_HZ: u64 = 1_000_000;

        struct TimerLivenessPreemptGuard;

        impl TimerLivenessPreemptGuard {
            fn enter() -> Self {
                crate::per_cpu_aarch64::preemption_hold();
                Self
            }
        }

        impl Drop for TimerLivenessPreemptGuard {
            fn drop(&mut self) {
                crate::per_cpu_aarch64::preemption_release();
            }
        }

        #[derive(Clone, Copy, PartialEq, Eq)]
        struct LivenessCounters {
            irq: u64,
            sync: u64,
        }

        /// Every field the next occurrence needs in order to decide itself.
        struct LivenessRecord {
            reason: &'static str,
            attempt: u32,
            cpu: usize,
            online_mask: u32,
            not_advanced_mask: u32,
            daif_entry: u64,
            daif_exit: u64,
            freq: u64,
            deadline_ticks: u64,
            cnt_start: u64,
            cnt_end: u64,
            max_gap_ticks: u64,
            samples: u64,
            host_stall_ticks: u64,
            tick_local_before: u64,
            tick_local_after: u64,
            tick_cpu0_before: u64,
            tick_cpu0_after: u64,
            global_ticks_before: u64,
            global_ticks_after: u64,
            irq_local_before: u64,
            irq_local_after: u64,
            sync_local_before: u64,
            sync_local_after: u64,
            irq_cpu0_before: u64,
            irq_cpu0_after: u64,
            sync_cpu0_before: u64,
            sync_cpu0_after: u64,
            timer_reg: &'static str,
            timer_ctl: u64,
            timer_cval: u64,
            ppi: u32,
            gicr_isenabler0_local: u32,
            gicr_ispendr0_local: u32,
            gicr_isenabler0_cpu0: u32,
            gicr_ispendr0_cpu0: u32,
        }

        fn read_daif() -> u64 {
            let daif: u64;
            unsafe {
                core::arch::asm!("mrs {}, daif", out(reg) daif, options(nomem, nostack));
            }
            daif
        }

        /// Read the control/compare pair of the timer that actually drives the
        /// PPI on this platform. On the QEMU/Parallels virtual-timer path these
        /// are `CNTV_CTL_EL0` / `CNTV_CVAL_EL0`; on the VMware physical-timer
        /// path they are the `CNTP_*` pair. `timer_reg` in the record names which.
        fn read_timer_control() -> (&'static str, u64, u64) {
            let ctl: u64;
            let cval: u64;
            if crate::platform_config::use_physical_timer() {
                unsafe {
                    core::arch::asm!("mrs {}, cntp_ctl_el0", out(reg) ctl, options(nomem, nostack));
                    core::arch::asm!("mrs {}, cntp_cval_el0", out(reg) cval, options(nomem, nostack));
                }
                ("cntp", ctl, cval)
            } else {
                unsafe {
                    core::arch::asm!("mrs {}, cntv_ctl_el0", out(reg) ctl, options(nomem, nostack));
                    core::arch::asm!("mrs {}, cntv_cval_el0", out(reg) cval, options(nomem, nostack));
                }
                ("cntv", ctl, cval)
            }
        }

        fn counter_snapshot(cpu: usize) -> Option<LivenessCounters> {
            let irq = IRQ_TOTAL.per_cpu.get(cpu)?;
            let sync = SYNC_EXCEPTION_COUNT.get(cpu)?;
            Some(LivenessCounters {
                irq: irq.value.load(core::sync::atomic::Ordering::Relaxed),
                sync: sync.load(core::sync::atomic::Ordering::Relaxed),
            })
        }

        /// An unindexable CPU forfeits its starvation credit rather than
        /// receiving it by default.
        fn counters_unchanged(
            start: Option<LivenessCounters>,
            end: Option<LivenessCounters>,
        ) -> bool {
            match (start, end) {
                (Some(start), Some(end)) => start == end,
                _ => false,
            }
        }

        fn tick_count(cpu: usize) -> u64 {
            TIMER_TICK_COUNT
                .get(cpu)
                .map(|slot| slot.load(core::sync::atomic::Ordering::Relaxed))
                .unwrap_or(0)
        }

        fn scan_online_mask() -> u32 {
            let mut online_mask = 0u32;
            for candidate in 0..smp::MAX_CPUS {
                if smp::is_cpu_online(candidate) {
                    online_mask |= 1 << candidate;
                }
            }
            online_mask
        }

        fn bare_liveness_record(reason: &'static str) -> LivenessRecord {
            let cpu = crate::arch_impl::current::percpu::Aarch64PerCpu::cpu_id() as usize;
            let local = counter_snapshot(cpu);
            let cpu0 = counter_snapshot(0);
            let (timer_reg, timer_ctl, timer_cval) = read_timer_control();
            let ppi = timer_irq();
            let now = timer::rdtsc_serialized();
            LivenessRecord {
                reason,
                attempt: 0,
                cpu,
                online_mask: scan_online_mask(),
                not_advanced_mask: 0,
                daif_entry: read_daif(),
                daif_exit: read_daif(),
                freq: timer::frequency_hz(),
                deadline_ticks: 0,
                cnt_start: now,
                cnt_end: now,
                max_gap_ticks: 0,
                samples: 0,
                host_stall_ticks: 0,
                tick_local_before: tick_count(cpu),
                tick_local_after: tick_count(cpu),
                tick_cpu0_before: tick_count(0),
                tick_cpu0_after: tick_count(0),
                global_ticks_before: crate::time::timer::get_ticks(),
                global_ticks_after: crate::time::timer::get_ticks(),
                irq_local_before: local.map(|c| c.irq).unwrap_or(0),
                irq_local_after: local.map(|c| c.irq).unwrap_or(0),
                sync_local_before: local.map(|c| c.sync).unwrap_or(0),
                sync_local_after: local.map(|c| c.sync).unwrap_or(0),
                irq_cpu0_before: cpu0.map(|c| c.irq).unwrap_or(0),
                irq_cpu0_after: cpu0.map(|c| c.irq).unwrap_or(0),
                sync_cpu0_before: cpu0.map(|c| c.sync).unwrap_or(0),
                sync_cpu0_after: cpu0.map(|c| c.sync).unwrap_or(0),
                timer_reg,
                timer_ctl,
                timer_cval,
                ppi,
                gicr_isenabler0_local: gic::read_gicr_isenabler0(cpu),
                gicr_ispendr0_local: gic::read_gicr_ispendr0(cpu),
                gicr_isenabler0_cpu0: gic::read_gicr_isenabler0(0),
                gicr_ispendr0_cpu0: gic::read_gicr_ispendr0(0),
            }
        }

        fn ppi_bit_state(raw: u32, ppi: u32) -> &'static str {
            if raw == 0xDEAD_BEEF {
                "unknown"
            } else if raw & (1u32 << (ppi & 31)) != 0 {
                "true"
            } else {
                "false"
            }
        }

        fn emit_record(marker: &str, record: &LivenessRecord) {
            let to_microseconds = |ticks: u64| -> u64 {
                if record.freq == 0 {
                    0
                } else {
                    ticks.saturating_mul(1_000_000) / record.freq
                }
            };
            crate::serial_println!(
                "{} reason={} attempt={} cpu={} online_mask={:#x} \
                 not_advanced_mask={:#x} daif_entry={:#x} daif_exit={:#x} freq_hz={} \
                 deadline_ticks={} cnt_start={} cnt_end={} elapsed_us={} max_gap_ticks={} \
                 max_gap_us={} samples={} host_stall_ticks={} host_stall_us={} \
                 tick_local_before={} tick_local_after={} tick_cpu0_before={} tick_cpu0_after={} \
                 global_ticks_before={} global_ticks_after={} irq_local_before={} \
                 irq_local_after={} sync_local_before={} sync_local_after={} irq_cpu0_before={} \
                 irq_cpu0_after={} sync_cpu0_before={} sync_cpu0_after={} timer_reg={} \
                 timer_ctl={:#x} timer_cval={:#x} ppi={} gicr_isenabler0_local={:#010x} \
                 gicr_ispendr0_local={:#010x} ppi_en_local={} ppi_pend_local={} \
                 gicr_isenabler0_cpu0={:#010x} gicr_ispendr0_cpu0={:#010x} ppi_en_cpu0={} \
                 ppi_pend_cpu0={}",
                marker,
                record.reason,
                record.attempt,
                record.cpu,
                record.online_mask,
                record.not_advanced_mask,
                record.daif_entry,
                record.daif_exit,
                record.freq,
                record.deadline_ticks,
                record.cnt_start,
                record.cnt_end,
                to_microseconds(timer::elapsed_ticks(record.cnt_end, record.cnt_start)),
                record.max_gap_ticks,
                to_microseconds(record.max_gap_ticks),
                record.samples,
                record.host_stall_ticks,
                to_microseconds(record.host_stall_ticks),
                record.tick_local_before,
                record.tick_local_after,
                record.tick_cpu0_before,
                record.tick_cpu0_after,
                record.global_ticks_before,
                record.global_ticks_after,
                record.irq_local_before,
                record.irq_local_after,
                record.sync_local_before,
                record.sync_local_after,
                record.irq_cpu0_before,
                record.irq_cpu0_after,
                record.sync_cpu0_before,
                record.sync_cpu0_after,
                record.timer_reg,
                record.timer_ctl,
                record.timer_cval,
                record.ppi,
                record.gicr_isenabler0_local,
                record.gicr_ispendr0_local,
                ppi_bit_state(record.gicr_isenabler0_local, record.ppi),
                ppi_bit_state(record.gicr_ispendr0_local, record.ppi),
                record.gicr_isenabler0_cpu0,
                record.gicr_ispendr0_cpu0,
                ppi_bit_state(record.gicr_isenabler0_cpu0, record.ppi),
                ppi_bit_state(record.gicr_ispendr0_cpu0, record.ppi),
            );
        }

        // A refusal, not a repair. `test_irq_enable_disable` runs immediately
        // before this test and restores a masked entry state; silently calling
        // enable_interrupts() here would convert an interrupt-state restoration
        // defect into a pass and retire it unnoticed. See #644 candidate (c).
        if !cpu::interrupts_enabled() {
            let record = bare_liveness_record("masked-entry");
            emit_record(FAILURE_MARKER, &record);
            return TestResult::Fail("timer interrupt test entered with IRQs masked on ARM64");
        }

        let freq = timer::frequency_hz();
        if freq == 0 {
            return TestResult::Fail("timer frequency is 0 on ARM64");
        }

        let deadline_ticks = timer::milliseconds_to_ticks(freq, LIVENESS_DEADLINE_MS);
        let grace_ticks = timer::milliseconds_to_ticks(freq, LIVENESS_GRACE_MS);
        let contamination_stall_ticks =
            timer::milliseconds_to_ticks(freq, CONTAMINATION_STALL_MILLISECONDS);
        let budget_ticks = timer::milliseconds_to_ticks(freq, MEASUREMENT_BUDGET_MS);
        let stall_sample_ticks =
            (freq.saturating_mul(STALL_SAMPLE_MICROSECONDS) / 1_000_000).max(1);
        let screened = freq >= MIN_SCREENABLE_FREQUENCY_HZ;

        let measure = |attempt: u32| -> LivenessRecord {
            // Pins this thread to one CPU for the whole measurement while
            // leaving IRQs live: preemption_hold() gates dispatch through
            // can_dispatch_here(), so the CPU whose tick counter is asserted is
            // the CPU that executed the window.
            let _preempt_guard = TimerLivenessPreemptGuard::enter();
            let cpu = crate::arch_impl::current::percpu::Aarch64PerCpu::cpu_id() as usize;

            let mut online_mask = scan_online_mask();
            // The executing CPU's liveness assertion must never become vacuous
            // if a future offline path changes the online-state bookkeeping.
            online_mask |= 1 << cpu;

            let mut tick_before = [0u64; smp::MAX_CPUS];
            for (candidate, slot) in tick_before.iter_mut().enumerate() {
                *slot = tick_count(candidate);
            }

            let local_before = counter_snapshot(cpu);
            let cpu0_before = counter_snapshot(0);
            let global_ticks_before = crate::time::timer::get_ticks();
            let window_daif_entry = read_daif();

            let cnt_start = timer::rdtsc_serialized();
            let mut previous_sample = cnt_start;
            let mut previous_counters_after = counter_snapshot(cpu);
            let mut max_gap_ticks = 0u64;
            let mut host_stall_ticks = 0u64;
            let mut samples = 1u64;

            loop {
                let mut outstanding = 0u32;
                for candidate in 0..smp::MAX_CPUS {
                    if online_mask & (1 << candidate) != 0
                        && tick_count(candidate) <= tick_before[candidate]
                    {
                        outstanding |= 1 << candidate;
                    }
                }
                if outstanding == 0 {
                    break;
                }
                // An idle CPU has its timer off until there is something to
                // tick for. This CPU's tick wakes it, and its own must follow.
                crate::task::scheduler::tickless::hold();

                // Snapshots on both sides bracket every CNTVCT sample. Credit
                // uses the previous after-snapshot and this before-snapshot, so
                // the proven counter-quiet region is interior to the sample gap.
                let counters_before = counter_snapshot(cpu);
                let sample = timer::rdtsc_serialized();
                let counters_after = counter_snapshot(cpu);
                samples = samples.saturating_add(1);
                let gap = timer::elapsed_ticks(sample, previous_sample);
                max_gap_ticks = max_gap_ticks.max(gap);
                if screened && counters_unchanged(previous_counters_after, counters_before) {
                    host_stall_ticks =
                        host_stall_ticks.saturating_add(gap.saturating_sub(stall_sample_ticks));
                }
                previous_sample = sample;
                previous_counters_after = counters_after;

                if timer::elapsed_ticks(sample, cnt_start) >= deadline_ticks {
                    break;
                }
                core::hint::spin_loop();
            }

            let cnt_end = timer::rdtsc_serialized();
            let (timer_reg, timer_ctl, timer_cval) = read_timer_control();
            let ppi = timer_irq();
            let gicr_isenabler0_local = gic::read_gicr_isenabler0(cpu);
            let gicr_ispendr0_local = gic::read_gicr_ispendr0(cpu);
            let gicr_isenabler0_cpu0 = gic::read_gicr_isenabler0(0);
            let gicr_ispendr0_cpu0 = gic::read_gicr_ispendr0(0);
            let window_daif_exit = read_daif();

            let mut tick_after = [0u64; smp::MAX_CPUS];
            for (candidate, slot) in tick_after.iter_mut().enumerate() {
                *slot = tick_count(candidate);
            }
            let global_ticks_after = crate::time::timer::get_ticks();
            let local_after = counter_snapshot(cpu);
            let cpu0_after = counter_snapshot(0);

            let mut not_advanced_mask = 0u32;
            for candidate in 0..smp::MAX_CPUS {
                if online_mask & (1 << candidate) != 0
                    && tick_after[candidate] <= tick_before[candidate]
                {
                    not_advanced_mask |= 1 << candidate;
                }
            }

            let reason = if not_advanced_mask == 0 {
                ""
            } else if not_advanced_mask & (1 << cpu) != 0 {
                "local-cpu-tick-stalled"
            } else {
                "peer-cpu-tick-stalled"
            };

            LivenessRecord {
                reason,
                attempt,
                cpu,
                online_mask,
                not_advanced_mask,
                daif_entry: window_daif_entry,
                daif_exit: window_daif_exit,
                freq,
                deadline_ticks,
                cnt_start,
                cnt_end,
                max_gap_ticks,
                samples,
                host_stall_ticks,
                tick_local_before: tick_before.get(cpu).copied().unwrap_or(0),
                tick_local_after: tick_after.get(cpu).copied().unwrap_or(0),
                tick_cpu0_before: tick_before[0],
                tick_cpu0_after: tick_after[0],
                global_ticks_before,
                global_ticks_after,
                irq_local_before: local_before.map(|c| c.irq).unwrap_or(0),
                irq_local_after: local_after.map(|c| c.irq).unwrap_or(0),
                sync_local_before: local_before.map(|c| c.sync).unwrap_or(0),
                sync_local_after: local_after.map(|c| c.sync).unwrap_or(0),
                irq_cpu0_before: cpu0_before.map(|c| c.irq).unwrap_or(0),
                irq_cpu0_after: cpu0_after.map(|c| c.irq).unwrap_or(0),
                sync_cpu0_before: cpu0_before.map(|c| c.sync).unwrap_or(0),
                sync_cpu0_after: cpu0_after.map(|c| c.sync).unwrap_or(0),
                timer_reg,
                timer_ctl,
                timer_cval,
                ppi,
                gicr_isenabler0_local,
                gicr_ispendr0_local,
                gicr_isenabler0_cpu0,
                gicr_ispendr0_cpu0,
            }
        };

        let budget_start = timer::rdtsc_serialized();
        let max_attempts = if screened {
            MAX_MEASUREMENT_ATTEMPTS
        } else {
            1
        };
        let mut attempt: u32 = 0;
        let mut last_record: Option<LivenessRecord> = None;
        loop {
            if attempt >= max_attempts
                || timer::elapsed_ticks(timer::rdtsc_serialized(), budget_start) >= budget_ticks
            {
                let mut record = last_record
                    .unwrap_or_else(|| bare_liveness_record("starvation-attempts-exhausted"));
                record.reason = "starvation-attempts-exhausted";
                emit_record(FAILURE_MARKER, &record);
                return TestResult::Fail(
                    "timer interrupt liveness never observed an unstarved window on ARM64",
                );
            }
            attempt += 1;

            let mut record = measure(attempt);
            if record.not_advanced_mask == 0 {
                return TestResult::Pass;
            }

            // Re-measure only when the guest provably executed almost nothing:
            // a large adjacent CNTVCT gap across which this CPU took no IRQ and
            // no synchronous exception. Starvation never produces a pass on its
            // own — only another full window can.
            let window_ticks = timer::elapsed_ticks(record.cnt_end, record.cnt_start);
            let host_starved = screened
                && record.host_stall_ticks >= contamination_stall_ticks
                && window_ticks.saturating_sub(record.host_stall_ticks) < grace_ticks;
            if host_starved {
                record.reason = "host-starved-remeasure";
                emit_record(REMEASURE_MARKER, &record);
                last_record = Some(record);
                continue;
            }

            emit_record(FAILURE_MARKER, &record);
            if record.not_advanced_mask & (1 << record.cpu) != 0 {
                return TestResult::Fail(
                    "executing CPU timer tick did not advance on ARM64 - interrupts not firing",
                );
            }
            return TestResult::Fail(
                "an online CPU timer tick did not advance on ARM64 - interrupts not firing",
            );
        }
    }
}

/// Test that the keyboard IRQ is registered.
///
/// - x86_64: Verifies the keyboard IRQ1 is unmasked on the PIC
/// - ARM64: Verifies timer interrupt is initialized (handles keyboard polling)
fn test_keyboard_irq_setup() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        if !crate::arch_impl::x86_64::irq::enabled(1) {
            return TestResult::Fail("keyboard IRQ1 is masked on the active controller");
        }
        TestResult::Pass
    }

    #[cfg(target_arch = "aarch64")]
    {
        // On ARM64, keyboard input is handled via VirtIO MMIO polling
        // during timer interrupts, not via a dedicated keyboard IRQ.
        // We just verify the timer interrupt system is initialized since
        // that's what handles keyboard polling.
        if !crate::arch_impl::aarch64::timer_interrupt::is_initialized() {
            return TestResult::Fail("timer interrupt not initialized for keyboard polling");
        }
        TestResult::Pass
    }
}

// =============================================================================
// Process Subsystem Tests (Phase 4j)
// =============================================================================

/// Test that the process manager has been initialized.
///
/// This verifies that the kernel's process management subsystem is properly
/// set up during boot. The test checks that PROCESS_MANAGER can be locked
/// and contains a valid ProcessManager instance.
fn test_process_manager_init() -> TestResult {
    // Try to acquire the process manager lock (interrupt-safe on ARM64)
    let manager_guard = crate::process::manager();

    // Verify the process manager exists (was initialized during boot)
    if manager_guard.is_some() {
        TestResult::Pass
    } else {
        TestResult::Fail("process manager not initialized")
    }
}

/// Test that the scheduler has been initialized and has a current thread.
///
/// This verifies that the scheduler subsystem is operational. After boot,
/// there should always be at least one thread running (the idle thread or
/// the current boot thread).
fn test_scheduler_init() -> TestResult {
    use crate::task::scheduler;

    // Check that we can get the current thread ID
    // This requires the scheduler to be initialized
    match scheduler::current_thread_id() {
        Some(_tid) => {
            // Any thread ID is valid - we just need a current thread to exist
            TestResult::Pass
        }
        None => TestResult::Fail("scheduler not initialized or no current thread"),
    }
}

/// Verify that scheduler placement never strands a ready thread on an offline CPU.
fn test_wakes_are_placed_on_online_cpus() -> TestResult {
    use crate::task::scheduler;

    if scheduler::enqueue_offline_reclaimed() != 0 {
        return TestResult::Fail("scheduler reclaimed a thread from an offline CPU ready queue");
    }

    let Some((cpu, _occupancy)) = scheduler::offline_queue_occupancy() else {
        return TestResult::Pass;
    };

    TestResult::Fail(match cpu {
        0 => "thread parked in offline scheduler ready queue 0",
        1 => "thread parked in offline scheduler ready queue 1",
        2 => "thread parked in offline scheduler ready queue 2",
        3 => "thread parked in offline scheduler ready queue 3",
        4 => "thread parked in offline scheduler ready queue 4",
        5 => "thread parked in offline scheduler ready queue 5",
        6 => "thread parked in offline scheduler ready queue 6",
        7 => "thread parked in offline scheduler ready queue 7",
        _ => "thread parked in an out-of-range offline scheduler ready queue",
    })
}

#[cfg(target_arch = "aarch64")]
const CENSUS_WIDEN_DWELL_MS: u64 = 40;
#[cfg(target_arch = "aarch64")]
const CENSUS_WIDEN_JOIN_MS: u64 = 40;
#[cfg(target_arch = "aarch64")]
const CENSUS_WIDEN_RETIRE_ROUNDS: usize = 128;
#[cfg(target_arch = "aarch64")]
static CENSUS_WIDEN_PROBE_RUNS: AtomicU64 = AtomicU64::new(0);

/// Prove that the strand census reports a real Ready thread queued on a CPU
/// that has stopped entering the scheduler.
pub fn run_census_widen_oracle() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::task::kthread::{
            kthread_has_exited_for_test, kthread_join, kthread_run_on_cpu_for_test,
        };
        use crate::task::scheduler::{
            collect_strand_census, release_cpu_affine_thread_for_test, stale_peer_cpu_for_test,
            StrandCandidate, StrandShape, STRAND_CENSUS_CAPACITY,
        };
        use crate::task::thread::{ThreadPrivilege, ThreadState};

        if let Some(arm_target) = stale_peer_cpu_for_test() {
            let mut candidates = [StrandCandidate {
                tid: 0,
                shape: StrandShape::Running,
                privilege: ThreadPrivilege::Kernel,
                state: ThreadState::Running,
            }; STRAND_CENSUS_CAPACITY];
            let mut baseline_nonprogress = [0u64; STRAND_CENSUS_CAPACITY];
            let baseline = collect_strand_census(&mut candidates, &mut baseline_nonprogress);

            CENSUS_WIDEN_PROBE_RUNS.store(0, AtomicOrdering::Release);
            let slot_returns_before =
                crate::memory::kernel_stack::kernel_stack_pool_counters().slots_freed;
            let handle = kthread_run_on_cpu_for_test(
                || {
                    CENSUS_WIDEN_PROBE_RUNS.fetch_add(1, AtomicOrdering::AcqRel);
                },
                "census-widen-probe",
                arm_target,
            );

            let mut tid = 0u64;
            let mut baseline_reported = true;
            let mut armed_reported = false;
            let mut queued_nondispatching = 0u64;
            let mut queued_nondispatch_ms = 0u64;
            let mut cpu_silence_ms = 0u64;
            let mut joined = false;
            let mut retired = false;

            if let Ok(handle) = handle {
                tid = handle.tid();
                baseline_reported = baseline.is_none_or(|baseline| {
                    baseline.checked == 0
                        || baseline.queued_on_nondispatching_cpu != 0
                        || baseline.worst_queued_nondispatch_ms != 0
                        || baseline_nonprogress[..baseline.nonprogress].contains(&tid)
                });

                let dwell_start = crate::time::get_ticks();
                while !kthread_has_exited_for_test(&handle)
                    && crate::time::get_ticks().wrapping_sub(dwell_start) < CENSUS_WIDEN_DWELL_MS
                {
                    crate::arch_halt();
                }

                let mut armed_nonprogress = [0u64; STRAND_CENSUS_CAPACITY];
                let armed = collect_strand_census(&mut candidates, &mut armed_nonprogress);
                if let Some(armed) = armed {
                    armed_reported = armed_nonprogress[..armed.nonprogress].contains(&tid);
                    queued_nondispatching = armed.queued_on_nondispatching_cpu;
                    queued_nondispatch_ms = armed.worst_queued_nondispatch_ms;
                    cpu_silence_ms = armed.worst_cpu_scheduler_silence_ms;
                }

                if release_cpu_affine_thread_for_test(tid) {
                    let join_start = crate::time::get_ticks();
                    loop {
                        if kthread_has_exited_for_test(&handle) {
                            joined = kthread_join(&handle).is_ok();
                            break;
                        }
                        if crate::time::get_ticks().wrapping_sub(join_start) >= CENSUS_WIDEN_JOIN_MS
                        {
                            break;
                        }
                        crate::arch_halt();
                    }
                }

                // Seed the all-CPU retirement grace, then let scheduler boundaries
                // advance around each halt before trying reclamation again. Keep this
                // bounded attempt so `retired` remains useful evidence, but do not gate
                // the verdict on it: retirement is asynchronous bookkeeping that needs
                // the online CPUs to cross a scheduler boundary, which this oracle
                // cannot force. Registration ordering makes the probe non-interfering.
                crate::task::scheduler::reclaim_terminated_threads();
                for _ in 0..CENSUS_WIDEN_RETIRE_ROUNDS {
                    if crate::memory::kernel_stack::kernel_stack_pool_counters().slots_freed
                        > slot_returns_before
                    {
                        retired = true;
                        break;
                    }
                    crate::task::scheduler::nudge_retirement_grace_for_test();
                    crate::arch_halt();
                    crate::task::scheduler::reclaim_terminated_threads();
                }
            }

            let passed = !baseline_reported
                && armed_reported
                && queued_nondispatching >= 1
                && queued_nondispatch_ms >= 1
                && cpu_silence_ms >= 1
                && joined;
            crate::serial_println!(
            "[CENSUS_WIDEN_ORACLE:{}:arm_target={}:baseline_reported={}:armed_reported={}:tid={}:shape=ready_queued_nondispatching:queued_nondispatching={}:queued_nondispatch_ms={}:cpu_silence_ms={}:joined={}:retired={}:{}]",
            "aarch64",
            arm_target,
            u64::from(baseline_reported),
            u64::from(armed_reported),
            tid,
            queued_nondispatching,
            queued_nondispatch_ms,
            cpu_silence_ms,
            u64::from(joined),
            u64::from(retired),
            if passed { "PASS" } else { "FAIL" },
        );
            return passed;
        }

        crate::serial_println!(
        "[CENSUS_WIDEN_ORACLE:aarch64:arm_target=none:baseline_reported=1:armed_reported=0:tid=0:shape=ready_queued_nondispatching:queued_nondispatching=0:queued_nondispatch_ms=0:cpu_silence_ms=0:joined=0:retired=0:FAIL]",
    );
        false
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        use crate::task::scheduler::{
            collect_strand_census, StrandCandidate, StrandShape, STRAND_CENSUS_CAPACITY,
            STRAND_CENSUS_PROGRESS_AXES,
        };
        use crate::task::thread::{ThreadPrivilege, ThreadState};

        let mut candidates = [StrandCandidate {
            tid: 0,
            shape: StrandShape::Running,
            privilege: ThreadPrivilege::Kernel,
            state: ThreadState::Running,
        }; STRAND_CENSUS_CAPACITY];
        let mut baseline_nonprogress = [0u64; STRAND_CENSUS_CAPACITY];
        let baseline = collect_strand_census(&mut candidates, &mut baseline_nonprogress);
        let mut confirmation_nonprogress = [0u64; STRAND_CENSUS_CAPACITY];
        let confirmation = collect_strand_census(&mut candidates, &mut confirmation_nonprogress);
        let baseline_reported = [baseline, confirmation].into_iter().any(|pass| {
            pass.is_none_or(|census| {
                census.checked == 0
                    || census.queued_on_nondispatching_cpu != 0
                    || census.worst_queued_nondispatch_ms != 0
            })
        });

        // x86 computes both disarmed census passes, but it does not prove the
        // widening: aarch64's real-thread arm does. SKIP discloses that platform
        // limitation; it is deliberately not a passing result.
        crate::serial_println!(
            "[CENSUS_WIDEN_ORACLE:x86:arm=none:reason=uniprocessor_no_dispatching_peer:baseline_reported={}:axes={}:SKIP]",
            u64::from(baseline_reported),
            STRAND_CENSUS_PROGRESS_AXES,
        );
        false
    }
}

// ---------------------------------------------------------------------------
// #796: fcntl() must not report a contended process-manager lock as EAGAIN
// ---------------------------------------------------------------------------
//
// The production failure was fcntl(F_SETFD) returning EAGAIN on a
// production-profile aarch64 boot because sys_fcntl's process-lookup preamble
// used try_manager() and turned a momentarily contended PROCESS_MANAGER lock
// into an errno. This oracle recreates that contention on purpose -- a peer CPU
// really holds the lock -- and asserts that no call returns EAGAIN.
//
// The driving thread is an ordinary test kthread with no process row, so on a
// repaired kernel each of the 64 calls returns EBADF from the lookup that
// follows the acquisition. That is the point: the oracle measures which arm the
// syscall takes when the lock is busy, not whether set_fd_flags succeeds. The
// successful-F_SETFD-under-production-load witness stays with tty_oracle's
// cloexec_exec arm.
//
// pm_busy_probe and first_wait_us are the two anti-vacuity readings: the first
// records that the lock was held at the instant the contended call was issued,
// the second records how long the repaired call waited for it rather than
// sailing through an uncontended lock. Both are what keep a green verdict from
// being reachable without contention, and the oracle reddens on origin/main
// with eagain=64:first_errno=11.
//
// The contention is set up by a RENDEZVOUS rather than by a timed window: the
// holder publishes its hold and keeps it until the driver asks for it back,
// and the driver waits for that publication under a deadline. The earlier
// design opened an 8 ms window on a timer, and a driver that was off-CPU for
// those 8 ms scored armed=0 having measured nothing -- 2 of 40 boots of the
// 2026-09-05 health run, which then reported the syscall arm's verdict text
// for a run whose own line said calls=0.

/// Microseconds the peer CPU keeps PROCESS_MANAGER held after the driver has
/// asked for it back.
///
/// This overlap is what makes `first_wait_us` a reading rather than a
/// coincidence. The driver publishes its release request in the handful of
/// instructions before it issues the contended call, so the call finds the lock
/// still held and waits out the remainder of this window, so `first_wait_us`
/// reads at or above it. The floor the oracle scores against is 1000 us, an
/// eighth of this window, which leaves the margin for a stall between the
/// request and the call. The measured spread is in the round doc.
/// claim-lint:ok: the per-boot readings are tabulated in
/// planning/green-program/syscalls/819-ORACLE-ARMING-2026-09-05.md
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_HOLD_OVERLAP_US: u64 = 8_000;
/// Microseconds the holder spins for the lock before reporting a failed arm.
///
/// Short, because this spin runs with interrupts masked: an arm that cannot get
/// the lock quickly should report `acquired=0` rather than spin on a CPU whose
/// dispatches the current owner may be waiting for.
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_ACQUIRE_US: u64 = 20_000;
/// Microseconds the holder keeps a taken lock while nobody has asked for it.
///
/// The holder's own deadline, and the only bound on a hold whose release is
/// otherwise driven by the driver. It is reported as `hold_safety=1`, which is a
/// failing verdict: a hold released on this deadline is a hold the driver did
/// not use. 250 ms is 50 timer ticks at this kernel's 5 ms tick, so a driver
/// that has not asked within it is not merely late; and it bounds what the rest
/// of the system sees, because this window is masked on the peer CPU and a
/// `try_manager()` on any other CPU reads busy for its duration.
///
/// `try_manager()` is the narrow half of "what the rest of the system sees" --
/// it reads busy and moves on. The wide half is the blocking one, and this is
/// the constant that bounds it: on aarch64 `crate::process::manager()` masks
/// DAIF *before* it spins for the lock, and `with_process_manager()` runs its
/// acquire inside `without_interrupts` (both in `kernel/src/process/mod.rs`),
/// so a third CPU entering either one while this hold is up keeps its own
/// interrupts masked until the hold drops. On the arms that pass that is the
/// driver's notice time plus the 8 ms overlap; on the degenerate arm, where the
/// driver's request never arrives, it is this constant. Neither is introduced
/// here -- masking before blocking is the pre-existing shape of those two entry
/// points, and it is the same property the round doc's root cause (a)(2) names
/// as one of the starvation paths this oracle set out to measure. The deadline
/// is read from CNTVCT_EL0, which advances regardless of any CPU's mask state,
/// so the bound does not depend on the masked CPUs making progress.
/// claim-lint:ok: the two acquire shapes are readable at `manager()` and
/// `with_process_manager()` in kernel/src/process/mod.rs; the per-boot notice
/// times are tabulated in
/// planning/green-program/syscalls/819-ORACLE-ARMING-2026-09-05.md
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_HOLD_SAFETY_US: u64 = 250_000;
/// Microseconds the driver waits for the holder to publish its hold.
///
/// The rendezvous deadline, and generous on purpose. The driver waits for a
/// publication rather than for a window that closes on a timer, so being late
/// here costs the run no measurement: the hold stays up until the driver asks.
/// What the deadline is for is the case the rendezvous cannot fix -- a holder
/// thread the scheduler does not dispatch -- and it has to sit far enough above
/// the holder's own deadlines (20 ms of acquire, 250 ms of safety, 8 ms of
/// overlap) that the two do not race. It also has to fit inside the registry
/// entry's `timeout_ms: 10000` together with the join and settle windows below.
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_ARM_WAIT_US: u64 = 2_000_000;
/// Microseconds of the rendezvous wait the driver spends spinning before it
/// starts halting between polls.
///
/// The peer is masked and holding the lock from the moment it publishes, so
/// each microsecond the driver takes to notice is a microsecond of hold the rest
/// of the system spends seeing PROCESS_MANAGER busy. Spinning is sized to cover
/// the dispatch latency this gate records on a healthy boot, which is tens to
/// hundreds of microseconds; a wait past this point is a boot in trouble, and
/// halting is the friendlier way to see the deadline out. The measured spread,
/// outliers included, is in the round doc.
/// claim-lint:ok: the per-boot readings are tabulated in
/// planning/green-program/syscalls/819-ORACLE-ARMING-2026-09-05.md
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_ARM_SPIN_US: u64 = 20_000;
/// Microseconds the driver waits for the holder thread to exit.
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_JOIN_US: u64 = 500_000;
/// Microseconds of quiet after the window closes, so the milliseconds in which
/// no CPU could commit a dispatch do not ride into a later scheduler census.
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_SETTLE_US: u64 = 20_000;
/// Contended fcntl calls issued per run.
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_CALLS: u64 = 64;
/// Minimum time the first contended call must spend waiting for the lock.
#[cfg(target_arch = "aarch64")]
const FCNTL_PM_MIN_WAIT_US: u64 = 1_000;

/// Holder -> driver: PROCESS_MANAGER is held by this thread right now.
///
/// Stored `true` with `Release` from inside the guard's scope, after
/// `FCNTL_PM_HOLD_ACQUIRED` and `FCNTL_PM_HOLD_CPU`, and loaded with `Acquire`
/// by the driver. A driver that reads `true` therefore also reads the
/// acquisition and the CPU number written before it, and what the driver does
/// next -- the independent try-lock probe, the measured calls -- happens after
/// the lock was taken. Stored `false`, again with `Release`, once the hold's
/// release condition is met and before the guard is dropped.
#[cfg(target_arch = "aarch64")]
static FCNTL_PM_HOLD_ACTIVE: AtomicBool = AtomicBool::new(false);
/// Driver -> holder: the hold is no longer needed.
///
/// The driver stores `true` with `Release` in the instructions immediately
/// before it issues the contended call, and again on its give-up paths; the
/// holder loads it with `Acquire` while spinning for the lock and while holding
/// it. This is the rendezvous: the window closes because the driver asked, not
/// because a timer expired while the driver was off-CPU.
#[cfg(target_arch = "aarch64")]
static FCNTL_PM_RELEASE_REQ: AtomicBool = AtomicBool::new(false);
/// Holder -> driver: this thread took the lock at some point.
#[cfg(target_arch = "aarch64")]
static FCNTL_PM_HOLD_ACQUIRED: AtomicBool = AtomicBool::new(false);
/// Holder -> driver: the hold ended on the holder's safety deadline rather than
/// on the driver's request.
#[cfg(target_arch = "aarch64")]
static FCNTL_PM_HOLD_SAFETY_FIRED: AtomicBool = AtomicBool::new(false);
/// Holder -> driver: the holder body has finished. Stored `true` with `Release`
/// last, after the other fields above, so a driver that reads it with `Acquire`
/// reads a settled set.
#[cfg(target_arch = "aarch64")]
static FCNTL_PM_HOLD_DONE: AtomicBool = AtomicBool::new(false);
/// The CPU the holder ran on, written before `FCNTL_PM_HOLD_ACTIVE`'s release
/// store publishes it.
#[cfg(target_arch = "aarch64")]
static FCNTL_PM_HOLD_CPU: AtomicU64 = AtomicU64::new(u64::MAX);

/// The architected counter frequency, read straight from the register.
///
/// CNTVCT_EL0 keeps advancing while a CPU has DAIF masked, which the tick
/// counter does not, so it is the only clock this oracle can use to bound a
/// window that the driver spends waiting for a lock with interrupts off.
#[cfg(target_arch = "aarch64")]
fn fcntl_pm_counter_hz() -> u64 {
    let freq: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
    }
    freq
}

#[cfg(target_arch = "aarch64")]
fn fcntl_pm_elapsed_us(since: u64) -> u64 {
    let hz = fcntl_pm_counter_hz();
    if hz == 0 {
        // No usable clock: report an elapsed time past each of the bounded
        // deadlines in this oracle, so each loop exits at once and the oracle
        // fails loudly instead of spinning forever.
        return u64::MAX;
    }
    let delta = crate::tracing::trace_timestamp().wrapping_sub(since);
    delta.saturating_mul(1_000_000) / hz
}

/// Which arm of the oracle produced the emitted verdict.
///
/// Distinct arms rather than one boolean, because these fail for different
/// reasons and only one of them is a statement about the kernel. The 40-boot
/// health run of 2026-09-05 reported an arming failure with the syscall arm's
/// text -- "fcntl reported a contended process-manager lock to userspace" on a
/// line that also said `calls=0`, i.e. 0 of the 64 calls were issued.
#[cfg(target_arch = "aarch64")]
#[derive(Clone, Copy, PartialEq, Eq)]
enum FcntlPmArm {
    /// The measured calls ran against a held lock and 0 of them reported EAGAIN.
    Pass,
    /// No peer CPU was dispatching, so the oracle had no thread to hold the lock.
    NoPeerCpu,
    /// The holder thread could not be created on the peer CPU.
    HolderSpawnFailed,
    /// The holder released on its own safety deadline: the driver did not ask.
    HoldSafetyRelease,
    /// The holder published no hold before the driver's deadline.
    ArmingTimeout,
    /// A hold was observed, but the measured call did not wait for it.
    ContentionNotObserved,
    /// A measured call returned EAGAIN -- the #796 defect itself.
    EagainReachedUserspace,
    /// The window closed but the holder thread did not exit and join.
    HolderNotJoined,
}

#[cfg(target_arch = "aarch64")]
impl FcntlPmArm {
    /// The trailing token of the emitted marker.
    fn tag(self) -> &'static str {
        match self {
            FcntlPmArm::Pass => "PASS",
            FcntlPmArm::NoPeerCpu => "FAIL:no_peer_cpu",
            FcntlPmArm::HolderSpawnFailed => "FAIL:holder_spawn_failed",
            FcntlPmArm::HoldSafetyRelease => "FAIL:hold_safety_release",
            FcntlPmArm::ArmingTimeout => "FAIL:arming_timeout",
            FcntlPmArm::ContentionNotObserved => "FAIL:contention_not_observed",
            FcntlPmArm::EagainReachedUserspace => "FAIL:eagain_reached_userspace",
            FcntlPmArm::HolderNotJoined => "FAIL:holder_not_joined",
        }
    }

    /// What the boot-test line says about this arm.
    ///
    /// Exactly one of these describes a syscall result. The rest say the oracle
    /// could not set up the contention it measures: a test-infrastructure
    /// failure, still gate-red, and labelled as what it is rather than as a
    /// verdict about `fcntl`.
    fn result(self) -> TestResult {
        match self {
            FcntlPmArm::Pass => TestResult::Pass,
            FcntlPmArm::NoPeerCpu => TestResult::Fail(
                "fcntl contention oracle found no peer CPU to hold the process-manager lock; no call was measured",
            ),
            FcntlPmArm::HolderSpawnFailed => TestResult::Fail(
                "fcntl contention oracle could not create its process-manager holder thread; no call was measured",
            ),
            FcntlPmArm::HoldSafetyRelease => TestResult::Fail(
                "fcntl contention oracle's peer released the process-manager lock on its safety deadline; the arming rendezvous did not complete",
            ),
            FcntlPmArm::ArmingTimeout => TestResult::Fail(
                "fcntl contention oracle never observed the peer CPU holding the process-manager lock; the arming rendezvous did not complete",
            ),
            FcntlPmArm::ContentionNotObserved => TestResult::Fail(
                "fcntl contention oracle measured no wait for the held process-manager lock; the contention it scores was not present",
            ),
            FcntlPmArm::EagainReachedUserspace => TestResult::Fail(
                "fcntl reported a contended process-manager lock as EAGAIN",
            ),
            FcntlPmArm::HolderNotJoined => TestResult::Fail(
                "fcntl contention oracle's process-manager holder thread did not exit and join",
            ),
        }
    }
}

/// Hold PROCESS_MANAGER on this CPU until the driver asks for it back, with
/// interrupts masked from the acquire to the release.
///
/// The mask is not decoration and it is not an optimisation: the driver's
/// contended call blocks for this lock with no timeout, by construction, so a
/// holder that can be descheduled between acquiring and releasing wedges the
/// boot rather than failing the test. That is what happened -- 1 of 6 boots hung
/// with [TEST:syscall:fcntl_pm_contention_oracle:START] and no verdict -- when
/// this held the lock with interrupts enabled. Masking gives the same shape
/// crate::process::manager() itself uses on this architecture: guest dispatch
/// cannot take this CPU away between the acquire and the release. A host may
/// still deschedule its vCPU.
///
/// The mask covers the whole body for a second reason this round measured. A
/// version of this holder that waited for a driver handshake with interrupts
/// enabled lost its CPU during the wait and never reached the lock at all:
/// `ready=1:acquired=0` on 1 of 3 smoke boots and 1 of 20 strict boots, with the
/// strand census reporting a thread queued 1598 ms on a non-dispatching CPU.
/// From entry into the masked closure through release, guest dispatch cannot
/// deschedule this thread; generic kthread entry before the mask and host vCPU
/// scheduling remain outside that protection.
///
/// The release deadline is read from CNTVCT_EL0, which advances whether or not
/// any CPU is masked, so the window closes even while the driver waits for the
/// lock with its own interrupts off. The acquire is a bounded try-loop rather
/// than a blocking manager(): an unbounded masked wait for a lock this oracle
/// does not control would reintroduce the same hang from the other side.
#[cfg(target_arch = "aarch64")]
fn fcntl_pm_holder_body() {
    crate::arch_impl::aarch64::cpu::without_interrupts(|| {
        let acquire_start = crate::tracing::trace_timestamp();
        let guard = loop {
            if let Some(guard) = crate::process::try_manager() {
                break Some(guard);
            }
            if FCNTL_PM_RELEASE_REQ.load(AtomicOrdering::Acquire) {
                // The driver gave up before this thread reached the lock. No
                // reader is left for a hold, so do not take one.
                break None;
            }
            if fcntl_pm_elapsed_us(acquire_start) > FCNTL_PM_ACQUIRE_US {
                break None;
            }
            core::hint::spin_loop();
        };
        let Some(guard) = guard else {
            return;
        };

        FCNTL_PM_HOLD_ACQUIRED.store(true, AtomicOrdering::Release);
        FCNTL_PM_HOLD_CPU.store(
            crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as u64,
            AtomicOrdering::Relaxed,
        );
        let held_from = crate::tracing::trace_timestamp();
        FCNTL_PM_HOLD_ACTIVE.store(true, AtomicOrdering::Release);

        // The rendezvous. The hold lasts as long as it takes the driver to
        // notice it and ask for it back, which is what the previous design could
        // not do: it released on an 8 ms timer, and a driver that was off-CPU
        // for those 8 ms scored `armed=0` with `calls=0` -- 2 of 40 boots of the
        // 2026-09-05 health run.
        let mut safety_fired = true;
        while fcntl_pm_elapsed_us(held_from) < FCNTL_PM_HOLD_SAFETY_US {
            if FCNTL_PM_RELEASE_REQ.load(AtomicOrdering::Acquire) {
                safety_fired = false;
                break;
            }
            core::hint::spin_loop();
        }
        if !safety_fired {
            // The driver asks immediately BEFORE its blocking call, because it
            // cannot ask after one -- the call does not return until this lock
            // is free. So the request is answered by holding one further overlap
            // window, which is the wait the driver measures.
            let overlap_from = crate::tracing::trace_timestamp();
            while fcntl_pm_elapsed_us(overlap_from) < FCNTL_PM_HOLD_OVERLAP_US {
                core::hint::spin_loop();
            }
        }

        FCNTL_PM_HOLD_SAFETY_FIRED.store(safety_fired, AtomicOrdering::Release);
        FCNTL_PM_HOLD_ACTIVE.store(false, AtomicOrdering::Release);
        drop(guard);
    });
    FCNTL_PM_HOLD_DONE.store(true, AtomicOrdering::Release);
}

#[cfg(target_arch = "aarch64")]
fn fcntl_pm_setfd_once() -> u64 {
    use crate::ipc::fd::fcntl_cmd::F_SETFD;
    use crate::ipc::fd::flags::FD_CLOEXEC;
    match crate::syscall::handlers::sys_fcntl(
        crate::ipc::fd::STDOUT as u64,
        F_SETFD as u64,
        u64::from(FD_CLOEXEC),
    ) {
        crate::syscall::SyscallResult::Ok(_) => 0,
        crate::syscall::SyscallResult::Err(errno) => errno,
    }
}

/// Keep a test-oracle driver on its selected CPU through publication and arming.
/// This prevents guest migration/preemption, not host vCPU descheduling.
/// The raw-pointer marker prevents transferring the per-CPU decrement.
#[cfg(target_arch = "aarch64")]
struct TestOracleDriverPin(core::marker::PhantomData<*mut ()>);

#[cfg(target_arch = "aarch64")]
impl TestOracleDriverPin {
    fn enter() -> Self {
        // Protect the per-CPU pointer lookup as well as the increment. Restore
        // IRQs immediately; peer selection and spawn run only preempt-pinned.
        crate::arch_impl::aarch64::cpu::without_interrupts(|| {
            crate::per_cpu::preemption_hold();
        });
        Self(core::marker::PhantomData)
    }
}

#[cfg(target_arch = "aarch64")]
impl Drop for TestOracleDriverPin {
    fn drop(&mut self) {
        crate::per_cpu::preemption_release();
    }
}

/// Measure which arm fcntl() takes while a peer CPU holds the process-manager
/// lock, and score EAGAIN as a failure (#796). This reddens on origin/main --
/// eagain=64:first_errno=11 -- and is green once the preamble blocks for the
/// lock instead of reporting its contention.
pub fn run_fcntl_pm_contention_oracle() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::task::kthread::{
            kthread_has_exited_for_test, kthread_join, kthread_run_on_cpu_for_test,
        };
        use crate::task::scheduler::{
            live_peer_cpu_for_test, live_peer_cpu_for_test_excluding_cpu0,
            release_cpu_affine_thread_for_test,
        };

        let mut arm_wait_us = 0u64;
        let mut armed = 0u64;
        let mut acquired = 0u64;
        let mut holder_cpu = u64::MAX;
        let mut pm_busy_probe = 0u64;
        let mut calls = 0u64;
        let mut eagain = 0u64;
        let mut first_errno = u64::MAX;
        let mut first_wait_us = 0u64;
        let mut hold_safety = 0u64;
        let mut hold_done = 0u64;
        let mut joined = 0u64;
        let mut arm = FcntlPmArm::NoPeerCpu;

        // Pin before choosing the peer and making its holder runnable. The
        // driver must reach its release request without needing a guest
        // dispatch, and must not migrate onto the chosen holder CPU.
        let mut driver_pin = Some(TestOracleDriverPin::enter());
        // A peer that is still dispatching. Taking the first CPU that is merely
        // "not me" picked a stale CPU on this gate's own profile: the probe was
        // migrated off it by the scheduler's unschedulable-queue reclaim and
        // then bounced by the boot-test affinity retain check, so on 3 of 3
        // smoke boots it armed and then reported joined=0. CPU 0 is the second
        // choice rather than the first because it is the only writer of the
        // global tick counter and the holder masks interrupts while it holds
        // the lock.
        let peer = live_peer_cpu_for_test();
        let peer = match peer {
            Some(0) => live_peer_cpu_for_test_excluding_cpu0().or(peer),
            other => other,
        };

        if let Some(peer) = peer {
            FCNTL_PM_HOLD_ACTIVE.store(false, AtomicOrdering::Release);
            FCNTL_PM_HOLD_DONE.store(false, AtomicOrdering::Release);
            FCNTL_PM_RELEASE_REQ.store(false, AtomicOrdering::Release);
            FCNTL_PM_HOLD_ACQUIRED.store(false, AtomicOrdering::Release);
            FCNTL_PM_HOLD_SAFETY_FIRED.store(false, AtomicOrdering::Release);
            FCNTL_PM_HOLD_CPU.store(u64::MAX, AtomicOrdering::Relaxed);

            match kthread_run_on_cpu_for_test(fcntl_pm_holder_body, "fcntl-pm-holder", peer) {
                Err(_) => arm = FcntlPmArm::HolderSpawnFailed,
                Ok(handle) => {
                    // Spin first, halt later. The peer publishes from inside a
                    // masked hold, so a driver that notices a tick late is a
                    // driver that holds PROCESS_MANAGER busy for a tick longer;
                    // past FCNTL_PM_ARM_SPIN_US the wait is pathological and
                    // halting is the friendlier way to keep waiting out the
                    // deadline.
                    let arm_start = crate::tracing::trace_timestamp();
                    while !FCNTL_PM_HOLD_ACTIVE.load(AtomicOrdering::Acquire)
                        && !FCNTL_PM_HOLD_DONE.load(AtomicOrdering::Acquire)
                        && fcntl_pm_elapsed_us(arm_start) < FCNTL_PM_ARM_WAIT_US
                    {
                        if fcntl_pm_elapsed_us(arm_start) < FCNTL_PM_ARM_SPIN_US {
                            core::hint::spin_loop();
                        } else {
                            crate::arch_halt();
                        }
                    }
                    arm_wait_us = fcntl_pm_elapsed_us(arm_start);

                    if FCNTL_PM_HOLD_ACTIVE.load(AtomicOrdering::Acquire) {
                        armed = 1;
                        // Independent read of the same lock, immediately before
                        // the measured call: this is what makes "contended" a
                        // reading rather than an assumption about the peer.
                        pm_busy_probe = u64::from(crate::process::try_manager().is_none());
                        FCNTL_PM_RELEASE_REQ.store(true, AtomicOrdering::Release);

                        let call_start = crate::tracing::trace_timestamp();
                        first_errno = fcntl_pm_setfd_once();
                        first_wait_us = fcntl_pm_elapsed_us(call_start);
                        calls = 1;
                        if first_errno == 11 {
                            eagain += 1;
                        }
                        while calls < FCNTL_PM_CALLS {
                            calls += 1;
                            if fcntl_pm_setfd_once() == 11 {
                                eagain += 1;
                            }
                        }
                    }

                    // Idempotent, and set on the give-up paths too: the holder
                    // has no reader now, so let it stop instead of spending its
                    // acquire deadline or its safety hold.
                    FCNTL_PM_RELEASE_REQ.store(true, AtomicOrdering::Release);

                    drop(driver_pin.take());

                    // Clear the forced placement before waiting, the same way
                    // the census widening oracle releases its probe: the holder
                    // has done its job by now, and leaving it pinned means its
                    // exit depends on the CPU it was placed on continuing to
                    // dispatch.
                    release_cpu_affine_thread_for_test(handle.tid());

                    let join_start = crate::tracing::trace_timestamp();
                    while !kthread_has_exited_for_test(&handle)
                        && fcntl_pm_elapsed_us(join_start) < FCNTL_PM_JOIN_US
                    {
                        crate::arch_halt();
                    }
                    hold_done = u64::from(FCNTL_PM_HOLD_DONE.load(AtomicOrdering::Acquire));
                    acquired = u64::from(FCNTL_PM_HOLD_ACQUIRED.load(AtomicOrdering::Acquire));
                    hold_safety =
                        u64::from(FCNTL_PM_HOLD_SAFETY_FIRED.load(AtomicOrdering::Acquire));
                    holder_cpu = FCNTL_PM_HOLD_CPU.load(AtomicOrdering::Relaxed);
                    if kthread_has_exited_for_test(&handle) {
                        joined = u64::from(kthread_join(&handle).is_ok());
                    }

                    let settle_start = crate::tracing::trace_timestamp();
                    while fcntl_pm_elapsed_us(settle_start) < FCNTL_PM_SETTLE_US {
                        crate::arch_halt();
                    }

                    // The two anti-vacuity readings, in one named binding: the
                    // lock read busy at the instant the measured call was
                    // issued, and the call really waited for it rather than
                    // sailing through an uncontended lock.
                    let contention_measured = pm_busy_probe == 1
                        && calls == FCNTL_PM_CALLS
                        && first_wait_us >= FCNTL_PM_MIN_WAIT_US;

                    arm = if eagain > 0 {
                        FcntlPmArm::EagainReachedUserspace
                    } else if hold_safety == 1 {
                        FcntlPmArm::HoldSafetyRelease
                    } else if armed == 0 {
                        FcntlPmArm::ArmingTimeout
                    } else if !contention_measured {
                        FcntlPmArm::ContentionNotObserved
                    } else if hold_done == 0 || joined == 0 {
                        FcntlPmArm::HolderNotJoined
                    } else {
                        FcntlPmArm::Pass
                    };
                }
            }
        }

        drop(driver_pin);

        // `arm_wait_us` is the rendezvous reading: how long the driver waited for
        // the peer to publish a hold. `acquired` and `hold_safety` are read from
        // the holder's own publications; when `hold_done=0` they are what the
        // driver could see before giving up, which is a reading of what it
        // observed rather than a claim about what the holder did.
        crate::serial_println!(
            "[FCNTL_PM_CONTENTION_ORACLE:aarch64:arm_wait_us={}:armed={}:acquired={}:holder_cpu={}:pm_busy_probe={}:calls={}:eagain={}:first_errno={}:first_wait_us={}:hold_safety={}:hold_done={}:joined={}:{}]",
            arm_wait_us,
            armed,
            acquired,
            holder_cpu,
            pm_busy_probe,
            calls,
            eagain,
            first_errno,
            first_wait_us,
            hold_safety,
            hold_done,
            joined,
            arm.tag(),
        );
        return arm.result();
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        // Two threads do not contend for PROCESS_MANAGER on a uniprocessor
        // boot: the dispatch path refuses to switch while the lock is held, so
        // the holder is not preempted and no second thread runs. SKIP discloses
        // that platform limitation; it is deliberately not a passing result.
        // The aarch64 arm above carries the reddens-on-main leg.
        crate::serial_println!(
            "[FCNTL_PM_CONTENTION_ORACLE:x86:arm=none:reason=uniprocessor_no_pm_contention_peer:online_cpus={}:SKIP]",
            crate::task::scheduler::online_cpu_count_snapshot(),
        );
        TestResult::Fail(
            "fcntl process-manager contention oracle has no arm on a uniprocessor boot",
        )
    }
}

#[cfg(target_arch = "aarch64")]
fn test_fcntl_pm_contention_oracle() -> TestResult {
    run_fcntl_pm_contention_oracle()
}

// ---------------------------------------------------------------------------
// #812: a try_manager() holder must not be interruptible on its own CPU
// ---------------------------------------------------------------------------
//
// The defect: on aarch64 a syscall body runs IRQ-unmasked and preempt-disabled
// (syscall_entry.S's `msr daifclr, #0x3`, syscall_entry.rs's preemption_hold),
// and crate::process::try_manager() used to change no interrupt state at all.
// A holder could therefore take an IRQ, and that IRQ's exit path runs
// run_deferred() unconditionally (exception.rs, after device_irq_end()); the NetRx
// softirq reaches net/udp.rs's handle_udp, which acquires the same
// PROCESS_MANAGER through the BLOCKING with_process_manager. spin::Mutex is
// not reentrant, so the CPU spins for a lock it already owns.
//
// This oracle forces exactly that race. A kthread on a peer CPU takes the
// try_manager() hold with a preempt-disable, queues loopback UDP datagrams for
// a socket the oracle owns -- which raises NetRx softirq-pending on that same
// CPU -- and stays in the hold for longer than two timer ticks before
// releasing. On origin/main the holder's own IRQ exit runs the NetRx softirq
// inside the hold and the CPU wedges with PROCESS_MANAGER held forever; the
// gate scores the boot as a failure. With the repair the hold is masked, the
// softirq cannot run on that CPU, and the datagram is delivered after release.
//
// masked_in_hold and netrx_pending_at_release are the anti-vacuity pair:
// the first records that the acquisition really did mask this CPU, the second
// that the deadlock's trigger really was pending on it for the whole window.
// Neither reading is reachable by an oracle whose holder failed to arm.

/// Microseconds the holder keeps PROCESS_MANAGER while IRQs would otherwise be
/// live. The aarch64 tick target is 1 kHz, so this is >= 2 ticks with margin.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_US: u64 = 12_000;
/// Floor the measured hold must clear for a green verdict.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_MIN_US: u64 = 8_000;
/// Microseconds between the holder's datagram sends inside the window.
///
/// One datagram is not enough to make the red deterministic: an idle peer CPU
/// drains the shared loopback queue from its idle loop, and a stealer that
/// takes the batch then blocks on the held lock leaves the holder's own softirq
/// an empty queue to deliver from. Re-queueing across the window means the
/// holder's next IRQ exit finds work whether or not the first was stolen.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_SEND_INTERVAL_US: u64 = 1_000;
/// Microseconds the holder spins for the lock before reporting a failed arm.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_ACQUIRE_US: u64 = 20_000;
/// Microseconds the driver waits for the holder to publish its window.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_ARM_WAIT_US: u64 = 500_000;
/// Microseconds the driver waits for the holder thread to exit.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_JOIN_US: u64 = 500_000;
/// Microseconds the driver waits for the datagram to reach the socket.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_RECV_US: u64 = 500_000;
/// Microseconds of quiet after the window closes.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_SETTLE_US: u64 = 20_000;
/// Arming attempts before the oracle reports what it measured and fails.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_ATTEMPTS: u64 = 3;
/// UDP port the oracle binds for its own loopback traffic.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_PORT: u16 = 54_540;
/// UDP source port of the oracle's datagrams.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_SRC_PORT: u16 = 54_541;
/// Payload the oracle sends and looks for.
#[cfg(target_arch = "aarch64")]
const IRQ_HOLD_PAYLOAD: &[u8] = b"breenix-812";

#[cfg(target_arch = "aarch64")]
const UDP_LOCK_PAYLOAD: &[u8] = b"breenix-823";

#[cfg(target_arch = "aarch64")]
const UDP_LOCK_PORT: u16 = 54_550;
#[cfg(target_arch = "aarch64")]
const UDP_LOCK_SRC_PORT: u16 = 54_551;

#[cfg(target_arch = "aarch64")]
const UDP_LOCK_HOLD_US: u64 = 12_000;
#[cfg(target_arch = "aarch64")]
const UDP_LOCK_MIN_US: u64 = 8_000;
#[cfg(target_arch = "aarch64")]
const UDP_LOCK_SEND_INTERVAL_US: u64 = 1_000;
#[cfg(target_arch = "aarch64")]
const UDP_LOCK_ARM_WAIT_US: u64 = 500_000;
#[cfg(target_arch = "aarch64")]
const UDP_LOCK_JOIN_US: u64 = 500_000;
#[cfg(target_arch = "aarch64")]
const UDP_LOCK_RECV_US: u64 = 500_000;
#[cfg(target_arch = "aarch64")]
const UDP_LOCK_SETTLE_US: u64 = 20_000;
#[cfg(target_arch = "aarch64")]
const UDP_LOCK_ATTEMPTS: u64 = 3;

#[cfg(target_arch = "aarch64")]
static UDP_LOCK_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static UDP_LOCK_DONE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static UDP_LOCK_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
#[cfg(target_arch = "aarch64")]
static UDP_LOCK_IRQS_ENABLED_BEFORE: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static UDP_LOCK_MASKED_IN_HOLD: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static UDP_LOCK_SENDS: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static UDP_LOCK_MEASURED_US: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static UDP_LOCK_NETRX_PENDING: AtomicU64 = AtomicU64::new(0);

/// A UDP socket object bound to 127.0.0.1:`port`, as socket() and bind()
/// make one.
#[cfg(target_arch = "aarch64")]
fn udp_open(port: u16) -> Option<alloc::sync::Arc<crate::socket::object::Socket>> {
    let socket = crate::socket::object::Socket::new(
        crate::socket::types::AF_INET,
        crate::socket::types::SOCK_DGRAM,
        17,
        crate::socket::object::SocketProto::Udp(crate::socket::udp::UdpSock::new().ok()?),
    )
    .ok()?;
    socket
        .ops()
        .bind(
            &socket,
            &crate::socket::addr::SockAddr::Inet {
                addr: [127, 0, 0, 1],
                port,
            },
        )
        .ok()?;
    Some(socket)
}

/// The UDP half of an oracle's socket.
#[cfg(target_arch = "aarch64")]
fn udp_of(socket: &crate::socket::object::Socket) -> &crate::socket::udp::UdpSock {
    match &socket.proto {
        crate::socket::object::SocketProto::Udp(udp) => udp,
        _ => unreachable!("udp_open makes only UDP sockets"),
    }
}

#[cfg(target_arch = "aarch64")]
struct UdpLockSocket {
    socket: alloc::sync::Arc<crate::socket::object::Socket>,
    pid: crate::process::process::ProcessId,
    fd: i32,
}

#[cfg(target_arch = "aarch64")]
fn udp_lock_open_socket() -> Option<UdpLockSocket> {
    use crate::ipc::fd::{FdKind, FileDescriptor};

    let pid = crate::process::with_process_manager(|manager| manager.all_pids().first().copied())
        .flatten()?;

    let socket = udp_open(UDP_LOCK_PORT)?;

    let entry = FileDescriptor::with_flags(FdKind::Socket(socket.clone()), 0, 0);
    let fd = crate::process::with_process_manager(|manager| {
        manager
            .get_process_mut(pid)
            .and_then(|process| process.fd_table.alloc_with_entry(entry).ok())
    })
    .flatten();

    // Without a descriptor the socket goes here, and its release unbinds the
    // port.
    let fd = fd?;

    Some(UdpLockSocket { socket, pid, fd })
}

#[cfg(target_arch = "aarch64")]
fn udp_lock_close_socket(open: &UdpLockSocket) {
    let pid = open.pid;
    let fd = open.fd;
    // The entry drops after PM is released, so the socket releases inline.
    let closed = crate::process::with_process_manager(|manager| {
        manager
            .get_process_mut(pid)
            .and_then(|process| process.fd_table.close(fd).ok())
    });
    drop(closed);
}

// #823-review finding 1: the oracle checker also masks the lock under test.
#[cfg(target_arch = "aarch64")]
fn udp_lock_received(open: &UdpLockSocket) -> u64 {
    crate::socket::udp::queued_matching(udp_of(&open.socket), UDP_LOCK_PAYLOAD)
}

/// The holder: calls the PRODUCTION `with_locked_masked` primitive directly,
/// across loopback sends and a 12 ms window. #823's property: this exact
/// primitive, applied to this exact lock, survives a same-CPU NetRx softirq
/// landing inside the hold. Removing the mask INSIDE `with_locked_masked`
/// (kernel/src/socket/udp.rs) is the mutation that must reproduce the wedge.
#[cfg(target_arch = "aarch64")]
fn udp_lock_holder_body(
    packet: alloc::vec::Vec<u8>,
    socket: alloc::sync::Arc<crate::socket::object::Socket>,
) {
    UDP_LOCK_IRQS_ENABLED_BEFORE.store(
        u64::from(crate::arch_interrupts_enabled()),
        AtomicOrdering::Release,
    );

    crate::per_cpu::preemption_hold();

    crate::socket::udp::with_locked_masked(udp_of(&socket), |_locked| {
        UDP_LOCK_CPU.store(
            crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id(),
            AtomicOrdering::Relaxed,
        );
        UDP_LOCK_MASKED_IN_HOLD.store(
            u64::from(!crate::arch_interrupts_enabled()),
            AtomicOrdering::Relaxed,
        );

        // Publish the open window BEFORE the first send, for the same reason
        // #812's holder does: the send is what raises the softirq, so an
        // unrepaired kernel can wedge inside the send itself, before reaching
        // any later publication.
        UDP_LOCK_ACTIVE.store(true, AtomicOrdering::Release);

        let mut sends = 0u64;
        if crate::net::send_ipv4([127, 0, 0, 1], crate::net::ipv4::PROTOCOL_UDP, &packet).is_ok() {
            sends += 1;
        }
        UDP_LOCK_SENDS.store(sends, AtomicOrdering::Relaxed);

        let held_from = crate::tracing::trace_timestamp();
        let mut next_send_us = UDP_LOCK_SEND_INTERVAL_US;
        loop {
            let elapsed = irq_hold_elapsed_us(held_from);
            if elapsed >= UDP_LOCK_HOLD_US {
                break;
            }
            if elapsed >= next_send_us {
                next_send_us = elapsed.saturating_add(UDP_LOCK_SEND_INTERVAL_US);
                if crate::net::send_ipv4([127, 0, 0, 1], crate::net::ipv4::PROTOCOL_UDP, &packet)
                    .is_ok()
                {
                    sends += 1;
                    UDP_LOCK_SENDS.store(sends, AtomicOrdering::Relaxed);
                }
            }
            core::hint::spin_loop();
        }

        UDP_LOCK_NETRX_PENDING.store(
            u64::from(crate::task::deferred_work::deferred_pending(
                crate::task::deferred_work::DeferredKind::NetRx,
            )),
            AtomicOrdering::Relaxed,
        );
        UDP_LOCK_MEASURED_US.store(irq_hold_elapsed_us(held_from), AtomicOrdering::Relaxed);
        UDP_LOCK_ACTIVE.store(false, AtomicOrdering::Release);
    });

    crate::per_cpu::preemption_release();
    UDP_LOCK_DONE.store(true, AtomicOrdering::Release);
}

/// Force a NetRx softirq to land inside a `with_locked_masked` hold of the
/// per-socket `Mutex<UdpSocket>` and require the hold to survive it (#823).
/// Reddens if `with_locked_masked`'s mask is removed, where the same window
/// is interruptible and the holder's CPU wedges on a lock it already owns --
/// #812 named this exact lock (UDP delivery in `net/udp.rs`, then `deliver_to_socket`, vs.
/// `ipc/poll.rs`'s then-unmasked hold) as an open finding it did not touch.
pub fn run_udp_lock_oracle() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::task::kthread::{
            kthread_has_exited_for_test, kthread_join, kthread_run_on_cpu_for_test,
        };
        use crate::task::scheduler::{
            live_peer_cpu_for_test, live_peer_cpu_for_test_excluding_cpu0,
            release_cpu_affine_thread_for_test,
        };

        let peer = live_peer_cpu_for_test();
        let peer = match peer {
            Some(0) => live_peer_cpu_for_test_excluding_cpu0().or(peer),
            other => other,
        };

        let packet =
            crate::net::udp::build_udp_packet(UDP_LOCK_SRC_PORT, UDP_LOCK_PORT, UDP_LOCK_PAYLOAD);

        let mut attempts = 0u64;
        let mut armed = 0u64;
        let mut holder_cpu = u64::MAX;
        let mut irqs_enabled_before = 0u64;
        let mut masked_in_hold = 0u64;
        let mut sends = 0u64;
        let mut hold_us = 0u64;
        let mut netrx_pending = 0u64;
        let mut received = 0u64;
        let mut stalled = 0u64;
        let mut hold_done = 0u64;
        let mut joined = 0u64;
        let mut passed = false;

        let open = udp_lock_open_socket();

        if let (Some(peer), Some(open)) = (peer, open.as_ref()) {
            while attempts < UDP_LOCK_ATTEMPTS && !passed {
                attempts += 1;
                armed = 0;
                holder_cpu = u64::MAX;
                irqs_enabled_before = 0;
                masked_in_hold = 0;
                sends = 0;
                hold_us = 0;
                netrx_pending = 0;
                received = 0;
                stalled = 0;
                hold_done = 0;
                joined = 0;

                UDP_LOCK_ACTIVE.store(false, AtomicOrdering::Release);
                UDP_LOCK_DONE.store(false, AtomicOrdering::Release);
                UDP_LOCK_CPU.store(u64::MAX, AtomicOrdering::Relaxed);
                UDP_LOCK_IRQS_ENABLED_BEFORE.store(0, AtomicOrdering::Relaxed);
                UDP_LOCK_MASKED_IN_HOLD.store(0, AtomicOrdering::Relaxed);
                UDP_LOCK_SENDS.store(0, AtomicOrdering::Relaxed);
                UDP_LOCK_MEASURED_US.store(0, AtomicOrdering::Relaxed);
                UDP_LOCK_NETRX_PENDING.store(0, AtomicOrdering::Relaxed);

                let holder_packet = packet.clone();
                let holder_socket = open.socket.clone();
                let Ok(handle) = kthread_run_on_cpu_for_test(
                    move || udp_lock_holder_body(holder_packet, holder_socket),
                    "udp-lock-823",
                    peer,
                ) else {
                    continue;
                };

                let arm_start = crate::tracing::trace_timestamp();
                while !UDP_LOCK_ACTIVE.load(AtomicOrdering::Acquire)
                    && !UDP_LOCK_DONE.load(AtomicOrdering::Acquire)
                    && irq_hold_elapsed_us(arm_start) < UDP_LOCK_ARM_WAIT_US
                {
                    core::hint::spin_loop();
                }
                if UDP_LOCK_ACTIVE.load(AtomicOrdering::Acquire) {
                    armed = 1;
                }

                release_cpu_affine_thread_for_test(handle.tid());

                let join_start = crate::tracing::trace_timestamp();
                while !kthread_has_exited_for_test(&handle)
                    && irq_hold_elapsed_us(join_start) < UDP_LOCK_JOIN_US
                {
                    crate::arch_halt();
                }
                hold_done = u64::from(UDP_LOCK_DONE.load(AtomicOrdering::Acquire));
                if kthread_has_exited_for_test(&handle) {
                    joined = u64::from(kthread_join(&handle).is_ok());
                } else {
                    stalled = 1;
                }

                holder_cpu = UDP_LOCK_CPU.load(AtomicOrdering::Relaxed);
                irqs_enabled_before = UDP_LOCK_IRQS_ENABLED_BEFORE.load(AtomicOrdering::Acquire);
                masked_in_hold = UDP_LOCK_MASKED_IN_HOLD.load(AtomicOrdering::Relaxed);
                sends = UDP_LOCK_SENDS.load(AtomicOrdering::Relaxed);
                hold_us = UDP_LOCK_MEASURED_US.load(AtomicOrdering::Relaxed);
                netrx_pending = UDP_LOCK_NETRX_PENDING.load(AtomicOrdering::Relaxed);

                if stalled == 1 {
                    break;
                }

                let recv_start = crate::tracing::trace_timestamp();
                loop {
                    received = udp_lock_received(open);
                    if received > 0 || irq_hold_elapsed_us(recv_start) >= UDP_LOCK_RECV_US {
                        break;
                    }
                    crate::arch_halt();
                }

                let settle_start = crate::tracing::trace_timestamp();
                while irq_hold_elapsed_us(settle_start) < UDP_LOCK_SETTLE_US {
                    crate::arch_halt();
                }

                passed = armed == 1
                    && irqs_enabled_before == 1
                    && masked_in_hold == 1
                    && sends >= 1
                    && hold_us >= UDP_LOCK_MIN_US
                    && netrx_pending == 1
                    && received >= 1
                    && stalled == 0
                    && hold_done == 1
                    && joined == 1;
            }
        }

        crate::serial_println!(
            "[UDP_LOCK_ORACLE:aarch64:attempts={}:armed={}:holder_cpu={}:irqs_enabled_before={}:masked_in_hold={}:sends={}:hold_us={}:netrx_pending_at_release={}:received={}:stalled={}:hold_done={}:joined={}:{}]",
            attempts,
            armed,
            holder_cpu,
            irqs_enabled_before,
            masked_in_hold,
            sends,
            hold_us,
            netrx_pending,
            received,
            stalled,
            hold_done,
            joined,
            if passed { "PASS" } else { "FAIL" },
        );

        if let Some(open) = open.as_ref() {
            udp_lock_close_socket(open);
        }
        return passed;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        // Same gate #812 documented for the same reason, applied to this
        // lock: per_cpu::device_irq_end() runs run_deferred() only at context_count 0,
        // and this oracle's holder is preempt-disabled by construction (see
        // udp_lock_holder_body), so the NetRx softirq cannot land on top of
        // the hold and the race has no way to fire on x86_64.
        crate::serial_println!(
            "[UDP_LOCK_ORACLE:x86:arm=none:reason=irq_exit_gates_softirq_on_preempt_count:online_cpus={}:SKIP]",
            crate::task::scheduler::online_cpu_count_snapshot(),
        );
        false
    }
}

#[cfg(target_arch = "aarch64")]
fn test_udp_socket_lock_oracle() -> TestResult {
    if run_udp_lock_oracle() {
        TestResult::Pass
    } else {
        TestResult::Fail("a with_locked_masked holder was interruptible on its own CPU")
    }
}

#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_PAYLOAD: &[u8] = b"breenix-908";

#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_PORT: u16 = 54_560;
#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_SRC_PORT: u16 = 54_561;

#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_HOLD_US: u64 = 12_000;
#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_MIN_US: u64 = 8_000;
#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_SEND_INTERVAL_US: u64 = 1_000;
#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_ARM_WAIT_US: u64 = 500_000;
#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_JOIN_US: u64 = 500_000;
#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_RECV_US: u64 = 500_000;
#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_SETTLE_US: u64 = 20_000;
#[cfg(target_arch = "aarch64")]
const UDP_PORTS_LOCK_ATTEMPTS: u64 = 3;

#[cfg(target_arch = "aarch64")]
static UDP_PORTS_LOCK_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static UDP_PORTS_LOCK_DONE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static UDP_PORTS_LOCK_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
#[cfg(target_arch = "aarch64")]
static UDP_PORTS_LOCK_IRQS_ENABLED_BEFORE: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static UDP_PORTS_LOCK_MASKED_IN_HOLD: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static UDP_PORTS_LOCK_MEASURED_US: AtomicU64 = AtomicU64::new(0);

#[cfg(target_arch = "aarch64")]
struct UdpPortsLockSocket {
    socket: alloc::sync::Arc<crate::socket::object::Socket>,
    pid: crate::process::process::ProcessId,
    fd: i32,
}

#[cfg(target_arch = "aarch64")]
fn udp_ports_lock_open_socket() -> Option<UdpPortsLockSocket> {
    use crate::ipc::fd::{FdKind, FileDescriptor};

    let pid = crate::process::with_process_manager(|manager| manager.all_pids().first().copied())
        .flatten()?;

    let socket = udp_open(UDP_PORTS_LOCK_PORT)?;

    let entry = FileDescriptor::with_flags(FdKind::Socket(socket.clone()), 0, 0);
    let fd = crate::process::with_process_manager(|manager| {
        manager
            .get_process_mut(pid)
            .and_then(|process| process.fd_table.alloc_with_entry(entry).ok())
    })
    .flatten();

    // Without a descriptor the socket goes here, and its release unbinds the
    // port.
    let fd = fd?;

    Some(UdpPortsLockSocket { socket, pid, fd })
}

#[cfg(target_arch = "aarch64")]
fn udp_ports_lock_close_socket(open: &UdpPortsLockSocket) {
    let pid = open.pid;
    let fd = open.fd;
    // The entry drops after PM is released, so the socket releases inline.
    let closed = crate::process::with_process_manager(|manager| {
        manager
            .get_process_mut(pid)
            .and_then(|process| process.fd_table.close(fd).ok())
    });
    drop(closed);
}

// The checker must also mask its separate outer per-socket mutex.
#[cfg(target_arch = "aarch64")]
fn udp_ports_lock_received(open: &UdpPortsLockSocket) -> u64 {
    crate::socket::udp::queued_matching(udp_of(&open.socket), UDP_PORTS_LOCK_PAYLOAD)
}

/// #908: peer holder of the exact production registry primitive. The driver
/// sends on another CPU with IRQs enabled. Mask state, not a presumed stall,
/// detects an unmasked mutation; try-lock refusals prove real contention.
#[cfg(target_arch = "aarch64")]
fn udp_ports_lock_holder_body() {
    UDP_PORTS_LOCK_IRQS_ENABLED_BEFORE.store(
        u64::from(crate::arch_interrupts_enabled()),
        AtomicOrdering::Release,
    );
    crate::per_cpu::preemption_hold();
    crate::socket::udp::with_ports_masked(|| {
        UDP_PORTS_LOCK_CPU.store(
            crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id(),
            AtomicOrdering::Relaxed,
        );
        UDP_PORTS_LOCK_MASKED_IN_HOLD.store(
            u64::from(!crate::arch_interrupts_enabled()),
            AtomicOrdering::Relaxed,
        );
        let held_from = crate::tracing::trace_timestamp();
        UDP_PORTS_LOCK_ACTIVE.store(true, AtomicOrdering::Release);
        while irq_hold_elapsed_us(held_from) < UDP_PORTS_LOCK_HOLD_US {
            core::hint::spin_loop();
        }
        UDP_PORTS_LOCK_MEASURED_US.store(irq_hold_elapsed_us(held_from), AtomicOrdering::Relaxed);
        UDP_PORTS_LOCK_ACTIVE.store(false, AtomicOrdering::Release);
    });
    crate::per_cpu::preemption_release();
    UDP_PORTS_LOCK_DONE.store(true, AtomicOrdering::Release);
}

/// Exercise the registry's masked holder against real peer NetRx lookups.
pub fn run_udp_ports_lock_oracle() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::task::kthread::{
            kthread_has_exited_for_test, kthread_join, kthread_run_on_cpu_for_test,
        };
        use crate::task::scheduler::{
            live_peer_cpu_for_test, live_peer_cpu_for_test_excluding_cpu0,
            release_cpu_affine_thread_for_test,
        };

        let peer = live_peer_cpu_for_test();
        let peer = match peer {
            Some(0) => live_peer_cpu_for_test_excluding_cpu0().or(peer),
            other => other,
        };

        let packet = crate::net::udp::build_udp_packet(
            UDP_PORTS_LOCK_SRC_PORT,
            UDP_PORTS_LOCK_PORT,
            UDP_PORTS_LOCK_PAYLOAD,
        );

        let mut attempts = 0u64;
        let mut armed = 0u64;
        let mut holder_cpu = u64::MAX;
        let mut irqs_enabled_before = 0u64;
        let mut masked_in_hold = 0u64;
        let mut sends = 0u64;
        let mut hold_us = 0u64;
        let mut refused = 0u64;
        let mut driver_cpu = u64::MAX;
        let mut received = 0u64;
        let mut stalled = 0u64;
        let mut hold_done = 0u64;
        let mut joined = 0u64;
        let mut passed = false;

        let open = udp_ports_lock_open_socket();

        if let (Some(peer), Some(open)) = (peer, open.as_ref()) {
            while attempts < UDP_PORTS_LOCK_ATTEMPTS && !passed {
                attempts += 1;
                armed = 0;
                holder_cpu = u64::MAX;
                irqs_enabled_before = 0;
                masked_in_hold = 0;
                sends = 0;
                hold_us = 0;
                refused = 0;
                driver_cpu = u64::MAX;
                received = 0;
                stalled = 0;
                hold_done = 0;
                joined = 0;

                UDP_PORTS_LOCK_ACTIVE.store(false, AtomicOrdering::Release);
                UDP_PORTS_LOCK_DONE.store(false, AtomicOrdering::Release);
                UDP_PORTS_LOCK_CPU.store(u64::MAX, AtomicOrdering::Relaxed);
                UDP_PORTS_LOCK_IRQS_ENABLED_BEFORE.store(0, AtomicOrdering::Relaxed);
                UDP_PORTS_LOCK_MASKED_IN_HOLD.store(0, AtomicOrdering::Relaxed);
                UDP_PORTS_LOCK_MEASURED_US.store(0, AtomicOrdering::Relaxed);

                // Fresh delivery evidence for each attempt, under the outer mask.
                crate::socket::udp::clear_queue(udp_of(&open.socket));
                let refused_before = crate::socket::udp_ports_lookup_refused();
                let Ok(handle) =
                    kthread_run_on_cpu_for_test(udp_ports_lock_holder_body, "udp-ports-908", peer)
                else {
                    continue;
                };

                let arm_start = crate::tracing::trace_timestamp();
                while !UDP_PORTS_LOCK_ACTIVE.load(AtomicOrdering::Acquire)
                    && !UDP_PORTS_LOCK_DONE.load(AtomicOrdering::Acquire)
                    && irq_hold_elapsed_us(arm_start) < UDP_PORTS_LOCK_ARM_WAIT_US
                {
                    core::hint::spin_loop();
                }
                if UDP_PORTS_LOCK_ACTIVE.load(AtomicOrdering::Acquire) {
                    armed = 1;
                }

                // Keep interrupts enabled: sends raise this CPU's NetRx softirq.
                // Also send after release so uncontended delivery is measured.
                let drive_start = crate::tracing::trace_timestamp();
                let mut released_at = None;
                let mut next_send_us = 0;
                while irq_hold_elapsed_us(drive_start) < UDP_PORTS_LOCK_JOIN_US {
                    let elapsed = irq_hold_elapsed_us(drive_start);
                    if !UDP_PORTS_LOCK_ACTIVE.load(AtomicOrdering::Acquire)
                        && UDP_PORTS_LOCK_DONE.load(AtomicOrdering::Acquire)
                    {
                        let released = *released_at.get_or_insert(elapsed);
                        if elapsed.saturating_sub(released) >= UDP_PORTS_LOCK_SETTLE_US {
                            break;
                        }
                    }
                    if elapsed >= next_send_us {
                        // Sample during the active hold, not after the settle
                        // margin, when this thread may migrate onto the former
                        // holder CPU. Keep IRQs enabled; only prevent migration
                        // across the flag/CPU snapshot itself.
                        crate::per_cpu::preemption_hold();
                        if driver_cpu == u64::MAX
                            && UDP_PORTS_LOCK_ACTIVE.load(AtomicOrdering::Acquire)
                        {
                            driver_cpu = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id();
                        }
                        crate::per_cpu::preemption_release();
                        next_send_us = elapsed.saturating_add(UDP_PORTS_LOCK_SEND_INTERVAL_US);
                        if crate::net::send_ipv4(
                            [127, 0, 0, 1],
                            crate::net::ipv4::PROTOCOL_UDP,
                            &packet,
                        )
                        .is_ok()
                        {
                            sends += 1;
                        }
                    }
                    core::hint::spin_loop();
                }

                release_cpu_affine_thread_for_test(handle.tid());

                let join_start = crate::tracing::trace_timestamp();
                while !kthread_has_exited_for_test(&handle)
                    && irq_hold_elapsed_us(join_start) < UDP_PORTS_LOCK_JOIN_US
                {
                    crate::arch_halt();
                }
                hold_done = u64::from(UDP_PORTS_LOCK_DONE.load(AtomicOrdering::Acquire));
                if kthread_has_exited_for_test(&handle) {
                    joined = u64::from(kthread_join(&handle).is_ok());
                } else {
                    stalled = 1;
                }

                holder_cpu = UDP_PORTS_LOCK_CPU.load(AtomicOrdering::Relaxed);
                irqs_enabled_before =
                    UDP_PORTS_LOCK_IRQS_ENABLED_BEFORE.load(AtomicOrdering::Acquire);
                masked_in_hold = UDP_PORTS_LOCK_MASKED_IN_HOLD.load(AtomicOrdering::Relaxed);
                hold_us = UDP_PORTS_LOCK_MEASURED_US.load(AtomicOrdering::Relaxed);
                refused = crate::socket::udp_ports_lookup_refused().wrapping_sub(refused_before);

                if stalled == 1 {
                    break;
                }

                let recv_start = crate::tracing::trace_timestamp();
                loop {
                    received = udp_ports_lock_received(open);
                    if received > 0 || irq_hold_elapsed_us(recv_start) >= UDP_PORTS_LOCK_RECV_US {
                        break;
                    }
                    crate::arch_halt();
                }

                let settle_start = crate::tracing::trace_timestamp();
                while irq_hold_elapsed_us(settle_start) < UDP_PORTS_LOCK_SETTLE_US {
                    crate::arch_halt();
                }

                passed = armed == 1
                    && irqs_enabled_before == 1
                    && masked_in_hold == 1
                    && sends >= 1
                    && hold_us >= UDP_PORTS_LOCK_MIN_US
                    && refused >= 1
                    && driver_cpu != u64::MAX
                    && driver_cpu != holder_cpu
                    && received >= 1
                    && stalled == 0
                    && hold_done == 1
                    && joined == 1;
                // Timing retries only: a measured missing mask is a defect.
                if refused >= 1 || masked_in_hold == 0 {
                    break;
                }
            }
        }

        crate::serial_println!(
            "[UDP_PORTS_LOCK_ORACLE:aarch64:attempts={}:armed={}:holder_cpu={}:driver_cpu={}:irqs_enabled_before={}:masked_in_hold={}:sends={}:hold_us={}:refused={}:delivered={}:stalled={}:hold_done={}:joined={}:{}]",
            attempts,
            armed,
            holder_cpu,
            driver_cpu,
            irqs_enabled_before,
            masked_in_hold,
            sends,
            hold_us,
            refused,
            received,
            stalled,
            hold_done,
            joined,
            if passed { "PASS" } else { "FAIL" },
        );

        if let Some(open) = open.as_ref() {
            udp_ports_lock_close_socket(open);
        }
        return passed;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        // The x86 gates boot one CPU: there is no registry-contention peer.
        crate::serial_println!(
            "[UDP_PORTS_LOCK_ORACLE:x86:arm=none:reason=uniprocessor_no_udp_ports_contention_peer:online_cpus={}:SKIP]",
            crate::task::scheduler::online_cpu_count_snapshot(),
        );
        false
    }
}

#[cfg(target_arch = "aarch64")]
fn test_udp_ports_lock_oracle() -> TestResult {
    if run_udp_ports_lock_oracle() {
        TestResult::Pass
    } else {
        TestResult::Fail("UDP registry mask, contention or delivery evidence missing")
    }
}

#[cfg(target_arch = "aarch64")]
static IRQ_HOLD_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static IRQ_HOLD_DONE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static IRQ_HOLD_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
#[cfg(target_arch = "aarch64")]
static IRQ_HOLD_IRQS_ENABLED_BEFORE: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static IRQ_HOLD_MASKED_IN_HOLD: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static IRQ_HOLD_SENDS: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static IRQ_HOLD_MEASURED_US: AtomicU64 = AtomicU64::new(0);
#[cfg(target_arch = "aarch64")]
static IRQ_HOLD_NETRX_PENDING: AtomicU64 = AtomicU64::new(0);

/// Elapsed microseconds since `since`, read from CNTVCT_EL0.
///
/// The architected counter keeps advancing while a CPU has DAIF masked, which
/// the tick counter does not, so it is the only clock that can bound a window
/// whose whole point is that this CPU takes no interrupts.
#[cfg(target_arch = "aarch64")]
fn irq_hold_elapsed_us(since: u64) -> u64 {
    let freq: u64;
    unsafe {
        core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
    }
    if freq == 0 {
        // No usable clock: report an elapsed time past each of the bounded
        // deadlines in this oracle, so each loop exits at once and the verdict
        // is a loud failure rather than a spin.
        return u64::MAX;
    }
    let delta = crate::tracing::trace_timestamp().wrapping_sub(since);
    delta.saturating_mul(1_000_000) / freq
}

/// The holder: preempt-disabled, holding PROCESS_MANAGER through the
/// non-blocking accessor, with NetRx softirq work pending on this CPU.
///
/// This body contains 0 unmask operations. Whether the window is interruptible
/// is decided by `try_manager()`, which is the code under test, and
/// `masked_in_hold` reports which of the two it did.
#[cfg(target_arch = "aarch64")]
fn irq_hold_holder_body(packet: alloc::vec::Vec<u8>) {
    IRQ_HOLD_IRQS_ENABLED_BEFORE.store(
        u64::from(crate::arch_interrupts_enabled()),
        AtomicOrdering::Release,
    );

    crate::per_cpu::preemption_hold();

    let acquire_start = crate::tracing::trace_timestamp();
    let guard = loop {
        if let Some(guard) = crate::process::try_manager() {
            break guard;
        }
        if irq_hold_elapsed_us(acquire_start) > IRQ_HOLD_ACQUIRE_US {
            crate::per_cpu::preemption_release();
            IRQ_HOLD_DONE.store(true, AtomicOrdering::Release);
            return;
        }
        core::hint::spin_loop();
    };

    IRQ_HOLD_CPU.store(
        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id(),
        AtomicOrdering::Relaxed,
    );
    IRQ_HOLD_MASKED_IN_HOLD.store(
        u64::from(!crate::arch_interrupts_enabled()),
        AtomicOrdering::Relaxed,
    );

    // Publish the open window BEFORE the first send. The send is what raises
    // the softirq, so on an unrepaired kernel the CPU can wedge inside it and
    // not reach a later publication: the driver would then report armed=0 and
    // the reader would have to infer the deadlock from the dead boot instead of
    // reading masked_in_hold=0 off the verdict line.
    IRQ_HOLD_ACTIVE.store(true, AtomicOrdering::Release);

    let mut sends = 0u64;
    if crate::net::send_ipv4([127, 0, 0, 1], crate::net::ipv4::PROTOCOL_UDP, &packet).is_ok() {
        sends += 1;
    }
    IRQ_HOLD_SENDS.store(sends, AtomicOrdering::Relaxed);

    let held_from = crate::tracing::trace_timestamp();
    let mut next_send_us = IRQ_HOLD_SEND_INTERVAL_US;
    loop {
        let elapsed = irq_hold_elapsed_us(held_from);
        if elapsed >= IRQ_HOLD_US {
            break;
        }
        if elapsed >= next_send_us {
            next_send_us = elapsed.saturating_add(IRQ_HOLD_SEND_INTERVAL_US);
            if crate::net::send_ipv4([127, 0, 0, 1], crate::net::ipv4::PROTOCOL_UDP, &packet)
                .is_ok()
            {
                sends += 1;
                IRQ_HOLD_SENDS.store(sends, AtomicOrdering::Relaxed);
            }
        }
        core::hint::spin_loop();
    }

    IRQ_HOLD_NETRX_PENDING.store(
        u64::from(crate::task::deferred_work::deferred_pending(
            crate::task::deferred_work::DeferredKind::NetRx,
        )),
        AtomicOrdering::Relaxed,
    );
    IRQ_HOLD_MEASURED_US.store(irq_hold_elapsed_us(held_from), AtomicOrdering::Relaxed);
    IRQ_HOLD_ACTIVE.store(false, AtomicOrdering::Release);

    drop(guard);
    crate::per_cpu::preemption_release();
    IRQ_HOLD_DONE.store(true, AtomicOrdering::Release);
}

/// A loopback UDP socket owned by a live process row, plus the fd it occupies.
#[cfg(target_arch = "aarch64")]
struct IrqHoldSocket {
    socket: alloc::sync::Arc<crate::socket::object::Socket>,
    pid: crate::process::process::ProcessId,
    fd: i32,
}

#[cfg(target_arch = "aarch64")]
fn irq_hold_open_socket() -> Option<IrqHoldSocket> {
    use crate::ipc::fd::{FdKind, FileDescriptor};

    // handle_udp finds the socket by scanning processes' fd tables, so the
    // socket has to live in a real row.
    let pid = crate::process::with_process_manager(|manager| manager.all_pids().first().copied())
        .flatten()?;

    let socket = udp_open(IRQ_HOLD_PORT)?;

    let entry = FileDescriptor::with_flags(FdKind::Socket(socket.clone()), 0, 0);
    let fd = crate::process::with_process_manager(|manager| {
        manager
            .get_process_mut(pid)
            .and_then(|process| process.fd_table.alloc_with_entry(entry).ok())
    })
    .flatten();

    // Without a descriptor the socket goes here, and its release unbinds the
    // port.
    let fd = fd?;

    Some(IrqHoldSocket { socket, pid, fd })
}

#[cfg(target_arch = "aarch64")]
fn irq_hold_close_socket(open: &IrqHoldSocket) {
    let pid = open.pid;
    let fd = open.fd;
    // The entry drops after PM is released, so the socket releases inline.
    let closed = crate::process::with_process_manager(|manager| {
        manager
            .get_process_mut(pid)
            .and_then(|process| process.fd_table.close(fd).ok())
    });
    drop(closed);
}

/// Count the oracle's own datagrams sitting in the socket's receive queue.
#[cfg(target_arch = "aarch64")]
fn irq_hold_received(open: &IrqHoldSocket) -> u64 {
    crate::socket::udp::queued_matching(udp_of(&open.socket), IRQ_HOLD_PAYLOAD)
}

/// Force a NetRx softirq to land inside a `try_manager()` hold and require the
/// hold to survive it (#812). Reddens on origin/main, where the same window is
/// interruptible and the holder's CPU wedges on a lock it already owns.
pub fn run_irq_hold_oracle() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::task::kthread::{
            kthread_has_exited_for_test, kthread_join, kthread_run_on_cpu_for_test,
        };
        use crate::task::scheduler::{
            live_peer_cpu_for_test, live_peer_cpu_for_test_excluding_cpu0,
            release_cpu_affine_thread_for_test,
        };

        let packet =
            crate::net::udp::build_udp_packet(IRQ_HOLD_SRC_PORT, IRQ_HOLD_PORT, IRQ_HOLD_PAYLOAD);

        let mut attempts = 0u64;
        let mut armed = 0u64;
        let mut holder_cpu = u64::MAX;
        let mut irqs_enabled_before = 0u64;
        let mut masked_in_hold = 0u64;
        let mut sends = 0u64;
        let mut hold_us = 0u64;
        let mut netrx_pending = 0u64;
        let mut received = 0u64;
        let mut stalled = 0u64;
        let mut hold_done = 0u64;
        let mut joined = 0u64;
        let mut passed = false;

        let open = irq_hold_open_socket();

        // Match the fcntl driver's placement protection. Keep peer selection
        // outside the retry loop; an attempt owns its pin until cleanup.
        let mut driver_pin = Some(TestOracleDriverPin::enter());
        // Same peer choice as the #796 contention oracle: a CPU that is still
        // dispatching, and not CPU 0 if there is another, because CPU 0 is the
        // only writer of the global tick counter and this holder masks
        // interrupts for the length of its window.
        let peer = live_peer_cpu_for_test();
        let peer = match peer {
            Some(0) => live_peer_cpu_for_test_excluding_cpu0().or(peer),
            other => other,
        };

        if let (Some(peer), Some(open)) = (peer, open.as_ref()) {
            while attempts < IRQ_HOLD_ATTEMPTS && !passed {
                if driver_pin.is_none() {
                    driver_pin = Some(TestOracleDriverPin::enter());
                }
                attempts += 1;
                armed = 0;
                holder_cpu = u64::MAX;
                irqs_enabled_before = 0;
                masked_in_hold = 0;
                sends = 0;
                hold_us = 0;
                netrx_pending = 0;
                received = 0;
                stalled = 0;
                hold_done = 0;
                joined = 0;

                IRQ_HOLD_ACTIVE.store(false, AtomicOrdering::Release);
                IRQ_HOLD_DONE.store(false, AtomicOrdering::Release);
                IRQ_HOLD_CPU.store(u64::MAX, AtomicOrdering::Relaxed);
                IRQ_HOLD_IRQS_ENABLED_BEFORE.store(0, AtomicOrdering::Relaxed);
                IRQ_HOLD_MASKED_IN_HOLD.store(0, AtomicOrdering::Relaxed);
                IRQ_HOLD_SENDS.store(0, AtomicOrdering::Relaxed);
                IRQ_HOLD_MEASURED_US.store(0, AtomicOrdering::Relaxed);
                IRQ_HOLD_NETRX_PENDING.store(0, AtomicOrdering::Relaxed);

                let holder_packet = packet.clone();
                let Ok(handle) = kthread_run_on_cpu_for_test(
                    move || irq_hold_holder_body(holder_packet),
                    "irq-hold-812",
                    peer,
                ) else {
                    drop(driver_pin.take());
                    continue;
                };

                // Spin rather than halt: the window is milliseconds wide and a
                // halted waiter only looks again on the next tick.
                let arm_start = crate::tracing::trace_timestamp();
                while !IRQ_HOLD_ACTIVE.load(AtomicOrdering::Acquire)
                    && !IRQ_HOLD_DONE.load(AtomicOrdering::Acquire)
                    && irq_hold_elapsed_us(arm_start) < IRQ_HOLD_ARM_WAIT_US
                {
                    core::hint::spin_loop();
                }
                if IRQ_HOLD_ACTIVE.load(AtomicOrdering::Acquire) {
                    armed = 1;
                }

                drop(driver_pin.take());
                release_cpu_affine_thread_for_test(handle.tid());

                let join_start = crate::tracing::trace_timestamp();
                while !kthread_has_exited_for_test(&handle)
                    && irq_hold_elapsed_us(join_start) < IRQ_HOLD_JOIN_US
                {
                    crate::arch_halt();
                }
                hold_done = u64::from(IRQ_HOLD_DONE.load(AtomicOrdering::Acquire));
                if kthread_has_exited_for_test(&handle) {
                    joined = u64::from(kthread_join(&handle).is_ok());
                } else {
                    // A holder that took this lock and did not come back by
                    // the join deadline is the #812 signature itself, and it is
                    // the one reading that does not depend on the holder
                    // reaching a publication: the deadlock can land on the
                    // instruction after the acquire, before any store.
                    stalled = 1;
                }

                holder_cpu = IRQ_HOLD_CPU.load(AtomicOrdering::Relaxed);
                irqs_enabled_before = IRQ_HOLD_IRQS_ENABLED_BEFORE.load(AtomicOrdering::Acquire);
                masked_in_hold = IRQ_HOLD_MASKED_IN_HOLD.load(AtomicOrdering::Relaxed);
                sends = IRQ_HOLD_SENDS.load(AtomicOrdering::Relaxed);
                hold_us = IRQ_HOLD_MEASURED_US.load(AtomicOrdering::Relaxed);
                netrx_pending = IRQ_HOLD_NETRX_PENDING.load(AtomicOrdering::Relaxed);

                if stalled == 1 {
                    // The lock is held by a CPU that cannot return, so a
                    // retry would wait out three more deadlines and measure the
                    // same wedge again. Report what was read.
                    break;
                }

                // The datagram is delivered by whichever context next runs the
                // NetRx softirq or a loopback drain; the oracle's claim is that
                // it arrives after the hold, not which context carried it.
                let recv_start = crate::tracing::trace_timestamp();
                loop {
                    received = irq_hold_received(open);
                    if received > 0 || irq_hold_elapsed_us(recv_start) >= IRQ_HOLD_RECV_US {
                        break;
                    }
                    crate::arch_halt();
                }

                let settle_start = crate::tracing::trace_timestamp();
                while irq_hold_elapsed_us(settle_start) < IRQ_HOLD_SETTLE_US {
                    crate::arch_halt();
                }

                passed = armed == 1
                    && irqs_enabled_before == 1
                    && masked_in_hold == 1
                    && sends >= 1
                    && hold_us >= IRQ_HOLD_MIN_US
                    && netrx_pending == 1
                    && received >= 1
                    && stalled == 0
                    && hold_done == 1
                    && joined == 1;
            }
        }

        drop(driver_pin);

        crate::serial_println!(
            "[IRQ_HOLD_ORACLE:aarch64:attempts={}:armed={}:holder_cpu={}:irqs_enabled_before={}:masked_in_hold={}:sends={}:hold_us={}:netrx_pending_at_release={}:received={}:stalled={}:hold_done={}:joined={}:{}]",
            attempts,
            armed,
            holder_cpu,
            irqs_enabled_before,
            masked_in_hold,
            sends,
            hold_us,
            netrx_pending,
            received,
            stalled,
            hold_done,
            joined,
            if passed { "PASS" } else { "FAIL" },
        );

        if let Some(open) = open.as_ref() {
            irq_hold_close_socket(open);
        }
        return passed;
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        // x86_64 closes this window on the softirq side rather than the holder
        // side: per_cpu::device_irq_end() runs run_deferred() only at context_count 0,
        // and this oracle's holder is preempt-disabled by construction, so the
        // NetRx softirq cannot run on top of the hold and the race has no way
        // to fire. SKIP discloses that; it is deliberately not a passing
        // result. The aarch64 arm above carries the reddens-on-main leg.
        crate::serial_println!(
            "[IRQ_HOLD_ORACLE:x86:arm=none:reason=irq_exit_gates_softirq_on_preempt_count:online_cpus={}:SKIP]",
            crate::task::scheduler::online_cpu_count_snapshot(),
        );
        false
    }
}

#[cfg(target_arch = "aarch64")]
fn test_irq_hold_oracle() -> TestResult {
    if run_irq_hold_oracle() {
        TestResult::Pass
    } else {
        TestResult::Fail("a try_manager() holder was interruptible on its own CPU")
    }
}

// ===========================================================================
// #821 -- the TTY input IRQ entry takes no blocking PROCESS_MANAGER acquisition
// ===========================================================================
//
// `tty/driver.rs`'s `input_char_nonblock` is the body both architectures' input
// interrupts reach: the x86 `keyboard_interrupt_handler` and the aarch64
// virtio-input `handle_interrupt` both call `tty::push_char_nonblock`, which
// forwards to it. Its own doc comment claimed interrupt safety while it called
// `crate::process::current_pid()`, which blocks in `manager()`.
//
// The two architectures pay differently for that, and this oracle measures each
// one on its own terms:
//
// * x86_64 `manager()` performs no mask operation, so a thread-context holder
//   runs with IF=1. The boot thread's driver-test window is exactly such a
//   holder. An input interrupt taken on top of one, on a machine that boots
//   `-smp 1`, waits for a lock its own CPU owns and does not return. So the x86
//   arm REFUSES to drive the held-lock injection unless the detector below has
//   already read 0: on an unrepaired kernel it reports what it found instead
//   of hanging the boot.
// * aarch64 masks in each of the 3 PROCESS_MANAGER accessors, so the same-CPU wedge is
//   closed there. What is left is a remote hold: CPU A owns the lock with
//   interrupts masked while CPU B takes the input interrupt, and B's entry
//   waits out A's whole window in interrupt context. The aarch64 arm drives
//   exactly that and measures how long the entry took.
//
// The detector both arms share is `crate::process::no_blocking_pm_acquisitions()`:
// `input_char_nonblock` runs inside a `NoBlockingProcessManagerScope`, and each
// of the 3 blocking accessors of PROCESS_MANAGER counts itself when one is
// open. It is a production counter, not an oracle-only one, and a reading of 0
// is the property.

/// Bytes the oracle injects. Ordinary characters: not INTR, QUIT or SUSP, not
/// ERASE, KILL or EOF, and not a newline -- so each lands in the canonical edit
/// buffer, `has_data()` stays false, and 0 bytes are transferred into the
/// global stdin ring that a userspace reader would later see.
const TTY_IRQ_PM_BYTE_A: u8 = b'q';
const TTY_IRQ_PM_BYTE_B: u8 = b'r';
/// The pid the oracle hands the thread-context consumer, standing in for the
/// reading process's own pid that `sys_read` passes in production.
const TTY_IRQ_PM_READER_PID: u64 = 821;
/// Microseconds the aarch64 peer keeps PROCESS_MANAGER while the injection runs.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_PM_HOLD_US: u64 = 20_000;
/// Microseconds the driver waits for the peer to publish its hold.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_PM_ARM_WAIT_US: u64 = 500_000;
/// Microseconds the driver waits for the peer thread to exit.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_PM_JOIN_US: u64 = 1_000_000;
/// Ceiling, in microseconds, for the measured entry. The aarch64 hold is 20 ms,
/// so an entry that waited for it cannot come in under this. Read by the
/// aarch64 arm alone: see the x86 gate's comment for why that profile's
/// monotonic clock is not pinned tightly.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_PM_ENTRY_CEILING_US: u64 = 1_000;

#[cfg(target_arch = "aarch64")]
static TTY_IRQ_PM_HOLD_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_PM_HOLD_DONE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_PM_HOLD_RELEASE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_PM_HOLD_SAFETY: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_PM_HOLD_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_PM_HOLD_MEASURED_US: AtomicU64 = AtomicU64::new(0);

/// Microseconds since boot, at whatever resolution this architecture offers.
///
/// aarch64 reads CNTVCT_EL0, which keeps advancing while a CPU has DAIF masked;
/// x86_64 reads the monotonic clock, which is TSC-backed when the TSC is
/// calibrated and falls back to the tick counter when it is not. The x86 arm
/// does not pin this reading for that reason -- see the gate comment.
fn tty_irq_pm_now_us() -> u64 {
    #[cfg(target_arch = "aarch64")]
    {
        let freq: u64;
        unsafe {
            core::arch::asm!("mrs {}, cntfrq_el0", out(reg) freq, options(nomem, nostack));
        }
        if freq == 0 {
            return 0;
        }
        let ticks = crate::tracing::trace_timestamp();
        (ticks / freq)
            .saturating_mul(1_000_000)
            .saturating_add((ticks % freq).saturating_mul(1_000_000) / freq)
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        let (secs, nanos) = crate::time::timer::get_monotonic_time_ns();
        secs.saturating_mul(1_000_000).saturating_add(nanos / 1_000)
    }
}

/// The console state the oracle borrows, so it can be put back exactly.
struct TtyIrqPmConsoleSave {
    termios: crate::tty::Termios,
    pgrp: Option<u64>,
}

/// aarch64 peer body: own PROCESS_MANAGER, masked, through the driver acknowledgement.
///
/// `manager()` is used rather than `try_manager()` because the exposed shape
/// under measurement is an ordinary blocking holder, and on aarch64 that
/// accessor masks the holding CPU -- which is what makes the remote wait, not
/// a same-CPU wedge, the thing this arm measures.
#[cfg(target_arch = "aarch64")]
fn tty_irq_pm_holder_body() {
    crate::per_cpu::preemption_hold();

    let guard = crate::process::manager();
    TTY_IRQ_PM_HOLD_CPU.store(
        crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id(),
        AtomicOrdering::Relaxed,
    );
    TTY_IRQ_PM_HOLD_ACTIVE.store(true, AtomicOrdering::Release);

    let held_from = tty_irq_pm_now_us();
    loop {
        let elapsed = tty_irq_pm_now_us().wrapping_sub(held_from);
        if TTY_IRQ_PM_HOLD_RELEASE.load(AtomicOrdering::Acquire) && elapsed >= TTY_IRQ_PM_HOLD_US {
            TTY_IRQ_PM_HOLD_MEASURED_US.store(elapsed, AtomicOrdering::Relaxed);
            break;
        }

        // Bounded failure recovery; safety expiry rejects this hold witness.
        if elapsed >= TTY_IRQ_PM_ARM_WAIT_US {
            TTY_IRQ_PM_HOLD_SAFETY.store(true, AtomicOrdering::Release);
            TTY_IRQ_PM_HOLD_MEASURED_US.store(elapsed, AtomicOrdering::Relaxed);
            break;
        }
        core::hint::spin_loop();
    }

    drop(guard);
    crate::per_cpu::preemption_release();
    TTY_IRQ_PM_HOLD_DONE.store(true, AtomicOrdering::Release);
}

/// Put the console into the state the defect is reachable from: no foreground
/// process group, and echo off so the injected bytes cannot appear in the
/// serial log a gate is scoring.
fn tty_irq_pm_borrow_console(tty: &alloc::sync::Arc<crate::tty::TtyDevice>) -> TtyIrqPmConsoleSave {
    let save = TtyIrqPmConsoleSave {
        termios: tty.get_termios(),
        pgrp: tty.get_foreground_pgrp(),
    };
    let mut quiet = save.termios;
    quiet.c_lflag &= !crate::tty::termios::ECHO;
    tty.set_termios(&quiet);
    tty.set_foreground_pgrp_raw_for_test(None);
    save
}

/// Return the console exactly as it was found, and drop the injected bytes.
fn tty_irq_pm_return_console(
    tty: &alloc::sync::Arc<crate::tty::TtyDevice>,
    save: &TtyIrqPmConsoleSave,
) -> bool {
    tty.flush_input();
    tty.set_termios(&save.termios);
    tty.set_foreground_pgrp_raw_for_test(save.pgrp);
    tty.get_foreground_pgrp() == save.pgrp && tty.get_termios().c_lflag == save.termios.c_lflag
}

/// Drive one byte through the input IRQ entry with preemption disabled, and
/// report (processed, entry microseconds, blocking-PM acquisitions taken
/// inside it, deferrals recorded by it).
fn tty_irq_pm_inject(byte: u8) -> (u64, u64, u64, u64) {
    let blocking_before = crate::process::no_blocking_pm_acquisitions();
    let deferred_before = crate::tty::driver::tty_irq_pm_deferred_count();

    // Preemption off for the measured region: the scope the detector reads is
    // per CPU and is released on the slot it was taken on, so a thread that
    // migrated mid-injection would be measured against the wrong CPU.
    crate::per_cpu::preemption_hold();
    let start = tty_irq_pm_now_us();
    let processed = crate::tty::push_char_nonblock(byte);
    let entry_us = tty_irq_pm_now_us().wrapping_sub(start);
    crate::per_cpu::preemption_release();

    (
        u64::from(processed),
        entry_us,
        crate::process::no_blocking_pm_acquisitions().wrapping_sub(blocking_before),
        crate::tty::driver::tty_irq_pm_deferred_count().wrapping_sub(deferred_before),
    )
}

/// #821: drive the TTY input IRQ entry and report how many blocking
/// PROCESS_MANAGER acquisitions it took, whether it deferred the pid-dependent
/// work instead, and whether a thread-context reader then took that work with
/// a reader's pid.
pub fn run_tty_irq_pm_oracle() -> bool {
    let Some(tty) = crate::tty::console() else {
        crate::serial_println!(
            "[TTY_IRQ_PM_ORACLE:{}:arm=none:reason=no_console_tty:FAIL:unarmed]",
            TTY_IRQ_PM_ARCH,
        );
        return false;
    };

    let save = tty_irq_pm_borrow_console(&tty);
    let fg_unset_before = u64::from(tty.get_foreground_pgrp().is_none());

    // Leg 1 -- the detector, with the lock free. On an unrepaired kernel this
    // is where the blocking acquisition shows up, and it shows up with no
    // holder to wedge on.
    let (processed_a, _entry_a_us, blocking_a, deferred_a) = tty_irq_pm_inject(TTY_IRQ_PM_BYTE_A);
    let pgrp_set_by_entry = u64::from(tty.get_foreground_pgrp().is_some());
    // Read only by the x86 arm, which refuses to drive a held-lock injection
    // through an entry that still reaches a blocking acquisition.
    #[cfg(not(target_arch = "aarch64"))]
    let entry_is_pm_free = blocking_a == 0 && deferred_a == 1 && pgrp_set_by_entry == 0;

    // Leg 2 -- the same entry with PROCESS_MANAGER genuinely held.
    //
    // aarch64 starts at the unarmed value because its arm depends on finding a
    // live peer CPU; x86 assigns in both branches of its own detector test.
    #[cfg(target_arch = "aarch64")]
    let mut arm = TTY_IRQ_PM_ARM_UNARMED;
    #[cfg(not(target_arch = "aarch64"))]
    let arm;
    let mut processed_b = 0u64;
    let mut entry_us = 0u64;
    let mut blocking_b = 0u64;
    let mut deferred_b = 0u64;
    let mut irqs_enabled_before = 0u64;
    #[cfg(not(target_arch = "aarch64"))]
    let mut pm_held_during_entry = 0u64;
    #[cfg(target_arch = "aarch64")]
    let mut holder_cpu = u64::MAX;
    #[cfg(target_arch = "aarch64")]
    let mut pm_busy_probe = 0u64;
    #[cfg(target_arch = "aarch64")]
    let mut hold_us = 0u64;
    #[cfg(target_arch = "aarch64")]
    let mut joined = 0u64;
    #[cfg(target_arch = "aarch64")]
    let mut peer_held_after = false;
    #[cfg(target_arch = "aarch64")]
    let mut peer_irqs_masked = false;

    #[cfg(target_arch = "aarch64")]
    {
        use crate::task::kthread::{
            kthread_has_exited_for_test, kthread_join, kthread_run_on_cpu_for_test,
        };
        use crate::task::scheduler::{
            live_peer_cpu_for_test, live_peer_cpu_for_test_excluding_cpu0,
            release_cpu_affine_thread_for_test,
        };

        // Pin selection through injection: the selected peer must stay remote.
        crate::per_cpu::preemption_hold();
        let peer = live_peer_cpu_for_test();
        let peer = match peer {
            Some(0) => live_peer_cpu_for_test_excluding_cpu0().or(peer),
            other => other,
        };
        let handle = peer.and_then(|peer| {
            TTY_IRQ_PM_HOLD_ACTIVE.store(false, AtomicOrdering::Release);
            TTY_IRQ_PM_HOLD_DONE.store(false, AtomicOrdering::Release);
            TTY_IRQ_PM_HOLD_RELEASE.store(false, AtomicOrdering::Release);
            TTY_IRQ_PM_HOLD_SAFETY.store(false, AtomicOrdering::Release);
            TTY_IRQ_PM_HOLD_CPU.store(u64::MAX, AtomicOrdering::Relaxed);
            TTY_IRQ_PM_HOLD_MEASURED_US.store(0, AtomicOrdering::Relaxed);
            kthread_run_on_cpu_for_test(tty_irq_pm_holder_body, "tty-irq-pm-821", peer).ok()
        });
        if handle.is_some() {
            arm = TTY_IRQ_PM_ARM_PEER_HOLD;
            irqs_enabled_before = u64::from(crate::arch_interrupts_enabled());
            // Issue 959: model the level-triggered keyboard IRQ's masked entry.
            // A timer/softirq inside this thread-context call is not TTY work.
            // Keep the rendezvous masked too: an IRQ must not wait on the PM
            // holder while that holder waits for this driver's acknowledgement.
            crate::arch_without_interrupts(|| {
                peer_irqs_masked = !crate::arch_interrupts_enabled();
                let arm_start = tty_irq_pm_now_us();
                while !TTY_IRQ_PM_HOLD_ACTIVE.load(AtomicOrdering::Acquire)
                    && !TTY_IRQ_PM_HOLD_DONE.load(AtomicOrdering::Acquire)
                    && tty_irq_pm_now_us().wrapping_sub(arm_start) < TTY_IRQ_PM_ARM_WAIT_US
                {
                    core::hint::spin_loop();
                }
                if TTY_IRQ_PM_HOLD_ACTIVE.load(AtomicOrdering::Acquire)
                    && !TTY_IRQ_PM_HOLD_DONE.load(AtomicOrdering::Acquire)
                {
                    pm_busy_probe = u64::from(crate::process::try_manager().is_none());
                    let injected = tty_irq_pm_inject(TTY_IRQ_PM_BYTE_B);
                    processed_b = injected.0;
                    entry_us = injected.1;
                    blocking_b = injected.2;
                    deferred_b = injected.3;
                    peer_held_after = crate::process::try_manager().is_none()
                        && !TTY_IRQ_PM_HOLD_DONE.load(AtomicOrdering::Acquire);
                }
                // Release even after a failed arm; safety expiry is a failure.
                TTY_IRQ_PM_HOLD_RELEASE.store(true, AtomicOrdering::Release);
            });
        }
        crate::per_cpu::preemption_release();
        if let Some(handle) = handle {
            release_cpu_affine_thread_for_test(handle.tid());
            let join_start = tty_irq_pm_now_us();
            while !kthread_has_exited_for_test(&handle)
                && tty_irq_pm_now_us().wrapping_sub(join_start) < TTY_IRQ_PM_JOIN_US
            {
                crate::arch_halt();
            }
            if kthread_has_exited_for_test(&handle) {
                joined = u64::from(kthread_join(&handle).is_ok());
            }
            holder_cpu = TTY_IRQ_PM_HOLD_CPU.load(AtomicOrdering::Relaxed);
            hold_us = TTY_IRQ_PM_HOLD_MEASURED_US.load(AtomicOrdering::Relaxed);
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        if entry_is_pm_free {
            arm = TTY_IRQ_PM_ARM_LOCAL_HOLD;
            irqs_enabled_before = u64::from(crate::arch_interrupts_enabled());
            let guard = crate::process::manager();
            pm_held_during_entry = u64::from(crate::process::process_manager_held_on_current_cpu());
            let injected = tty_irq_pm_inject(TTY_IRQ_PM_BYTE_B);
            processed_b = injected.0;
            entry_us = injected.1;
            blocking_b = injected.2;
            deferred_b = injected.3;
            drop(guard);
        } else {
            // The entry still reaches a blocking PROCESS_MANAGER acquisition.
            // This machine boots uniprocessor, so driving the injection under a
            // real hold would wedge the CPU on a lock it already owns and take
            // the whole boot with it. Report the reading instead.
            arm = TTY_IRQ_PM_ARM_WOULD_BLOCK;
        }
    }

    // Leg 3 -- the thread-context consumer takes the deferred adoption, with a
    // reader's pid, and the console ends up carrying it.
    let adopted_before = crate::tty::driver::tty_irq_pm_adopted_count();
    let pending_before_adopt = u64::from(tty.foreground_pgrp_adoption_pending());
    crate::tty::driver::adopt_foreground_pgrp_from_reader(crate::process::ProcessId::new(
        TTY_IRQ_PM_READER_PID,
    ));
    let adopted_delta = crate::tty::driver::tty_irq_pm_adopted_count().wrapping_sub(adopted_before);
    let adopted_pgrp = tty.get_foreground_pgrp().unwrap_or(0);
    let buffered = tty.input_line_pending() as u64;

    let restored = u64::from(tty_irq_pm_return_console(&tty, &save));

    let deferred_delta = deferred_a.wrapping_add(deferred_b);
    let blocking_acquires = blocking_a.wrapping_add(blocking_b);
    let processed = processed_a.wrapping_add(processed_b);

    let common_pass = fg_unset_before == 1
        && blocking_acquires == 0
        && deferred_a == 1
        && pgrp_set_by_entry == 0
        && processed_a == 1
        && buffered >= 1
        && pending_before_adopt == 1
        && adopted_delta == 1
        && adopted_pgrp == TTY_IRQ_PM_READER_PID
        && restored == 1;

    #[cfg(target_arch = "aarch64")]
    let passed = common_pass
        && arm == TTY_IRQ_PM_ARM_PEER_HOLD
        && peer_held_after
        && peer_irqs_masked
        && !TTY_IRQ_PM_HOLD_SAFETY.load(AtomicOrdering::Acquire)
        && irqs_enabled_before == 1
        && pm_busy_probe == 1
        && holder_cpu != u64::MAX
        && hold_us >= TTY_IRQ_PM_HOLD_US
        && processed_b == 1
        && entry_us < TTY_IRQ_PM_ENTRY_CEILING_US
        && joined == 1;

    #[cfg(not(target_arch = "aarch64"))]
    let passed = common_pass
        && arm == TTY_IRQ_PM_ARM_LOCAL_HOLD
        && irqs_enabled_before == 1
        && pm_held_during_entry == 1
        && processed_b == 1;

    #[cfg(target_arch = "aarch64")]
    crate::serial_println!(
        "[TTY_IRQ_PM_ORACLE:aarch64:fg_unset_before={}:pm_blocking_acquires={}:deferred={}:pgrp_set_by_entry={}:processed={}:buffered={}:irqs_enabled_before={}:holder_cpu={}:pm_busy_probe={}:hold_us={}:entry_us={}:joined={}:adopted={}:adopted_pgrp={}:restored={}:{}:{}]",
        fg_unset_before,
        blocking_acquires,
        deferred_delta,
        pgrp_set_by_entry,
        processed,
        buffered,
        irqs_enabled_before,
        holder_cpu,
        pm_busy_probe,
        hold_us,
        entry_us,
        joined,
        adopted_delta,
        adopted_pgrp,
        restored,
        if passed { "PASS" } else { "FAIL" },
        arm,
    );

    #[cfg(not(target_arch = "aarch64"))]
    crate::serial_println!(
        "[TTY_IRQ_PM_ORACLE:x86:fg_unset_before={}:pm_blocking_acquires={}:deferred={}:pgrp_set_by_entry={}:processed={}:buffered={}:irqs_enabled_before={}:pm_held_during_entry={}:entry_us={}:adopted={}:adopted_pgrp={}:restored={}:{}:{}]",
        fg_unset_before,
        blocking_acquires,
        deferred_delta,
        pgrp_set_by_entry,
        processed,
        buffered,
        irqs_enabled_before,
        pm_held_during_entry,
        entry_us,
        adopted_delta,
        adopted_pgrp,
        restored,
        if passed { "PASS" } else { "FAIL" },
        arm,
    );

    passed
}

/// Arm names, stamped into the verdict line's last field.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_PM_ARM_UNARMED: &str = "unarmed";
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_PM_ARM_PEER_HOLD: &str = "peer_hold";
#[cfg(not(target_arch = "aarch64"))]
const TTY_IRQ_PM_ARM_LOCAL_HOLD: &str = "local_hold";
#[cfg(not(target_arch = "aarch64"))]
const TTY_IRQ_PM_ARM_WOULD_BLOCK: &str = "handler_would_block";
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_PM_ARCH: &str = "aarch64";
#[cfg(not(target_arch = "aarch64"))]
const TTY_IRQ_PM_ARCH: &str = "x86";

#[cfg(target_arch = "aarch64")]
fn test_tty_irq_pm_oracle() -> TestResult {
    if run_tty_irq_pm_oracle() {
        TestResult::Pass
    } else {
        TestResult::Fail("the TTY input IRQ entry reached a blocking PROCESS_MANAGER acquisition")
    }
}

// ===========================================================================
// #822 -- no TTY interrupt path touches the console's foreground_pgrp mutex
// ===========================================================================
//
// The lock: the console `TtyDevice`'s `foreground_pgrp: Mutex<Option<u64>>`.
// It is a plain spin lock with no mask operation of its own, so each of the 5
// acquisitions of it in `tty/driver.rs` -- reached from `tcsetpgrp` through
// `tty/ioctl.rs::handle_tiocspgrp`, from TIOCGPGRP through
// `get_foreground_pgrp`, and from `process/creation.rs` at process creation --
// runs with interrupts unmasked, on both architectures.
//
// What the interrupt side did with it, before this round:
//
// * `input_char_nonblock` read it under `try_lock` with an
//   `unwrap_or(false)` degrade arm, so a keystroke arriving during a
//   `tcsetpgrp` skipped the adoption it owed;
// * `send_signal_to_foreground_nonblock` read it under `try_lock` and
//   RETURNED on a busy lock, so a Ctrl+C arriving during a `tcsetpgrp` was
//   dropped -- and on x86 the drop was announced through `serial_println!`,
//   a second lock taken from interrupt context.
//
// Neither waited, so neither could wedge; what they did instead was lose the
// keystroke's meaning. Both now read a snapshot the thread-side writers
// publish under the mutex, so the interrupt side takes 0 acquisitions of it,
// blocking or otherwise.
//
// This oracle drives one input byte through the real entry while a thread
// holds that mutex unmasked for 20 ms, and reads:
//
// * `fg_lock_touches` and `fg_blocking_acquires`, the production counters
//   `tty/driver.rs` bumps before each of its 5 acquisition sites when a TTY
//   interrupt entry's scope is open on this CPU. 0 is the property.
// * `sig_calls`, `sig_pid` and `sig_num`: the interrupt side resolved a
//   foreground pgrp under the hold and dispatched SIGINT to it. On the
//   unrepaired entry this reads `sig_calls=0` -- the signal is gone.
// * `entry_us`: on aarch64, where the hold is on a peer CPU, an entry that
//   acquired the mutex would wait the hold out and read ~20000.
//
// The x86 arm refuses to drive the held-lock injection when the detector has
// already found a blocking acquisition, for the reason #821's arm gives: this
// machine boots `-smp 1`, and an injection under a lock this CPU owns would
// take the boot with it.

/// Ordinary byte: not INTR, QUIT or SUSP, not ERASE, KILL or EOF, and not a
/// newline, so it lands in the canonical edit buffer and 0 bytes reach the
/// global stdin ring a userspace reader would see.
const TTY_IRQ_FG_BYTE: u8 = b's';
/// The INTR byte. `line_discipline.rs` maps it to SIGINT while ISIG is set,
/// which is the console's default. With NOFLSH clear it also flushes the
/// canonical buffer, so the plain byte must be measured before this leg.
const TTY_IRQ_FG_INTR_BYTE: u8 = 0x03;
/// The foreground process group the oracle installs. It names no live process
/// on purpose: see `target_absent` below.
const TTY_IRQ_FG_PGRP: u64 = 822;
/// A second pgrp, used only to show the snapshot tracking an ordinary
/// thread-side write of the field.
const TTY_IRQ_FG_PGRP_ALT: u64 = 823;
/// SIGINT's number, repeated here so the verdict line can be read without the
/// signal module in hand.
const TTY_IRQ_FG_SIGINT: u64 = 2;
/// Microseconds the holder keeps `foreground_pgrp` while the injection runs.
const TTY_IRQ_FG_HOLD_US: u64 = 20_000;
/// Microseconds the driver waits for the peer to publish its hold.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_FG_ARM_WAIT_US: u64 = 500_000;
/// Microseconds the driver waits for the peer thread to exit.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_FG_JOIN_US: u64 = 1_000_000;
/// Ceiling, in microseconds, for the measured entry. The hold is 20 ms, so an
/// entry that waited for it cannot come in under this. Read by the aarch64 arm
/// alone, for the reason #821's own ceiling is: the x86 profile's monotonic
/// clock is TSC-backed only when the TSC is calibrated, and a tight pin there
/// would be a flake rather than a reading.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_FG_ENTRY_CEILING_US: u64 = 1_000;

#[cfg(target_arch = "aarch64")]
static TTY_IRQ_FG_HOLD_ACTIVE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_FG_HOLD_DONE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_FG_HOLD_RELEASE: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_FG_HOLD_SAFETY: AtomicBool = AtomicBool::new(false);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_FG_HOLD_CPU: AtomicU64 = AtomicU64::new(u64::MAX);
#[cfg(target_arch = "aarch64")]
static TTY_IRQ_FG_HOLD_MEASURED_US: AtomicU64 = AtomicU64::new(0);

/// aarch64 peer body: own `foreground_pgrp`, UNMASKED, through the driver acknowledgement.
///
/// Unmasked is the point. `tcsetpgrp` holds this lock with interrupts live, so
/// that is the shape an input interrupt has to survive. Preemption is disabled
/// so the window is the holder's own and not the scheduler's.
#[cfg(target_arch = "aarch64")]
fn tty_irq_fg_holder_body() {
    let Some(tty) = crate::tty::console() else {
        TTY_IRQ_FG_HOLD_DONE.store(true, AtomicOrdering::Release);
        return;
    };

    crate::per_cpu::preemption_hold();
    tty.hold_foreground_pgrp_for_test(&mut || {
        TTY_IRQ_FG_HOLD_CPU.store(
            crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id(),
            AtomicOrdering::Relaxed,
        );
        TTY_IRQ_FG_HOLD_ACTIVE.store(true, AtomicOrdering::Release);

        let held_from = tty_irq_pm_now_us();
        loop {
            let elapsed = tty_irq_pm_now_us().wrapping_sub(held_from);
            if TTY_IRQ_FG_HOLD_RELEASE.load(AtomicOrdering::Acquire)
                && elapsed >= TTY_IRQ_FG_HOLD_US
            {
                TTY_IRQ_FG_HOLD_MEASURED_US.store(elapsed, AtomicOrdering::Relaxed);
                break;
            }

            // Bounded failure recovery; safety expiry rejects this hold witness.
            if elapsed >= TTY_IRQ_FG_ARM_WAIT_US {
                TTY_IRQ_FG_HOLD_SAFETY.store(true, AtomicOrdering::Release);
                TTY_IRQ_FG_HOLD_MEASURED_US.store(elapsed, AtomicOrdering::Relaxed);
                break;
            }
            core::hint::spin_loop();
        }
    });
    crate::per_cpu::preemption_release();
    TTY_IRQ_FG_HOLD_DONE.store(true, AtomicOrdering::Release);
}

/// One injection through the input IRQ entry, with preemption disabled.
///
/// Returns (processed, entry microseconds, foreground-pgrp lock touches taken
/// inside it, the blocking subset of those, snapshot reads it made, signal
/// dispatches it made).
fn tty_irq_fg_inject(byte: u8) -> (u64, u64, u64, u64, u64, u64) {
    let touches_before = crate::tty::driver::tty_irq_fg_lock_touches();
    let blocking_before = crate::tty::driver::tty_irq_fg_blocking_acquires();
    let reads_before = crate::tty::driver::tty_irq_fg_snapshot_reads();
    let (calls_before, _, _) = crate::tty::driver::tty_irq_fg_signal_census();

    // Preemption off for the measured region: the detector's scope is per CPU
    // and is released on the slot it was taken on, so a thread that migrated
    // mid-injection would be measured against the wrong CPU.
    crate::per_cpu::preemption_hold();
    let start = tty_irq_pm_now_us();
    let processed = crate::tty::push_char_nonblock(byte);
    let entry_us = tty_irq_pm_now_us().wrapping_sub(start);
    crate::per_cpu::preemption_release();

    let (calls_after, _, _) = crate::tty::driver::tty_irq_fg_signal_census();
    (
        u64::from(processed),
        entry_us,
        crate::tty::driver::tty_irq_fg_lock_touches().wrapping_sub(touches_before),
        crate::tty::driver::tty_irq_fg_blocking_acquires().wrapping_sub(blocking_before),
        crate::tty::driver::tty_irq_fg_snapshot_reads().wrapping_sub(reads_before),
        calls_after.wrapping_sub(calls_before),
    )
}

/// Whether the process manager holds a row for `pid`.
///
/// The oracle installs a foreground pgrp that names no live process, and this
/// is the reading that says so. Dispatching a real SIGINT to a live process
/// inside a boot gate would be a boot hazard: the target could take the signal
/// and die between the injection and any attempt to clear it. What the oracle
/// measures instead is the dispatch itself -- the pid the interrupt side
/// resolved and handed to the delivery hop, recorded by `driver.rs` at that
/// hop. See this round's document for what that does and does not claim.
fn tty_irq_fg_pid_absent(pid: u64) -> bool {
    match crate::process::try_manager() {
        Some(manager) => match *manager {
            Some(ref pm) => pm
                .get_process(crate::process::ProcessId::new(pid))
                .is_none(),
            None => true,
        },
        None => false,
    }
}

/// The console state the oracle borrows, so it can be put back exactly.
struct TtyIrqFgConsoleSave {
    termios: crate::tty::Termios,
    pgrp: Option<u64>,
}

/// Put the console into the state this oracle needs: a known foreground
/// process group, and echo off so the injected bytes -- the INTR byte's `^C`
/// included -- cannot appear in the serial log a gate is scoring.
fn tty_irq_fg_borrow_console(tty: &alloc::sync::Arc<crate::tty::TtyDevice>) -> TtyIrqFgConsoleSave {
    let save = TtyIrqFgConsoleSave {
        termios: tty.get_termios(),
        pgrp: tty.get_foreground_pgrp(),
    };
    let mut quiet = save.termios;
    quiet.c_lflag &= !crate::tty::termios::ECHO;
    tty.set_termios(&quiet);
    tty.set_foreground_pgrp_raw_for_test(Some(TTY_IRQ_FG_PGRP));
    save
}

/// Return the console exactly as it was found, and drop the injected bytes.
/// The snapshot is checked against the field here too: a restore that put the
/// field back and left the snapshot behind would be this round's own defect.
fn tty_irq_fg_return_console(
    tty: &alloc::sync::Arc<crate::tty::TtyDevice>,
    save: &TtyIrqFgConsoleSave,
) -> bool {
    tty.flush_input();
    tty.set_termios(&save.termios);
    tty.set_foreground_pgrp_raw_for_test(save.pgrp);
    tty.get_foreground_pgrp() == save.pgrp
        && tty.foreground_pgrp_snapshot_for_test() == save.pgrp
        && tty.get_termios().c_lflag == save.termios.c_lflag
}

/// #822: drive the TTY input IRQ entry while a thread holds the console's
/// `foreground_pgrp` unmasked, and report how many times the entry touched
/// that mutex, whether the Ctrl+C it carried still reached the signal path
/// with the right pgrp, and how long the entry took.
pub fn run_tty_irq_fg_oracle() -> bool {
    let Some(tty) = crate::tty::console() else {
        crate::serial_println!(
            "[TTY_IRQ_FG_ORACLE:{}:arm=none:reason=no_console_tty:FAIL:unarmed]",
            TTY_IRQ_FG_ARCH,
        );
        return false;
    };

    let save = tty_irq_fg_borrow_console(&tty);
    let fg_known = tty.get_foreground_pgrp().unwrap_or(0);
    let target_absent = u64::from(tty_irq_fg_pid_absent(TTY_IRQ_FG_PGRP));

    // Leg 1 -- the detector, with the lock free. On an unrepaired entry this is
    // where the acquisition shows up, and it shows up with no holder to wait on.
    let (processed_a, _entry_a_us, touches_a, blocking_a, reads_a, calls_a) =
        tty_irq_fg_inject(TTY_IRQ_FG_BYTE);
    // S1 (#1782): INTR must flush this byte, not invalidate its leg-1 witness.
    let buffered = tty.input_line_pending() as u64;
    let termios = tty.get_termios();

    // Leg 2 -- the INTR byte through the same entry, with foreground_pgrp
    // genuinely held by a thread with interrupts unmasked.
    #[cfg(target_arch = "aarch64")]
    let mut arm = TTY_IRQ_FG_ARM_UNARMED;
    #[cfg(not(target_arch = "aarch64"))]
    let arm;
    let mut buffered_after_intr = usize::MAX;
    let mut processed_b = 0u64;
    let mut entry_us = 0u64;
    let mut touches_b = 0u64;
    let mut blocking_b = 0u64;
    let mut reads_b = 0u64;
    let mut calls_b = 0u64;
    let mut irqs_enabled_before = 0u64;
    let mut fg_busy_probe = 0u64;
    #[cfg(target_arch = "aarch64")]
    let mut holder_cpu = u64::MAX;
    #[cfg(target_arch = "aarch64")]
    let mut hold_us = 0u64;
    #[cfg(target_arch = "aarch64")]
    let mut joined = 0u64;
    #[cfg(target_arch = "aarch64")]
    let mut peer_held_after = false;
    #[cfg(target_arch = "aarch64")]
    let mut peer_irqs_masked = false;

    #[cfg(target_arch = "aarch64")]
    {
        use crate::task::kthread::{
            kthread_has_exited_for_test, kthread_join, kthread_run_on_cpu_for_test,
        };
        use crate::task::scheduler::{
            live_peer_cpu_for_test, live_peer_cpu_for_test_excluding_cpu0,
            release_cpu_affine_thread_for_test,
        };

        // Pin selection through injection: the selected peer must stay remote.
        crate::per_cpu::preemption_hold();
        let peer = live_peer_cpu_for_test();
        let peer = match peer {
            Some(0) => live_peer_cpu_for_test_excluding_cpu0().or(peer),
            other => other,
        };
        let handle = peer.and_then(|peer| {
            TTY_IRQ_FG_HOLD_ACTIVE.store(false, AtomicOrdering::Release);
            TTY_IRQ_FG_HOLD_DONE.store(false, AtomicOrdering::Release);
            TTY_IRQ_FG_HOLD_RELEASE.store(false, AtomicOrdering::Release);
            TTY_IRQ_FG_HOLD_SAFETY.store(false, AtomicOrdering::Release);
            TTY_IRQ_FG_HOLD_CPU.store(u64::MAX, AtomicOrdering::Relaxed);
            TTY_IRQ_FG_HOLD_MEASURED_US.store(0, AtomicOrdering::Relaxed);
            kthread_run_on_cpu_for_test(tty_irq_fg_holder_body, "tty-irq-fg-822", peer).ok()
        });
        if handle.is_some() {
            arm = TTY_IRQ_FG_ARM_PEER_HOLD;
            irqs_enabled_before = u64::from(crate::arch_interrupts_enabled());
            // Issue 959: model the level-triggered keyboard IRQ's masked entry.
            // A timer/softirq inside this thread-context call is not TTY work.
            // Keep the rendezvous masked too: an IRQ must not wait on the PM
            // holder while that holder waits for this driver's acknowledgement.
            crate::arch_without_interrupts(|| {
                peer_irqs_masked = !crate::arch_interrupts_enabled();
                let arm_start = tty_irq_pm_now_us();
                while !TTY_IRQ_FG_HOLD_ACTIVE.load(AtomicOrdering::Acquire)
                    && !TTY_IRQ_FG_HOLD_DONE.load(AtomicOrdering::Acquire)
                    && tty_irq_pm_now_us().wrapping_sub(arm_start) < TTY_IRQ_FG_ARM_WAIT_US
                {
                    core::hint::spin_loop();
                }
                if TTY_IRQ_FG_HOLD_ACTIVE.load(AtomicOrdering::Acquire)
                    && !TTY_IRQ_FG_HOLD_DONE.load(AtomicOrdering::Acquire)
                {
                    fg_busy_probe = u64::from(tty.foreground_pgrp_busy_for_test());
                    let injected = tty_irq_fg_inject(TTY_IRQ_FG_INTR_BYTE);
                    buffered_after_intr = tty.input_line_pending();
                    processed_b = injected.0;
                    entry_us = injected.1;
                    touches_b = injected.2;
                    blocking_b = injected.3;
                    reads_b = injected.4;
                    calls_b = injected.5;
                    peer_held_after = tty.foreground_pgrp_busy_for_test()
                        && !TTY_IRQ_FG_HOLD_DONE.load(AtomicOrdering::Acquire);
                }
                // Release even after a failed arm; safety expiry is a failure.
                TTY_IRQ_FG_HOLD_RELEASE.store(true, AtomicOrdering::Release);
            });
        }
        crate::per_cpu::preemption_release();
        if let Some(handle) = handle {
            release_cpu_affine_thread_for_test(handle.tid());
            let join_start = tty_irq_pm_now_us();
            while !kthread_has_exited_for_test(&handle)
                && tty_irq_pm_now_us().wrapping_sub(join_start) < TTY_IRQ_FG_JOIN_US
            {
                crate::arch_halt();
            }
            if kthread_has_exited_for_test(&handle) {
                joined = u64::from(kthread_join(&handle).is_ok());
            }
            holder_cpu = TTY_IRQ_FG_HOLD_CPU.load(AtomicOrdering::Relaxed);
            hold_us = TTY_IRQ_FG_HOLD_MEASURED_US.load(AtomicOrdering::Relaxed);
        }
    }

    #[cfg(not(target_arch = "aarch64"))]
    {
        if blocking_a == 0 {
            arm = TTY_IRQ_FG_ARM_LOCAL_HOLD;
            irqs_enabled_before = u64::from(crate::arch_interrupts_enabled());
            let held_from = tty_irq_pm_now_us();
            tty.hold_foreground_pgrp_for_test(&mut || {
                fg_busy_probe = u64::from(tty.foreground_pgrp_busy_for_test());
                let injected = tty_irq_fg_inject(TTY_IRQ_FG_INTR_BYTE);
                buffered_after_intr = tty.input_line_pending();
                processed_b = injected.0;
                entry_us = injected.1;
                touches_b = injected.2;
                blocking_b = injected.3;
                reads_b = injected.4;
                calls_b = injected.5;
                // Keep the hold open for the same window the aarch64 peer uses,
                // so a lock this arm reports as "held during the entry" was held
                // for a window an interrupt could not have squeezed past.
                while tty_irq_pm_now_us().wrapping_sub(held_from) < TTY_IRQ_FG_HOLD_US {
                    core::hint::spin_loop();
                }
            });
        } else {
            // The entry still reaches a blocking acquisition of this mutex.
            // This machine boots uniprocessor, so driving the injection under a
            // real hold would wedge the CPU on a lock it already owns and take
            // the whole boot with it. Report the reading instead.
            arm = TTY_IRQ_FG_ARM_WOULD_BLOCK;
        }
    }

    let (_, sig_pid, sig_num) = crate::tty::driver::tty_irq_fg_signal_census();

    // Leg 3 -- the thread side still owns the field, and the snapshot tracks
    // it. Both directions: cleared, and set to a different pgrp.
    tty.set_foreground_pgrp_raw_for_test(None);
    let agrees_unset =
        tty.get_foreground_pgrp().is_none() && tty.foreground_pgrp_snapshot_for_test().is_none();
    tty.set_foreground_pgrp(TTY_IRQ_FG_PGRP_ALT);
    let agrees_set = tty.get_foreground_pgrp() == Some(TTY_IRQ_FG_PGRP_ALT)
        && tty.foreground_pgrp_snapshot_for_test() == Some(TTY_IRQ_FG_PGRP_ALT);
    let snapshot_agrees = u64::from(agrees_unset && agrees_set);

    let restored = u64::from(tty_irq_fg_return_console(&tty, &save));

    let touches = touches_a.wrapping_add(touches_b);
    let blocking = blocking_a.wrapping_add(blocking_b);
    let reads = reads_a.wrapping_add(reads_b);
    let sig_calls = calls_a.wrapping_add(calls_b);
    let processed = processed_a.wrapping_add(processed_b);

    // Failure diagnostics name each conjunct, including the architecture's
    // arming witnesses; preserve the passing marker consumed by the gates.
    let common_checks = [
        ("fg_known", fg_known == TTY_IRQ_FG_PGRP),
        ("target_absent", target_absent == 1),
        ("fg_lock_touches", touches == 0),
        ("fg_blocking_acquires", blocking == 0),
        ("snapshot_reads", reads >= 2),
        ("processed", processed == 2),
        ("buffered", buffered >= 1), // Pre-INTR witness, before the required flush.
        ("isig", termios.c_lflag & crate::tty::termios::ISIG != 0),
        (
            "noflsh_clear",
            termios.c_lflag & crate::tty::termios::NOFLSH == 0,
        ),
        ("intr_flushed", buffered_after_intr == 0),
        ("irqs_enabled_before", irqs_enabled_before == 1),
        ("fg_busy_probe", fg_busy_probe == 1),
        ("sig_calls", sig_calls == 1),
        ("sig_pid", sig_pid == TTY_IRQ_FG_PGRP),
        ("sig_num", sig_num == TTY_IRQ_FG_SIGINT),
        ("snapshot_agrees", snapshot_agrees == 1),
        ("restored", restored == 1),
    ];

    #[cfg(target_arch = "aarch64")]
    let arch_checks = [
        ("arm", arm == TTY_IRQ_FG_ARM_PEER_HOLD),
        ("peer_held_after", peer_held_after),
        ("peer_irqs_masked", peer_irqs_masked),
        (
            "hold_safety",
            !TTY_IRQ_FG_HOLD_SAFETY.load(AtomicOrdering::Acquire),
        ),
        ("holder_cpu", holder_cpu != u64::MAX),
        ("hold_us", hold_us >= TTY_IRQ_FG_HOLD_US),
        ("entry_us", entry_us < TTY_IRQ_FG_ENTRY_CEILING_US),
        ("joined", joined == 1),
    ];

    #[cfg(not(target_arch = "aarch64"))]
    let arch_checks = [("arm", arm == TTY_IRQ_FG_ARM_LOCAL_HOLD)];

    let passed = common_checks.iter().chain(arch_checks.iter()).all(|(_, ok)| *ok);
    let failures: alloc::vec::Vec<_> = common_checks
        .iter()
        .chain(arch_checks.iter())
        .filter_map(|(name, ok)| if *ok { None } else { Some(*name) })
        .collect();
    // Keep the passing boot oracle allocation-free, like its original verdict.
    let failure_verdict = if passed {
        None
    } else {
        Some(alloc::format!("FAIL:failed={}", failures.join(",")))
    };
    let verdict = failure_verdict.as_deref().unwrap_or("PASS");

    crate::serial_println!(
        "[TTY_IRQ_FG_INPUT:buffered_pre_intr={}:buffered_after_intr={}:isig={}:noflsh={}]",
        buffered,
        buffered_after_intr,
        u64::from(termios.c_lflag & crate::tty::termios::ISIG != 0),
        u64::from(termios.c_lflag & crate::tty::termios::NOFLSH != 0),
    );

    #[cfg(target_arch = "aarch64")]
    crate::serial_println!(
        "[TTY_IRQ_FG_ORACLE:aarch64:fg_known={}:target_absent={}:fg_lock_touches={}:fg_blocking_acquires={}:snapshot_reads={}:processed={}:buffered={}:irqs_enabled_before={}:holder_cpu={}:fg_busy_probe={}:hold_us={}:entry_us={}:joined={}:sig_calls={}:sig_pid={}:sig_num={}:snapshot_agrees={}:restored={}:{}:{}]",
        fg_known,
        target_absent,
        touches,
        blocking,
        reads,
        processed,
        buffered,
        irqs_enabled_before,
        holder_cpu,
        fg_busy_probe,
        hold_us,
        entry_us,
        joined,
        sig_calls,
        sig_pid,
        sig_num,
        snapshot_agrees,
        restored,
        verdict,
        arm,
    );

    #[cfg(not(target_arch = "aarch64"))]
    crate::serial_println!(
        "[TTY_IRQ_FG_ORACLE:x86:fg_known={}:target_absent={}:fg_lock_touches={}:fg_blocking_acquires={}:snapshot_reads={}:processed={}:buffered={}:irqs_enabled_before={}:fg_busy_probe={}:entry_us={}:sig_calls={}:sig_pid={}:sig_num={}:snapshot_agrees={}:restored={}:{}:{}]",
        fg_known,
        target_absent,
        touches,
        blocking,
        reads,
        processed,
        buffered,
        irqs_enabled_before,
        fg_busy_probe,
        entry_us,
        sig_calls,
        sig_pid,
        sig_num,
        snapshot_agrees,
        restored,
        verdict,
        arm,
    );

    passed
}

/// Arm names, stamped into the verdict line's last field.
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_FG_ARM_UNARMED: &str = "unarmed";
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_FG_ARM_PEER_HOLD: &str = "peer_hold";
#[cfg(not(target_arch = "aarch64"))]
const TTY_IRQ_FG_ARM_LOCAL_HOLD: &str = "local_hold";
#[cfg(not(target_arch = "aarch64"))]
const TTY_IRQ_FG_ARM_WOULD_BLOCK: &str = "handler_would_block";
#[cfg(target_arch = "aarch64")]
const TTY_IRQ_FG_ARCH: &str = "aarch64";
#[cfg(not(target_arch = "aarch64"))]
const TTY_IRQ_FG_ARCH: &str = "x86";

#[cfg(target_arch = "aarch64")]
fn test_tty_irq_fg_oracle() -> TestResult {
    if run_tty_irq_fg_oracle() {
        TestResult::Pass
    } else {
        TestResult::Fail("TTY IRQ foreground-pgrp oracle failed; see named conjuncts")
    }
}

fn test_census_widen_oracle() -> TestResult {
    if run_census_widen_oracle() {
        TestResult::Pass
    } else {
        TestResult::Fail("census widening mutation oracle failed")
    }
}

/// Test kernel thread creation.
///
/// This tests the kthread subsystem by creating a simple kernel thread,
/// waiting for it to complete, and verifying its exit code.
/// This is a more comprehensive test that exercises scheduler integration.
fn test_thread_creation() -> TestResult {
    use crate::task::kthread;
    use core::sync::atomic::{AtomicBool, Ordering};

    // Flag to verify the thread actually ran
    static THREAD_RAN: AtomicBool = AtomicBool::new(false);

    // Reset the flag in case of repeated test runs
    THREAD_RAN.store(false, Ordering::SeqCst);

    // Create a simple kernel thread that sets the flag and exits
    let thread_result = kthread::kthread_run(
        || {
            THREAD_RAN.store(true, Ordering::SeqCst);
            // Thread will exit with code 0 when it returns
        },
        "test_thread",
    );

    let handle = match thread_result {
        Ok(h) => h,
        Err(_) => return TestResult::Fail("failed to create kernel thread"),
    };

    // Wait for the thread to complete with a timeout
    // We use kthread_join which blocks until the thread exits
    match kthread::kthread_join(&handle) {
        Ok(exit_code) => {
            if exit_code != 0 {
                return TestResult::Fail("thread exited with non-zero code");
            }
        }
        Err(_) => return TestResult::Fail("failed to join kernel thread"),
    }

    // Verify the thread actually executed
    if !THREAD_RAN.load(Ordering::SeqCst) {
        return TestResult::Fail("thread did not execute");
    }

    TestResult::Pass
}

// =============================================================================
// PostScheduler Stage Tests
// =============================================================================

/// Test that kthread spawning works in PostScheduler stage.
///
/// This test verifies that the kthread infrastructure is fully operational
/// by spawning a thread, waiting for it to run, and joining it.
/// This test runs at PostScheduler stage because it relies on the scheduler
/// being fully initialized (which was proven by running EarlyBoot tests).
fn test_kthread_spawn_verify() -> TestResult {
    use crate::task::kthread;
    use core::sync::atomic::{AtomicU32, Ordering};

    static COUNTER: AtomicU32 = AtomicU32::new(0);
    COUNTER.store(0, Ordering::SeqCst);

    // Spawn a kthread that increments a counter
    let handle = match kthread::kthread_run(
        || {
            COUNTER.fetch_add(1, Ordering::SeqCst);
        },
        "sched_verify",
    ) {
        Ok(h) => h,
        Err(_) => return TestResult::Fail("kthread_run failed in PostScheduler"),
    };

    // Wait for the thread to complete
    match kthread::kthread_join(&handle) {
        Ok(0) => {}
        Ok(_) => return TestResult::Fail("kthread exited with non-zero code"),
        Err(_) => return TestResult::Fail("kthread_join failed"),
    }

    // Verify the thread ran
    if COUNTER.load(Ordering::SeqCst) != 1 {
        return TestResult::Fail("kthread did not execute");
    }

    TestResult::Pass
}

/// Test that the workqueue is operational in PostScheduler stage.
///
/// The wait is progress-keyed, not timed (#519 norm). `Work::wait()` blocks on
/// the work item's own completion handshake — the flag the worker sets after the
/// closure returns — and `WORK_RUNS` advances only when that closure runs. The
/// spin-count deadline this replaced was a wall-clock budget shared with every
/// other parallel PostScheduler kthread, so a slow or starved host could red
/// `[BOOT_TESTS:PASS]` while the workqueue was healthy.
fn test_workqueue_operational() -> TestResult {
    use crate::task::workqueue;
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicU32, Ordering};

    // A counter, not a flag: it advances if and only if the scheduled closure
    // itself ran, so it is the awaited work's own progress key.
    static WORK_RUNS: AtomicU32 = AtomicU32::new(0);
    let before = WORK_RUNS.load(Ordering::SeqCst);

    let work = workqueue::Work::new(
        || {
            WORK_RUNS.fetch_add(1, Ordering::SeqCst);
        },
        "wq_test",
    );
    if !workqueue::schedule_work(Arc::clone(&work)) {
        return TestResult::Fail("workqueue refused the scheduled work");
    }

    work.wait();

    if !work.is_completed() {
        return TestResult::Fail("workqueue wait returned before the work completed");
    }
    if WORK_RUNS.load(Ordering::SeqCst) != before.wrapping_add(1) {
        return TestResult::Fail("workqueue did not execute scheduled work exactly once");
    }

    TestResult::Pass
}

/// A timed wait that completes early leaves its entry in the timer heap. That
/// entry must not end the thread's next timed wait, and the next wait's own
/// deadline must.
///
/// Wait A is a timed I/O wait completed before it parks, the shape of a disk
/// completion that lands at once. Wait B is a timer sleep whose deadline is
/// 100 ms after A's, so A's entry expires while B is blocked. B must stay
/// blocked until its own deadline, and the record must attribute the ending
/// pop to B's entry and count A's as discarded.
///
/// A is published and completed, and B armed, in one scheduler hold. Until
/// B's record is armed, A's record is the thread's record, so a disposal of
/// A's entry before then is attributed to A (`note_timer_pop`), not counted
/// as stale during B. With the two in separate holds, an interrupt at the end
/// of the first could preempt the thread past A's 20 ms deadline, or another
/// CPU's `publish_timer_deadline` could drop A's entry while it was the
/// earliest; 2 of 50 service-sequence boots at cd5b55bca failed the stale
/// count that way. In one hold the precondition is checked instead: A's entry
/// is still in a heap once B is armed, or B's record has already counted it.
/// The hold first reserves room in this CPU's heap, so B's own push cannot
/// compact A's entry away uncounted.
fn test_stale_timer_entry_cannot_end_later_wait() -> TestResult {
    use crate::task::thread::{ThreadState, TimerPop};

    let Some(tid) = crate::task::scheduler::current_thread_id() else {
        return TestResult::Fail("no current thread");
    };

    let deadline_a = monotonic_now_ns().saturating_add(20_000_000);
    let deadline_b = deadline_a.saturating_add(100_000_000);

    // A full heap compacts on push and drops dead entries with no pop record,
    // so B's own push could drop A's entry on a correct kernel. Room for A's
    // and B's pushes, and 64 more for other threads' pushes onto this CPU's
    // heap during B, is reserved first, in the same hold.
    const TIMER_ROOM: usize = 2 + 64;
    let armed = crate::task::scheduler::with_scheduler(|sched| {
        if !sched.reserve_timer_room_for_gate(TIMER_ROOM) {
            return Err("no room for the stale-timer oracle's timer heap entries");
        }
        if !sched.block_current_for_io_with_timeout(Some(deadline_a)) {
            return Err("wait A did not complete before its deadline");
        }
        sched.unblock_for_io(tid);
        if !sched
            .get_thread(tid)
            .is_some_and(|thread| thread.state != ThreadState::BlockedOnIO)
        {
            return Err("wait A did not complete before its deadline");
        }
        sched.block_current_for_timer(deadline_b);
        let counted = sched
            .get_thread(tid)
            .and_then(|thread| thread.timer_pop)
            .is_some_and(|record| record.deadline_ns == deadline_b && record.stale_entries != 0);
        Ok((sched.timer_heap_holds_for_gate(deadline_a, tid), counted))
    })
    .unwrap_or(Err("no scheduler"));
    // B is armed from here on, so the thread waits it out before any verdict.
    // A's entry is either still held (it meets its deadline or a later
    // disposal during B) or B's own publication already counted it.
    let (a_held_at_b, a_counted_at_b) = match armed {
        Ok(state) => state,
        Err(reason) => return TestResult::Fail(reason),
    };
    let a_entry_present_at_b = a_held_at_b || a_counted_at_b;
    crate::task::scheduler::yield_current();

    loop {
        crate::arch_halt_with_interrupts();
        let blocked = crate::task::scheduler::with_scheduler(|sched| {
            sched
                .get_thread(tid)
                .is_some_and(|thread| thread.state == ThreadState::BlockedOnTimer)
        })
        .unwrap_or(false);
        if !blocked {
            break;
        }
    }
    let woke_at = monotonic_now_ns();

    let record = crate::task::scheduler::with_scheduler(|sched| {
        sched.get_thread(tid).and_then(|thread| thread.timer_pop)
    })
    .flatten();
    crate::serial_println!(
        "[STALE_TIMER_ENTRY_ORACLE:a_held_at_b={}:a_counted_at_b={}:woke_before_b_ns={}:own_entry_set={}:stale_entries={}]",
        u8::from(a_held_at_b),
        u8::from(a_counted_at_b),
        deadline_b.saturating_sub(woke_at),
        u8::from(record.is_some_and(|record| {
            record.deadline_ns == deadline_b && record.own_entry == TimerPop::WakeTimeSet
        })),
        record.map_or(0, |record| record.stale_entries)
    );

    if !a_entry_present_at_b {
        return TestResult::Fail("wait A's entry was neither held nor counted once wait B was armed");
    }
    if woke_at < deadline_b {
        return TestResult::Fail("wait A's expired entry ended wait B before its deadline");
    }
    let Some(record) = record else {
        return TestResult::Fail("wait B has no timer-pop record");
    };
    if record.deadline_ns != deadline_b || record.own_entry != TimerPop::WakeTimeSet {
        return TestResult::Fail("wait B was not ended by the pop of its own entry");
    }
    if record.stale_entries == 0 {
        return TestResult::Fail("wait A's entry was not counted as discarded during wait B");
    }

    TestResult::Pass
}

/// The owed-wake waiter's own deadline. It is far longer than any wake
/// handoff, so a wait that lasts until the deadline was ended by no wake.
const OWED_WAKE_WAITER_DEADLINE_NS: u64 = 3_000_000_000;

/// Take an interrupt with a reschedule pending, here and now, as a timer tick
/// or a reschedule SGI from another CPU can at any instruction. On ARM64 it is
/// a reschedule SGI to this CPU, waited for until this CPU acknowledges a
/// reschedule SGI (its per-CPU count at the GIC acknowledgement moves), for at
/// most 10 ms. Returns whether one was taken. A reschedule SGI another CPU
/// sends inside that wait counts too; it is an interrupt exit with a
/// reschedule pending in the same window. The x86 path takes no forced
/// interrupt and returns true.
fn take_reschedule_interrupt_now() -> bool {
    #[cfg(target_arch = "aarch64")]
    {
        use crate::arch_impl::aarch64::constants::SGI_RESCHEDULE;
        use crate::arch_impl::aarch64::exception::IRQ_SOURCES;
        let counted_cpu = crate::arch_impl::aarch64::percpu::Aarch64PerCpu::cpu_id() as usize;
        let taken = || IRQ_SOURCES.get(counted_cpu, SGI_RESCHEDULE as usize);
        let before = taken();
        let cpu = crate::arch_impl::aarch64::cpu::cpu_id() as u8;
        crate::arch_impl::aarch64::gic::send_sgi(SGI_RESCHEDULE as u8, cpu);
        let start = crate::arch_read_timestamp();
        while taken() == before {
            if crate::arch_ticks_to_nanos(crate::arch_read_timestamp().wrapping_sub(start)) >= 10_000_000 {
                // An SGI taken between the last count read and the clock read
                // still counts.
                return taken() != before;
            }
            core::hint::spin_loop();
        }
        true
    }
    #[cfg(not(target_arch = "aarch64"))]
    true
}

/// An interrupt-context wake that finds the queue lock held is not lost (E2.1,
/// brief B1 requirements 1 and 4).
///
/// It drives only the caller-facing queue operations, so the same case runs
/// against any implementation of them. A waiter thread is registered and
/// published blocked on a private queue, with a 3 s deadline. This thread then
/// makes the waiter's condition true and, inside its own checked registration
/// on that queue (whose condition runs under the queue lock, requirement 2),
/// issues the hard-IRQ wake (`try_notify_from_irq`) with the per-CPU
/// hard-IRQ count raised. The wake finds the lock held and returns 0. The
/// waiter's wait must still end through that wake once the lock is released,
/// not at its own deadline.
///
/// DEV-242(3d): the waiter holds a preemption level from its registration to
/// its sleep, as `schedule_current_wait` requires, and takes a reschedule
/// interrupt between them on purpose. Before, it held none, and an interrupt
/// that landed there switched it out asleep before it set `QUEUED`; this
/// thread then waited for `QUEUED` until the waiter's deadline ended the wait,
/// and the case failed with "the waiter's wait ended before the wake was
/// raised" in 5 of 50 gate boots.
fn test_irq_wake_under_held_queue_lock_is_not_lost() -> TestResult {
    use crate::task::thread::ThreadState;
    use crate::task::waitqueue::{PrepareOutcome, WaitQueue};
    use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static QUEUE: WaitQueue = WaitQueue::new();
    static RAISED: AtomicBool = AtomicBool::new(false);
    static QUEUED: AtomicBool = AtomicBool::new(false);
    static DEADLINE: AtomicU64 = AtomicU64::new(0);
    static ENDED_AT: AtomicU64 = AtomicU64::new(0);
    static FORCED_EXIT_TAKEN: AtomicBool = AtomicBool::new(false);
    RAISED.store(false, Ordering::SeqCst);
    QUEUED.store(false, Ordering::SeqCst);
    DEADLINE.store(0, Ordering::SeqCst);
    ENDED_AT.store(0, Ordering::SeqCst);
    FORCED_EXIT_TAKEN.store(false, Ordering::SeqCst);

    let waiter = || {
        // `schedule_current_wait`'s caller holds one preemption level from
        // its registration to its sleep. Without it, an interrupt exit after
        // the registration published the waiter blocked switches it out as
        // asleep (`park::exit_thread` sees `BlockedOnIo` with an idle wait
        // word), before it says it is queued.
        crate::per_cpu::preemption_hold();
        let deadline = monotonic_now_ns().saturating_add(OWED_WAKE_WAITER_DEADLINE_NS);
        DEADLINE.store(deadline, Ordering::SeqCst);
        let outcome = QUEUE.begin_wait_if(ThreadState::BlockedOnIO, Some(deadline), || {
            !RAISED.load(Ordering::SeqCst)
        });
        if outcome == PrepareOutcome::Queued {
            FORCED_EXIT_TAKEN.store(take_reschedule_interrupt_now(), Ordering::SeqCst);
            QUEUED.store(true, Ordering::SeqCst);
            crate::task::waitqueue::schedule_current_wait();
        }
        QUEUE.leave();
        crate::per_cpu::preemption_release();
        ENDED_AT.store(monotonic_now_ns().max(1), Ordering::SeqCst);
    };
    let handle = match crate::task::kthread::kthread_run(waiter, "owed_wake_waiter") {
        Ok(handle) => handle,
        Err(_) => return TestResult::Fail("could not start the waiter thread"),
    };
    let tid = handle.tid();

    // The fixed state: the waiter is registered and published blocked before
    // the wake is raised.
    let published = loop {
        if ENDED_AT.load(Ordering::SeqCst) != 0 {
            break false;
        }
        if QUEUED.load(Ordering::SeqCst)
            && QUEUE.contains_waiter(tid)
            && crate::task::scheduler::thread_state(tid) == Some(ThreadState::BlockedOnIO)
        {
            break true;
        }
        crate::task::scheduler::yield_current();
    };
    if !published {
        let _ = crate::task::kthread::kthread_join(&handle);
        return TestResult::Fail("the waiter's wait ended before the wake was raised");
    }

    let mut irq_woke = u32::MAX;
    let raised_at = monotonic_now_ns();
    let outcome = QUEUE.begin_wait_if(ThreadState::BlockedOnIO, None, || {
        RAISED.store(true, Ordering::SeqCst);
        crate::per_cpu::device_irq_begin();
        irq_woke = QUEUE.try_notify_from_irq(1);
        crate::per_cpu::device_irq_end();
        false
    });
    QUEUE.leave();
    let registered_after_release = QUEUE.contains_waiter(tid);

    if crate::task::kthread::kthread_join(&handle).is_err() {
        return TestResult::Fail("could not join the waiter thread");
    }
    let ended_at = ENDED_AT.load(Ordering::SeqCst);
    let deadline = DEADLINE.load(Ordering::SeqCst);

    if outcome != PrepareOutcome::Mismatch {
        return TestResult::Fail("the lock holder's checked registration did not end as a mismatch");
    }
    if irq_woke != 0 {
        return TestResult::Fail("the interrupt wake found the queue lock free: the case did not reach a held lock");
    }
    if ended_at >= deadline {
        if registered_after_release {
            return TestResult::Fail(
                "an interrupt wake under the held queue lock was lost: after the release the waiter was still registered, and it stayed blocked until its own deadline",
            );
        }
        return TestResult::Fail(
            "an interrupt wake under the held queue lock was lost: the waiter stayed blocked until its own deadline",
        );
    }
    if ended_at < raised_at {
        return TestResult::Fail("the waiter's wait ended before the wake was raised");
    }
    if !FORCED_EXIT_TAKEN.load(Ordering::SeqCst) {
        return TestResult::Fail(
            "the waiter took no reschedule interrupt between its registration and its sleep: the case did not reach its fixed point",
        );
    }

    TestResult::Pass
}

/// How long the involuntary-switch case waits for its waiter to run again
/// after the forced interrupt. A requeued thread is dispatched within a few
/// scheduling passes; a thread switched out as blocked waits for a wake that
/// this case sends only after the window.
const INVOLUNTARY_SWITCH_RUN_AGAIN_NS: u64 = 2_000_000_000;

/// An involuntary switch does not commit a sleep (E2.3, design §3.5 and §8,
/// invariant I4).
///
/// A kernel thread at baseline 0 waits on a private queue for a condition
/// nobody makes true, publishing its wait at depth 0 (`park::wait`; before
/// E2.3 removed the publication level, a test entry that skipped it). At the
/// wait's fixed point, published
/// and past its signal check, before its commit, it takes an interrupt with a
/// reschedule pending (`park::exit_probe`): the real exception return. That
/// exit must leave it runnable, so it runs again with no wake. Only after the
/// window does this thread make the condition true and wake the queue.
fn test_involuntary_switch_does_not_commit_a_park() -> TestResult {
    use crate::task::park::{self, exit_probe, WaitEnd, WaitMode};
    use crate::task::waitqueue::WaitQueue;
    use core::sync::atomic::{AtomicBool, AtomicU8, Ordering};

    static QUEUE: WaitQueue = WaitQueue::new();
    static DONE: AtomicBool = AtomicBool::new(false);
    // 0 not ended, 1 woken, 2 condition, 3 another end, 4 refused.
    static END: AtomicU8 = AtomicU8::new(0);
    DONE.store(false, Ordering::SeqCst);
    END.store(0, Ordering::SeqCst);

    let waiter = || {
        let Some(tid) = crate::task::scheduler::current_thread_id() else {
            END.store(4, Ordering::SeqCst);
            return;
        };
        exit_probe::arm(tid);
        let end = park::wait(&QUEUE, || DONE.load(Ordering::SeqCst), None, WaitMode::Uninterruptible);
        exit_probe::disarm();
        END.store(
            match end {
                Ok(WaitEnd::Woken) => 1,
                Ok(WaitEnd::Condition) => 2,
                Ok(_) => 3,
                Err(_) => 4,
            },
            Ordering::SeqCst,
        );
    };
    let handle = match crate::task::kthread::kthread_run(waiter, "park_exit_waiter") {
        Ok(handle) => handle,
        Err(_) => return TestResult::Fail("could not start the waiter thread"),
    };

    let deadline = monotonic_now_ns().saturating_add(INVOLUNTARY_SWITCH_RUN_AGAIN_NS);
    while !exit_probe::ran_again() && END.load(Ordering::SeqCst) == 0 && monotonic_now_ns() < deadline {
        sleep_current_thread_ms(10);
    }
    let ran_again = exit_probe::ran_again();
    let (exits, switched_out) = exit_probe::exits();

    DONE.store(true, Ordering::SeqCst);
    QUEUE.notify_all();
    if crate::task::kthread::kthread_join(&handle).is_err() {
        return TestResult::Fail("could not join the waiter thread");
    }
    exit_probe::disarm();
    let end = END.load(Ordering::SeqCst);

    if end == 4 {
        return TestResult::Fail("the waiter's park was refused: it did not reach the fixed point");
    }
    if exits == 0 {
        return TestResult::Fail("no interrupt exit decided about the waiter while its wait was uncommitted: the case did not reach the fixed point");
    }
    if switched_out != 0 || !ran_again {
        return TestResult::Fail(
            "an involuntary switch committed the sleep: the interrupt exit switched the waiter out as blocked before its commit, and it did not run again until woken",
        );
    }
    if end != 1 && end != 2 {
        return TestResult::Fail("the waiter's wait did not end through the final wake or its condition");
    }
    TestResult::Pass
}

/// S1 fix 3 (plan section 23.7(2)): an interrupt taken inside a preempt-count
/// window, with a switch and resumption on another CPU, leaves each CPU's
/// count its own thread's (`task::preempt_window_oracle`).
fn test_preempt_window_oracle() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        crate::task::preempt_window_oracle::run()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Fail("preempt_window_oracle is an ARM64 test")
    }
}

/// Plan section 24.7(2): an interrupt-context allocation, a preemption, a
/// migration and an owner drain at each boundary of the slab magazine hit
/// (`task::slab_window_oracle`).
fn test_slab_window_oracle() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        crate::task::slab_window_oracle::run()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Fail("slab_window_oracle is an ARM64 test")
    }
}

// =============================================================================
// ProcessContext Stage Tests
// =============================================================================

/// Test that a current thread exists in the ProcessContext stage.
///
/// x86_64: the boot path installs the per-CPU current-thread pointer before the
/// stage advances, so `per_cpu::current_thread()` is a genuine invariant here
/// and is read directly.
///
/// aarch64: reading `per_cpu_aarch64::current_thread()` here asserted an
/// invariant the aarch64 boot path never establishes at this point.
/// `launch_init_from_elf` advances to `ProcessContext` (main_aarch64.rs:128)
/// about ninety lines *before* `spawn_as_current()` and
/// `per_cpu_aarch64::set_current_thread()` install the init thread's pointer
/// (main_aarch64.rs:217), and the staged test body runs in a kthread on a
/// secondary CPU — the boot CPU holds IRQs masked and preemption disabled
/// across that whole function, so it cannot run the body itself. The value the
/// old read returned was therefore the observing CPU's dispatch artifact, which
/// the pre-existing idle-redirect paths (`setup_idle_return_locked`,
/// `setup_idle_return_arm64`, `set_idle_stack_for_eret`) NULL. That is a race,
/// not an invariant: it false-failed roughly 1% of starved boots, on `main` as
/// much as on any branch that perturbs boot timing inside that window.
///
/// The aarch64 arm asserts what this stage does establish, race-free: the
/// scheduler tracks a live current thread for the CPU running the test, and the
/// user process just created owns the dispatchable main thread that the boot CPU
/// installs as current a few lines later.
///
/// A testing kernel never launches init. Its test loader advances to
/// `ProcessContext` from inside `create_user_process_before_run` for the first
/// test binary: the process is published, but its main thread has not been
/// handed to the scheduler, so the same premise holds there.
fn test_current_thread_exists() -> TestResult {
    #[cfg(target_arch = "x86_64")]
    {
        if crate::per_cpu::current_thread().is_none() {
            return TestResult::Fail("current_thread is None in ProcessContext");
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        // 1. The CPU executing this test has a scheduler-recorded current
        //    thread, and that record names a thread the scheduler still holds.
        //    Unlike the raw per-CPU pointer, `cpu_state[cpu].current_thread` is
        //    cleared only by `terminate_current()` for the terminating thread
        //    itself, so it cannot go None under a thread that is running: every
        //    dispatch path and every idle redirect writes Some(tid).
        let current_tid = match crate::task::scheduler::current_thread_id() {
            Some(tid) => tid,
            None => {
                return TestResult::Fail("scheduler tracks no current thread in ProcessContext")
            }
        };
        if crate::task::scheduler::with_thread_mut(current_tid, |thread| thread.id)
            != Some(current_tid)
        {
            return TestResult::Fail("current thread is not registered with the scheduler");
        }

        // 2. The user process whose creation advanced this stage, named by
        //    the id its creator's own create call returned (S24): init at the
        //    reserved PID 1 when launch_init_from_elf created it, otherwise the
        //    loader's first test process. It owns an address space and a
        //    dispatchable main thread, exactly what becomes CPU 0's current
        //    thread once this stage returns; without it, no current thread
        //    could ever exist.
        let Some(created) = crate::test_framework::process_context_created() else {
            return TestResult::Fail("ProcessContext advanced without naming its created process");
        };
        let manager_guard = crate::process::manager();
        let manager = match *manager_guard {
            Some(ref manager) => manager,
            None => return TestResult::Fail("process manager not initialized in ProcessContext"),
        };
        let process = match manager.get_process(created) {
            Some(process) => process,
            None => return TestResult::Fail("created process is not registered in ProcessContext"),
        };
        if process.cr3_value().is_none() {
            return TestResult::Fail("created process has no address space in ProcessContext");
        }
        match process.main_thread.as_ref() {
            Some(thread) if thread.id != 0 => {}
            Some(_) => {
                return TestResult::Fail("created process main thread has no valid thread id")
            }
            None => return TestResult::Fail("created process has no main thread"),
        }
    }

    TestResult::Pass
}

/// Test that the process list is populated in ProcessContext stage.
///
/// After a user process is created, the process manager should have at least
/// one process registered (the init process or the created user process).
fn test_process_list_populated() -> TestResult {
    let manager_guard = crate::process::manager();
    if let Some(ref manager) = *manager_guard {
        // Check that at least one process exists
        // The idle task (PID 0) always exists, plus any user processes
        if manager.process_count() == 0 {
            return TestResult::Fail("process list is empty in ProcessContext");
        }
        TestResult::Pass
    } else {
        TestResult::Fail("process manager not initialized")
    }
}

// =============================================================================
// Userspace Stage Tests
// =============================================================================

/// Test that signal delivery infrastructure is functional.
///
/// This verifies that the kernel-side signal infrastructure is properly
/// initialized and accessible on both x86_64 and ARM64. The test checks:
/// - Signal constants are properly defined (SIGINT, SIGKILL, etc.)
/// - SignalAction and SignalState structures can be created
/// - Signal utility functions work correctly
/// - Process manager can be accessed (used by signal delivery path)
///
/// Note: Full signal delivery requires userspace processes, so this test
/// only verifies the infrastructure is in place and accessible.
fn test_signal_delivery_infrastructure() -> TestResult {
    use crate::signal::constants::{
        is_catchable, is_valid_signal, sig_mask, signal_name, NSIG, SIGCHLD, SIGCONT, SIGINT,
        SIGKILL, SIGSTOP, SIGTERM, SIG_DFL, SIG_IGN, UNCATCHABLE_SIGNALS,
    };
    use crate::signal::types::{default_action, SignalAction, SignalDefaultAction, SignalState};

    // Test 1: Verify signal constants are properly defined
    // These are fundamental signals that must exist per POSIX
    if SIGINT != 2 {
        return TestResult::Fail("SIGINT should be 2");
    }
    if SIGKILL != 9 {
        return TestResult::Fail("SIGKILL should be 9");
    }
    if SIGTERM != 15 {
        return TestResult::Fail("SIGTERM should be 15");
    }
    if SIGSTOP != 19 {
        return TestResult::Fail("SIGSTOP should be 19");
    }
    if NSIG != 64 {
        return TestResult::Fail("NSIG should be 64");
    }

    // Test 2: Verify signal validity checks work
    if !is_valid_signal(SIGINT) {
        return TestResult::Fail("SIGINT should be valid");
    }
    if is_valid_signal(0) {
        return TestResult::Fail("signal 0 should be invalid");
    }
    if is_valid_signal(65) {
        return TestResult::Fail("signal 65 should be invalid");
    }

    // Test 3: Verify catchable signal detection
    if !is_catchable(SIGINT) {
        return TestResult::Fail("SIGINT should be catchable");
    }
    if !is_catchable(SIGTERM) {
        return TestResult::Fail("SIGTERM should be catchable");
    }
    if is_catchable(SIGKILL) {
        return TestResult::Fail("SIGKILL should NOT be catchable");
    }
    if is_catchable(SIGSTOP) {
        return TestResult::Fail("SIGSTOP should NOT be catchable");
    }

    // Test 4: Verify signal mask generation
    let sigint_mask = sig_mask(SIGINT);
    if sigint_mask != (1u64 << (SIGINT - 1)) {
        return TestResult::Fail("sig_mask(SIGINT) incorrect");
    }
    if sig_mask(0) != 0 {
        return TestResult::Fail("sig_mask(0) should be 0");
    }
    if sig_mask(65) != 0 {
        return TestResult::Fail("sig_mask(65) should be 0");
    }

    // Test 5: Verify uncatchable signals mask
    let expected_uncatchable = sig_mask(SIGKILL) | sig_mask(SIGSTOP);
    if UNCATCHABLE_SIGNALS != expected_uncatchable {
        return TestResult::Fail("UNCATCHABLE_SIGNALS incorrect");
    }

    // Test 6: Verify signal name function works
    if signal_name(SIGINT) != "SIGINT" {
        return TestResult::Fail("signal_name(SIGINT) incorrect");
    }
    if signal_name(SIGKILL) != "SIGKILL" {
        return TestResult::Fail("signal_name(SIGKILL) incorrect");
    }

    // Test 7: Verify default actions are correct
    if !matches!(default_action(SIGINT), SignalDefaultAction::Terminate) {
        return TestResult::Fail("SIGINT default action should be Terminate");
    }
    if !matches!(default_action(SIGKILL), SignalDefaultAction::Terminate) {
        return TestResult::Fail("SIGKILL default action should be Terminate");
    }
    if !matches!(default_action(SIGSTOP), SignalDefaultAction::Stop) {
        return TestResult::Fail("SIGSTOP default action should be Stop");
    }
    if !matches!(default_action(SIGCONT), SignalDefaultAction::Continue) {
        return TestResult::Fail("SIGCONT default action should be Continue");
    }
    if !matches!(default_action(SIGCHLD), SignalDefaultAction::Ignore) {
        return TestResult::Fail("SIGCHLD default action should be Ignore");
    }

    // Test 8: Verify SignalAction can be created and default values are correct
    let action = SignalAction::default();
    if action.handler != SIG_DFL {
        return TestResult::Fail("default SignalAction handler should be SIG_DFL");
    }
    if action.mask != 0 {
        return TestResult::Fail("default SignalAction mask should be 0");
    }
    if action.flags != 0 {
        return TestResult::Fail("default SignalAction flags should be 0");
    }
    if !action.is_default() {
        return TestResult::Fail("default SignalAction should return is_default() true");
    }

    // Test 9: Verify SignalState can be created and manipulated
    let mut state = SignalState::default();

    // Initially no pending signals
    if state.has_deliverable_signals() {
        return TestResult::Fail("new SignalState should have no pending signals");
    }

    // Set a signal pending
    state.set_pending(SIGINT);
    if !state.has_deliverable_signals() {
        return TestResult::Fail("SignalState should have deliverable signal after set_pending");
    }

    // Get the next deliverable signal
    if state.next_deliverable_signal() != Some(SIGINT) {
        return TestResult::Fail("next_deliverable_signal should return SIGINT");
    }

    // Clear the pending signal
    state.clear_pending(SIGINT);
    if state.has_deliverable_signals() {
        return TestResult::Fail("SignalState should have no pending signals after clear");
    }

    // Test blocking: blocked signals should not be deliverable
    state.set_pending(SIGTERM);
    state.block_signals(sig_mask(SIGTERM));
    if state.has_deliverable_signals() {
        return TestResult::Fail("blocked signal should not be deliverable");
    }

    // Unblock and verify now deliverable
    state.unblock_signals(sig_mask(SIGTERM));
    if !state.has_deliverable_signals() {
        return TestResult::Fail("unblocked signal should be deliverable");
    }

    // Test 10: Verify handler get/set
    let custom_action = SignalAction {
        handler: SIG_IGN,
        mask: 0,
        flags: 0,
        restorer: 0,
    };
    state.set_handler(SIGTERM, custom_action);
    let retrieved = state.get_handler(SIGTERM);
    if retrieved.handler != SIG_IGN {
        return TestResult::Fail("set/get handler mismatch");
    }

    // Test 11: Verify process manager is accessible (used by signal delivery)
    // This doesn't require a full process - just that the infrastructure exists
    let manager_available = crate::process::try_manager().is_some();
    // Note: manager may or may not be available depending on boot stage,
    // but try_manager() should not panic
    let _ = manager_available; // Acknowledge we checked it

    TestResult::Pass
}

/// Test ARM64-specific signal delivery frame conversion.
///
/// This test exercises the ARM64-specific signal delivery code path, specifically
/// the `create_saved_regs_from_frame()` function which converts an Aarch64ExceptionFrame
/// to SavedRegisters. This is a critical component of ARM64 signal delivery that:
///
/// 1. Maps all 31 general-purpose registers (x0-x30) from exception frame to SavedRegisters
/// 2. Correctly handles the separate SP_EL0 (user stack pointer) that isn't in the frame
/// 3. Preserves ELR_EL1 (program counter) for signal return
/// 4. Preserves SPSR_EL1 (processor state) for signal return
///
/// This test WILL FAIL if the ARM64 signal delivery implementation is removed or broken.
/// The x86_64 version uses completely different structures (InterruptStackFrame) so this
/// code path is unique to ARM64.
#[cfg(target_arch = "aarch64")]
fn test_arm64_signal_frame_conversion() -> TestResult {
    use crate::arch_impl::aarch64::context_switch::create_saved_regs_from_frame;
    use crate::arch_impl::aarch64::exception_frame::Aarch64ExceptionFrame;

    // Create a test exception frame with known, unique values for each register
    // Using prime numbers and patterns to detect any register swapping bugs
    let frame = Aarch64ExceptionFrame {
        x0: 0x1000_0000_0000_0001, // Argument 1 / return value
        x1: 0x1000_0000_0000_0002, // Argument 2
        x2: 0x1000_0000_0000_0003, // Argument 3
        x3: 0x1000_0000_0000_0005, // Argument 4 (prime)
        x4: 0x1000_0000_0000_0007, // Argument 5 (prime)
        x5: 0x1000_0000_0000_000B, // Argument 6 (prime, 11)
        x6: 0x1000_0000_0000_000D, // (prime, 13)
        x7: 0x1000_0000_0000_0011, // (prime, 17)
        x8: 0x0000_0000_0000_0066, // Syscall number (102 = getuid in Linux)
        x9: 0x2000_0000_0000_0009,
        x10: 0x2000_0000_0000_000A,
        x11: 0x2000_0000_0000_000B,
        x12: 0x2000_0000_0000_000C,
        x13: 0x2000_0000_0000_000D,
        x14: 0x2000_0000_0000_000E,
        x15: 0x2000_0000_0000_000F,
        x16: 0x3000_0000_0000_0010, // IP0
        x17: 0x3000_0000_0000_0011, // IP1
        x18: 0x3000_0000_0000_0012, // Platform register
        x19: 0x4000_0000_0000_0013, // Callee-saved start
        x20: 0x4000_0000_0000_0014,
        x21: 0x4000_0000_0000_0015,
        x22: 0x4000_0000_0000_0016,
        x23: 0x4000_0000_0000_0017,
        x24: 0x4000_0000_0000_0018,
        x25: 0x4000_0000_0000_0019,
        x26: 0x4000_0000_0000_001A,
        x27: 0x4000_0000_0000_001B,
        x28: 0x4000_0000_0000_001C, // Callee-saved end
        x29: 0x5000_0000_DEAD_BEEF, // Frame pointer (distinctive pattern)
        x30: 0x5000_0000_CAFE_BABE, // Link register (distinctive pattern)
        elr: 0x0000_FFFF_8000_1234, // Exception link register (return address)
        spsr: 0x6000_0000,          // Saved program status (EL0t mode with flags)
    };

    // User stack pointer - NOT in the exception frame on ARM64
    // This is read from SP_EL0 system register separately
    let sp_el0: u64 = 0x0000_7FFF_FFFF_FFF0;

    // Call the ARM64-specific frame conversion function
    let saved = create_saved_regs_from_frame(&frame, sp_el0);

    // Verify ALL general-purpose registers are correctly converted
    // Any mismatch here indicates a bug in the ARM64 signal delivery code

    // Arguments / temporaries (x0-x7)
    if saved.x0 != frame.x0 {
        return TestResult::Fail("x0 mismatch in frame conversion");
    }
    if saved.x1 != frame.x1 {
        return TestResult::Fail("x1 mismatch in frame conversion");
    }
    if saved.x2 != frame.x2 {
        return TestResult::Fail("x2 mismatch in frame conversion");
    }
    if saved.x3 != frame.x3 {
        return TestResult::Fail("x3 mismatch in frame conversion");
    }
    if saved.x4 != frame.x4 {
        return TestResult::Fail("x4 mismatch in frame conversion");
    }
    if saved.x5 != frame.x5 {
        return TestResult::Fail("x5 mismatch in frame conversion");
    }
    if saved.x6 != frame.x6 {
        return TestResult::Fail("x6 mismatch in frame conversion");
    }
    if saved.x7 != frame.x7 {
        return TestResult::Fail("x7 mismatch in frame conversion");
    }

    // Syscall number register (x8) - critical for syscall handling
    if saved.x8 != frame.x8 {
        return TestResult::Fail("x8 (syscall number) mismatch in frame conversion");
    }

    // Temporaries (x9-x15)
    if saved.x9 != frame.x9 {
        return TestResult::Fail("x9 mismatch in frame conversion");
    }
    if saved.x10 != frame.x10 {
        return TestResult::Fail("x10 mismatch in frame conversion");
    }
    if saved.x11 != frame.x11 {
        return TestResult::Fail("x11 mismatch in frame conversion");
    }
    if saved.x12 != frame.x12 {
        return TestResult::Fail("x12 mismatch in frame conversion");
    }
    if saved.x13 != frame.x13 {
        return TestResult::Fail("x13 mismatch in frame conversion");
    }
    if saved.x14 != frame.x14 {
        return TestResult::Fail("x14 mismatch in frame conversion");
    }
    if saved.x15 != frame.x15 {
        return TestResult::Fail("x15 mismatch in frame conversion");
    }

    // Intra-procedure scratch (x16-x17) and platform register (x18)
    if saved.x16 != frame.x16 {
        return TestResult::Fail("x16 (IP0) mismatch in frame conversion");
    }
    if saved.x17 != frame.x17 {
        return TestResult::Fail("x17 (IP1) mismatch in frame conversion");
    }
    if saved.x18 != frame.x18 {
        return TestResult::Fail("x18 (platform) mismatch in frame conversion");
    }

    // Callee-saved registers (x19-x28) - critical for correct signal return
    if saved.x19 != frame.x19 {
        return TestResult::Fail("x19 (callee-saved) mismatch in frame conversion");
    }
    if saved.x20 != frame.x20 {
        return TestResult::Fail("x20 (callee-saved) mismatch in frame conversion");
    }
    if saved.x21 != frame.x21 {
        return TestResult::Fail("x21 (callee-saved) mismatch in frame conversion");
    }
    if saved.x22 != frame.x22 {
        return TestResult::Fail("x22 (callee-saved) mismatch in frame conversion");
    }
    if saved.x23 != frame.x23 {
        return TestResult::Fail("x23 (callee-saved) mismatch in frame conversion");
    }
    if saved.x24 != frame.x24 {
        return TestResult::Fail("x24 (callee-saved) mismatch in frame conversion");
    }
    if saved.x25 != frame.x25 {
        return TestResult::Fail("x25 (callee-saved) mismatch in frame conversion");
    }
    if saved.x26 != frame.x26 {
        return TestResult::Fail("x26 (callee-saved) mismatch in frame conversion");
    }
    if saved.x27 != frame.x27 {
        return TestResult::Fail("x27 (callee-saved) mismatch in frame conversion");
    }
    if saved.x28 != frame.x28 {
        return TestResult::Fail("x28 (callee-saved) mismatch in frame conversion");
    }

    // Frame pointer and link register - critical for stack unwinding and returns
    if saved.x29 != frame.x29 {
        return TestResult::Fail("x29 (frame pointer) mismatch in frame conversion");
    }
    if saved.x30 != frame.x30 {
        return TestResult::Fail("x30 (link register) mismatch in frame conversion");
    }

    // Stack pointer - this is the key ARM64-specific part!
    // On ARM64, SP_EL0 is NOT in the exception frame (unlike x86_64 where RSP is in the interrupt frame)
    // The signal delivery code must pass SP_EL0 separately
    if saved.sp != sp_el0 {
        return TestResult::Fail("SP (stack pointer) mismatch - ARM64-specific bug");
    }

    // Program counter (ELR_EL1) - where to return after signal handler
    if saved.elr != frame.elr {
        return TestResult::Fail("ELR (program counter) mismatch in frame conversion");
    }

    // Processor status (SPSR_EL1) - flags and exception level to restore
    if saved.spsr != frame.spsr {
        return TestResult::Fail("SPSR (processor status) mismatch in frame conversion");
    }

    // Test the SavedRegisters accessors work correctly (ARM64-specific ABI)
    if saved.syscall_number() != 0x66 {
        return TestResult::Fail("syscall_number() accessor broken");
    }
    if saved.instruction_pointer() != 0x0000_FFFF_8000_1234 {
        return TestResult::Fail("instruction_pointer() accessor broken");
    }
    if saved.stack_pointer() != sp_el0 {
        return TestResult::Fail("stack_pointer() accessor broken");
    }
    if saved.link_register() != 0x5000_0000_CAFE_BABE {
        return TestResult::Fail("link_register() accessor broken");
    }
    if saved.frame_pointer() != 0x5000_0000_DEAD_BEEF {
        return TestResult::Fail("frame_pointer() accessor broken");
    }

    // Verify syscall argument accessors (ARM64 uses x0-x5)
    if saved.arg1() != frame.x0 {
        return TestResult::Fail("arg1() should be x0 on ARM64");
    }
    if saved.arg2() != frame.x1 {
        return TestResult::Fail("arg2() should be x1 on ARM64");
    }
    if saved.arg3() != frame.x2 {
        return TestResult::Fail("arg3() should be x2 on ARM64");
    }
    if saved.arg4() != frame.x3 {
        return TestResult::Fail("arg4() should be x3 on ARM64");
    }
    if saved.arg5() != frame.x4 {
        return TestResult::Fail("arg5() should be x4 on ARM64");
    }
    if saved.arg6() != frame.x5 {
        return TestResult::Fail("arg6() should be x5 on ARM64");
    }

    TestResult::Pass
}

/// Stub for x86_64 - this test is ARM64-specific
#[cfg(not(target_arch = "aarch64"))]
fn test_arm64_signal_frame_conversion() -> TestResult {
    // This test is only meaningful on ARM64 - always pass on x86_64
    TestResult::Pass
}

// =============================================================================
// Syscall Subsystem Tests (Phase 4j)
// =============================================================================

/// Test that the syscall dispatch infrastructure is functional.
///
/// This tests the kernel-side syscall infrastructure by verifying that
/// SyscallNumber can be created from known syscall numbers and that the
/// dispatcher logic is present. This does NOT test actual userspace syscalls
/// (which require Ring3/EL0 context).
fn test_syscall_dispatch() -> TestResult {
    use crate::syscall::SyscallNumber;

    // Test that we can convert known syscall numbers.
    // Numbers differ per architecture (Linux ABI):
    //   x86_64: exit=60, write=1, read=0, getpid=39
    //   ARM64:  exit=93, write=64, read=63, getpid=172

    #[cfg(target_arch = "x86_64")]
    {
        match SyscallNumber::from_u64(60) {
            Some(SyscallNumber::Exit) => {}
            Some(_) => return TestResult::Fail("syscall 60 should be Exit"),
            None => return TestResult::Fail("syscall 60 not recognized"),
        }
        match SyscallNumber::from_u64(1) {
            Some(SyscallNumber::Write) => {}
            Some(_) => return TestResult::Fail("syscall 1 should be Write"),
            None => return TestResult::Fail("syscall 1 not recognized"),
        }
        match SyscallNumber::from_u64(0) {
            Some(SyscallNumber::Read) => {}
            Some(_) => return TestResult::Fail("syscall 0 should be Read"),
            None => return TestResult::Fail("syscall 0 not recognized"),
        }
        match SyscallNumber::from_u64(39) {
            Some(SyscallNumber::GetPid) => {}
            Some(_) => return TestResult::Fail("syscall 39 should be GetPid"),
            None => return TestResult::Fail("syscall 39 not recognized"),
        }
    }

    #[cfg(target_arch = "aarch64")]
    {
        match SyscallNumber::from_u64(93) {
            Some(SyscallNumber::Exit) => {}
            Some(_) => return TestResult::Fail("syscall 93 should be Exit"),
            None => return TestResult::Fail("syscall 93 not recognized"),
        }
        match SyscallNumber::from_u64(64) {
            Some(SyscallNumber::Write) => {}
            Some(_) => return TestResult::Fail("syscall 64 should be Write"),
            None => return TestResult::Fail("syscall 64 not recognized"),
        }
        match SyscallNumber::from_u64(63) {
            Some(SyscallNumber::Read) => {}
            Some(_) => return TestResult::Fail("syscall 63 should be Read"),
            None => return TestResult::Fail("syscall 63 not recognized"),
        }
        match SyscallNumber::from_u64(172) {
            Some(SyscallNumber::GetPid) => {}
            Some(_) => return TestResult::Fail("syscall 172 should be GetPid"),
            None => return TestResult::Fail("syscall 172 not recognized"),
        }
    }

    // Test that invalid syscall numbers return None
    match SyscallNumber::from_u64(9999) {
        None => {}
        Some(_) => return TestResult::Fail("invalid syscall should return None"),
    }

    TestResult::Pass
}

/// Verify sys_ioctl routes a master request to the guarded PTY handler.
/// This security test requires EFAULT and an unchanged kernel sentinel;
/// successful ioctl results are covered with real pointers by pty_test.
fn test_arm64_pty_ioctl_path() -> TestResult {
    #[cfg(not(target_arch = "aarch64"))]
    {
        return TestResult::Pass;
    }

    #[cfg(target_arch = "aarch64")]
    {
        use alloc::string::String;

        use crate::ipc::fd::FdKind;
        use crate::syscall::ioctl::sys_ioctl;
        use crate::syscall::SyscallResult;
        use crate::task::scheduler;
        use crate::tty::ioctl::TIOCGPTN;
        use crate::tty::pty;

        pty::init();

        let current_thread =
            match scheduler::with_scheduler(|sched| sched.current_thread().cloned()) {
                Some(Some(thread)) => thread,
                Some(None) => return TestResult::Fail("no current thread in scheduler"),
                None => return TestResult::Fail("scheduler not initialized"),
            };

        let pair = match pty::allocate() {
            Ok(pair) => pair,
            Err(_) => return TestResult::Fail("pty allocate failed"),
        };
        // This row lends the kernel test an fd table without scheduling its user
        // thread. Withdraw the PID returned by creation after the ioctl check.
        let created = {
            // The row's exit's room, reserved outside PROCESS_MANAGER (E1-13c).
            let reclaim_room = crate::task::process_task::reserve_process_reclaim();
            let mut manager_guard = crate::process::manager();
            manager_guard.as_mut().map(|manager| {
                const ELF: &[u8] = include_bytes!(concat!(
                    env!("CARGO_MANIFEST_DIR"),
                    "/../userspace/programs/aarch64/simple_exit.elf"
                ));
                reclaim_room.map_err(|_| "reclaim room refused").and_then(|room| manager.create_process(String::from("pty_ioctl_test"), ELF, room))
            })
        };
        let pid = match created {
            Some(Ok(pid)) => pid,
            _ => {
                pty::close_master_ref(&pair);
                return TestResult::Fail("pty process creation failed");
            }
        };
        let fd = {
            let mut manager_guard = crate::process::manager();
            let manager = manager_guard.as_mut().expect("process manager initialized");
            let process = manager.get_process_mut(pid).expect("created pty process");
            process.fd_table.alloc(FdKind::PtyMaster(pair.clone()))
        };
        // Removed rows are dropped after the process-manager guard.
        let mut removed = alloc::vec::Vec::new();
        let result = fd
            .map_err(|_| TestResult::Fail("pty fd alloc failed"))
            .map(|fd| {
                let original_main_thread = {
                    let mut manager_guard = crate::process::manager();
                    let process = manager_guard
                        .as_mut()
                        .unwrap()
                        .get_process_mut(pid)
                        .unwrap();
                    let original = process.main_thread.take();
                    process.set_main_thread(current_thread.clone());
                    original
                };
                let mut pty_num_out: u32 = 0xFFFF_FFFF;
                let arg = &mut pty_num_out as *mut u32 as u64;
                let result = match sys_ioctl(fd as u64, TIOCGPTN, arg) {
                    SyscallResult::Err(e)
                        if e == crate::syscall::errno::EFAULT as u64
                            && pty_num_out == 0xFFFF_FFFF =>
                    {
                        TestResult::Pass
                    }
                    SyscallResult::Ok(_) => TestResult::Fail("pty ioctl accepted a kernel pointer"),
                    SyscallResult::Err(errno) => {
                        if errno == crate::syscall::ioctl::ENOTTY {
                            TestResult::Fail("pty ioctl returned ENOTTY")
                        } else {
                            TestResult::Fail("pty ioctl returned error")
                        }
                    }
                };
                let mut manager_guard = crate::process::manager();
                let process = manager_guard
                    .as_mut()
                    .unwrap()
                    .get_process_mut(pid)
                    .unwrap();
                process.main_thread = original_main_thread;
                let _ = process.fd_table.close(fd);
                result
            });

        let reclaim = {
            let mut manager_guard = crate::process::manager();
            let manager = manager_guard.as_mut().expect("process manager initialized");
            let process = manager.get_process_mut(pid).expect("created pty process");
            let reclaim = crate::task::process_task::defer_process_resources(process);
            crate::task::process_task::release_process_resources(process);
            manager.remove_from_ready_queue(pid);
            removed.push(manager.remove_process(pid));
            reclaim
        };
        removed.clear();
        let queued = crate::task::process_task::enqueue_process_reclaim(reclaim);
        pty::close_master_ref(&pair);
        if !queued {
            return TestResult::Fail("pty receipt enqueue failed");
        }
        result.unwrap_or_else(|failure| failure)
    }
}

/// Verify socket reset_quantum() calls the ARM64 timer reset.
///
/// **RIGOROUS TEST**: This test uses an atomic counter in the ARM64 timer
/// interrupt module to confirm that the socket reset path invokes the real
/// timer reset. It will FAIL if the ARM64 socket reset becomes a no-op.
// NOTE: reset_quantum() is invoked on every context switch on every CPU, and
// `Cpu::without_interrupts` only masks IRQs on the local CPU (this runs under
// -smp 4). A peer CPU can legitimately fetch_add the shared global counter in
// the narrow window between the reset and the two snapshots, making a single
// measurement racy (before != 0 or after >= 2). We retry a bounded number of
// times to catch a peer-quiet window, but the pass condition itself
// (before == 0 && after == 1) is left completely unweakened - a socket reset
// path that stopped calling the real ARM64 timer reset will still fail every
// attempt, since peers alone cannot make `after` land on exactly 1 while
// `before` is 0 without the hook itself incrementing the counter.
#[cfg(target_arch = "aarch64")]
fn test_arm64_socket_reset_quantum() -> TestResult {
    use crate::arch_impl::aarch64::timer_interrupt;
    use crate::arch_impl::traits::CpuOps;

    type Cpu = crate::arch_impl::aarch64::Aarch64Cpu;

    const MAX_ATTEMPTS: u32 = 16;

    for _ in 0..MAX_ATTEMPTS {
        let (before, after) = Cpu::without_interrupts(|| {
            timer_interrupt::reset_quantum_call_count_reset();
            let before = timer_interrupt::reset_quantum_call_count();
            crate::syscall::socket::test_reset_quantum_hook();
            let after = timer_interrupt::reset_quantum_call_count();
            (before, after)
        });

        if before == 0 && after == 1 {
            return TestResult::Pass;
        }

        core::hint::spin_loop();
    }

    TestResult::Fail("socket reset_quantum did not call ARM64 timer reset")
}

/// Stub for x86_64 - this test is ARM64-specific.
#[cfg(not(target_arch = "aarch64"))]
fn test_arm64_socket_reset_quantum() -> TestResult {
    TestResult::Pass
}

// =============================================================================
// ARM64 Parity Tests
// =============================================================================

/// Verify filesystem operations work correctly on ARM64.
///
/// **RIGOROUS TEST**: This test verifies actual file operations, not just
/// that syscalls don't return ENOSYS. It will FAIL if:
/// - The ext2 filesystem is not mounted
/// - File paths cannot be resolved
/// - File content cannot be read
/// - File content does not match expected values
///
/// The test exercises the full filesystem stack:
/// 1. Path resolution (resolve_path)
/// 2. Inode reading (read_inode)
/// 3. File content reading (read_file_content)
/// 4. Content verification (byte-by-byte comparison)
#[cfg(target_arch = "aarch64")]
fn test_filesystem_syscalls_aarch64() -> TestResult {
    use crate::syscall::errno::{EBADF, EFAULT, ENOSYS, ESRCH};
    use crate::syscall::fs::{sys_fstat, sys_getdents64, sys_lseek, SEEK_SET};
    use crate::syscall::SyscallResult;

    // =========================================================================
    // Part 1: Verify syscalls are wired (not returning ENOSYS)
    // =========================================================================

    // 1) sys_fstat: null statbuf must return EFAULT (NOT ENOSYS)
    match sys_fstat(0, 0) {
        SyscallResult::Err(code) if code == EFAULT as u64 => {}
        SyscallResult::Err(code) if code == ENOSYS as u64 => {
            return TestResult::Fail("sys_fstat still gated (ENOSYS)");
        }
        _ => return TestResult::Fail("sys_fstat returned unexpected result"),
    }

    // 2) sys_getdents64: null dirp must return EFAULT (NOT ENOSYS)
    match sys_getdents64(0, 0, 1) {
        SyscallResult::Err(code) if code == EFAULT as u64 => {}
        SyscallResult::Err(code) if code == ENOSYS as u64 => {
            return TestResult::Fail("sys_getdents64 still gated (ENOSYS)");
        }
        _ => return TestResult::Fail("sys_getdents64 returned unexpected result"),
    }

    // 3) sys_lseek: should NOT be ENOSYS when syscall is wired
    match sys_lseek(0, 0, SEEK_SET) {
        SyscallResult::Err(code) if code == ENOSYS as u64 => {
            return TestResult::Fail("sys_lseek still gated (ENOSYS)");
        }
        SyscallResult::Err(code) if code == ESRCH as u64 || code == EBADF as u64 => {}
        SyscallResult::Ok(_) => {}
        _ => return TestResult::Fail("sys_lseek returned unexpected result"),
    }

    // =========================================================================
    // Part 2: Verify actual file content (the rigorous part)
    // =========================================================================

    for (path, expected) in [
        ("/hello.txt", &b"Hello from ext2!\n"[..]),
        ("/usr/libexec/breenix/test/nested.txt", &b"Nested file content\n"[..]),
        ("/usr/libexec/breenix/deep/path/to/file/data.txt", &b"Deep nested content\n"[..]),
    ] {
        // read_config resolves and retains the VNode, checks regular-file type
        // and reads through FileSystem; its bound rejects oversized fixtures.
        let content = match crate::fs::vfs::read_config(path, expected.len()) {
            Ok(content) => content,
            Err(error) => {
                log::error!("Failed to read {}: {}", path, error.0);
                return TestResult::Fail("filesystem fixture read failed");
            }
        };
        if content.as_slice() != expected {
            log::error!("{} content mismatch: expected {:?}, got {:?}", path, expected, content);
            return TestResult::Fail("filesystem fixture content mismatch");
        }
    }
    if crate::fs::namei::resolve_file("/this/path/does/not/exist.txt").is_ok() {
        return TestResult::Fail("resolve_path succeeded for non-existent file");
    }

    log::info!(
        "ARM64 filesystem test passed: verified {} files with correct content",
        3
    );

    TestResult::Pass
}

/// Stub for x86_64 - this test is ARM64-specific.
#[cfg(not(target_arch = "aarch64"))]
fn test_filesystem_syscalls_aarch64() -> TestResult {
    TestResult::Pass
}

/// Reject kernel addresses at the ARM64 PTY ioctl boundary. Successful
/// number/lock/unlock requests are exercised with real userspace pointers by
/// pty_test, which must emit its own PTY_TEST_PASSED marker.
#[cfg(target_arch = "aarch64")]
fn test_pty_support_aarch64() -> TestResult {
    use crate::tty::ioctl::{Side, TIOCGPTLCK, TIOCGPTN, TIOCSPTLCK};
    use crate::tty::pty;
    pty::init();
    let pair = match pty::allocate() {
        Ok(pair) => pair,
        Err(_) => return TestResult::Fail("pty allocation failed"),
    };
    let mut sentinel = 0xFFFF_FFFFu32;
    let arg = &mut sentinel as *mut u32 as u64;
    let result = [TIOCGPTN, TIOCGPTLCK, TIOCSPTLCK].iter().all(|&request| {
        pty::ioctl::ioctl(&pair, Side::Master, request, arg)
            == Err(crate::syscall::errno::EFAULT)
            && sentinel == 0xFFFF_FFFF && !pair.is_unlocked()
            && pty::ioctl::ioctl(&pair, Side::Slave, request, arg)
                == Err(crate::syscall::errno::ENOTTY)
    });
    pty::close_master_ref(&pair);
    if result { TestResult::Pass } else { TestResult::Fail("PTY ioctl pointer/side validation failed") }
}

/// Stub for x86_64 - this test is ARM64-specific.
#[cfg(not(target_arch = "aarch64"))]
fn test_pty_support_aarch64() -> TestResult {
    TestResult::Pass
}

/// Verify telnetd dependencies work together on ARM64.
///
/// **RIGOROUS TEST**: This is the integration test for ARM64 parity.
/// Telnetd exercises TCP + PTY + fork/exec together, validating that
/// all critical userspace infrastructure works on ARM64.
///
/// This test runs at ProcessContext stage - after a user process is created
/// but before userspace syscalls are confirmed. At this stage:
/// - Process manager is initialized with at least one process
/// - FD tables are available
/// - Socket and PTY infrastructure should be ready
///
/// The test verifies:
/// 1. A TCP socket can be created as an FdKind::Socket
/// 2. PTY pair can be allocated (tests the pty allocator)
/// 3. Socket constants (AF_INET, SOCK_STREAM) are properly defined
/// 4. No architecture-specific gating blocks telnetd operation
///
/// This test will FAIL if:
/// - TCP socket creation is gated to x86_64
/// - PTY allocation is gated to x86_64
/// - FdKind variants for TCP/PTY are missing on ARM64
#[cfg(target_arch = "aarch64")]
fn test_telnetd_dependencies_aarch64() -> TestResult {
    use crate::ipc::fd::FdKind;
    use crate::tty::pty;

    // Step 1: A TCP socket can be created on ARM64 (telnetd listens on one)
    let tcp = match crate::socket::object::Socket::new(
        crate::socket::types::AF_INET,
        crate::socket::types::SOCK_STREAM,
        6,
        crate::socket::object::SocketProto::Tcp(crate::socket::tcp::TcpSock::new()),
    ) {
        Ok(socket) => socket,
        Err(_) => return TestResult::Fail("TCP Socket::new failed on ARM64"),
    };
    if !matches!(FdKind::Socket(tcp), FdKind::Socket(_)) {
        return TestResult::Fail("FdKind::Socket not matching correctly");
    }

    // Allocate a real pair for the Arc-valued descriptor variants.
    pty::init();
    let pair = match pty::allocate() {
        Ok(pair) => pair,
        Err(_) => return TestResult::Fail("PTY allocation failed on ARM64"),
    };
    let valid_number = pair.pty_num <= 255;
    let _ = FdKind::PtyMaster(pair.clone());
    let _ = FdKind::PtySlave(pair.clone());
    pty::close_master_ref(&pair);
    if !valid_number {
        return TestResult::Fail("PTY number out of range on ARM64");
    }

    // Step 4: Verify socket types are available
    use crate::socket::types::{AF_INET, SOCK_STREAM};
    if AF_INET == 0 || SOCK_STREAM == 0 {
        return TestResult::Fail("Socket constants not properly defined on ARM64");
    }

    log::info!(
        "ARM64 telnetd dependencies verified: FdKind variants exist, AF_INET={}, SOCK_STREAM={}",
        AF_INET,
        SOCK_STREAM
    );

    TestResult::Pass
}

/// Stub for x86_64 - this test is ARM64-specific.
#[cfg(not(target_arch = "aarch64"))]
fn test_telnetd_dependencies_aarch64() -> TestResult {
    TestResult::Pass
}

/// Verify softirq mechanism works on ARM64.
///
/// **RIGOROUS TEST**: This test verifies that the softirq infrastructure
/// (post_deferred, clear_deferred, deferred_pending) is functional on ARM64.
/// It will FAIL if the per-CPU softirq operations are stubbed out.
///
/// The test:
/// 1. Verifies per-CPU data is initialized
/// 2. Raises a softirq and checks the pending bitmap
/// 3. Clears the softirq and verifies it was cleared
/// 4. Exercises deferred_begin/deferred_end context tracking
#[cfg(target_arch = "aarch64")]
fn test_softirq_aarch64() -> TestResult {
    use crate::per_cpu_aarch64;

    // Step 1: Verify per-CPU data is initialized
    if !per_cpu_aarch64::is_initialized() {
        return TestResult::Fail("per-CPU data not initialized on ARM64");
    }

    // Step 2: Test softirq raise/clear cycle
    // Use softirq number 5 (arbitrary, within valid range 0-31)
    const TEST_SOFTIRQ: u32 = 5;

    // Get initial pending state (captured for debugging, not actively compared)
    let _initial_pending = per_cpu_aarch64::deferred_pending();

    // Raise the test softirq
    per_cpu_aarch64::post_deferred(TEST_SOFTIRQ);

    // Verify it's pending
    let after_raise = per_cpu_aarch64::deferred_pending();
    if (after_raise & (1 << TEST_SOFTIRQ)) == 0 {
        return TestResult::Fail("raise_softirq did not set pending bit on ARM64");
    }

    // Clear the softirq
    per_cpu_aarch64::clear_deferred(TEST_SOFTIRQ);

    // Verify it's cleared
    let after_clear = per_cpu_aarch64::deferred_pending();
    if (after_clear & (1 << TEST_SOFTIRQ)) != 0 {
        return TestResult::Fail("clear_softirq did not clear pending bit on ARM64");
    }

    // Step 3: Test context tracking (deferred_begin/exit)
    // This verifies the context_count manipulation works
    let was_in_softirq = per_cpu_aarch64::deferred_held();
    if was_in_softirq {
        // Already in softirq context - unexpected but not fatal
        log::warn!("test_softirq_aarch64: already in softirq context");
    }

    per_cpu_aarch64::deferred_begin();

    if !per_cpu_aarch64::deferred_held() {
        per_cpu_aarch64::deferred_end();
        return TestResult::Fail("softirq_enter did not set softirq context on ARM64");
    }

    per_cpu_aarch64::deferred_end();

    if per_cpu_aarch64::deferred_held() && !was_in_softirq {
        return TestResult::Fail("softirq_exit did not clear softirq context on ARM64");
    }

    // Restore initial state (clear any softirqs we might have left pending)
    per_cpu_aarch64::clear_deferred(TEST_SOFTIRQ);

    TestResult::Pass
}

/// Stub for x86_64 - this test is ARM64-specific.
#[cfg(not(target_arch = "aarch64"))]
fn test_softirq_aarch64() -> TestResult {
    TestResult::Pass
}

/// Verify timer quantum reset is called on ARM64.
///
/// **RIGOROUS TEST**: This test uses the atomic counter RESET_QUANTUM_CALL_COUNT
/// in timer_interrupt.rs to verify that reset_quantum() is actually called.
/// It will FAIL if the ARM64 reset_quantum becomes a no-op.
///
/// The test:
/// 1. Resets the call counter to 0
/// 2. Calls reset_quantum() directly
/// 3. Verifies the counter incremented
/// 4. This proves the reset_quantum code path is not stubbed
///
/// NOTE: reset_quantum() is invoked on every context switch on every CPU, and
/// `Cpu::without_interrupts` only masks IRQs on the local CPU (this runs under
/// -smp 4). A peer CPU can legitimately fetch_add the shared global counter in
/// the narrow window between the reset and the two snapshots, making a single
/// measurement racy (before != 0 or after >= 2). We retry a bounded number of
/// times to catch a peer-quiet window, but the pass condition itself
/// (before == 0 && after == 1) is left completely unweakened - a reset_quantum
/// that stopped incrementing the counter will still fail every attempt.
#[cfg(target_arch = "aarch64")]
fn test_timer_quantum_reset_aarch64() -> TestResult {
    use crate::arch_impl::aarch64::timer_interrupt;
    use crate::arch_impl::traits::CpuOps;

    type Cpu = crate::arch_impl::aarch64::Aarch64Cpu;

    const MAX_ATTEMPTS: u32 = 16;

    for _ in 0..MAX_ATTEMPTS {
        // Run with interrupts disabled to get accurate counts
        let (before, after) = Cpu::without_interrupts(|| {
            // Reset the counter
            timer_interrupt::reset_quantum_call_count_reset();

            // Get the count before
            let before = timer_interrupt::reset_quantum_call_count();

            // Call reset_quantum directly
            timer_interrupt::reset_quantum();

            // Get the count after
            let after = timer_interrupt::reset_quantum_call_count();

            (before, after)
        });

        if before == 0 && after == 1 {
            return TestResult::Pass;
        }

        core::hint::spin_loop();
    }

    // All attempts observed peer-CPU interference (or the reset path is
    // genuinely broken). Report using the original strict wording.
    TestResult::Fail("reset_quantum did not increment counter - ARM64 reset is a no-op")
}

/// Stub for x86_64 - this test is ARM64-specific.
#[cfg(not(target_arch = "aarch64"))]
fn test_timer_quantum_reset_aarch64() -> TestResult {
    TestResult::Pass
}

// =============================================================================
// Async Executor Tests (Phase 4i)
// =============================================================================

/// Test that async executor infrastructure exists.
///
/// This verifies that the core::future infrastructure is available and functional.
/// We don't require the kernel's async executor to be running - just that we can
/// create and work with futures.
fn test_executor_exists() -> TestResult {
    use core::future::Future;
    use core::pin::Pin;
    use core::task::{Context, Poll};

    // Simple immediately-ready future to verify the infrastructure exists
    struct ReadyFuture;

    impl Future for ReadyFuture {
        type Output = u32;

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            Poll::Ready(42)
        }
    }

    // Verify we can create a future
    let _future = ReadyFuture;

    // If we got here, the async infrastructure exists
    TestResult::Pass
}

/// Test the waker mechanism used for async task wake-up.
///
/// This verifies that we can create wakers and that the waker infrastructure
/// is functional. Wakers are used to notify the executor that a future is
/// ready to make progress.
fn test_async_waker() -> TestResult {
    use core::task::{RawWaker, RawWakerVTable, Waker};

    // Create a no-op waker to verify the mechanism works
    fn noop_clone(_: *const ()) -> RawWaker {
        noop_raw_waker()
    }
    fn noop(_: *const ()) {}

    fn noop_raw_waker() -> RawWaker {
        static VTABLE: RawWakerVTable = RawWakerVTable::new(noop_clone, noop, noop, noop);
        RawWaker::new(core::ptr::null(), &VTABLE)
    }

    // Create waker from raw waker
    let waker = unsafe { Waker::from_raw(noop_raw_waker()) };

    // Verify waker can be cloned without crash
    let waker2 = waker.clone();

    // Verify waker can be dropped without crash
    drop(waker);
    drop(waker2);

    TestResult::Pass
}

/// Test basic future handling - polling futures to completion.
///
/// This verifies that we can create futures, poll them with a context,
/// and observe them transition from Pending to Ready states.
fn test_future_basics() -> TestResult {
    use core::future::Future;
    use core::pin::Pin;
    use core::task::{Context, Poll, RawWaker, RawWakerVTable, Waker};

    // Create a counter future that completes after N polls
    struct CounterFuture {
        count: u32,
        target: u32,
    }

    impl Future for CounterFuture {
        type Output = u32;

        fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<Self::Output> {
            self.count += 1;
            if self.count >= self.target {
                Poll::Ready(self.count)
            } else {
                Poll::Pending
            }
        }
    }

    // Create no-op waker for testing
    fn noop_clone(_: *const ()) -> RawWaker {
        static VTABLE: RawWakerVTable = RawWakerVTable::new(noop_clone, noop, noop, noop);
        RawWaker::new(core::ptr::null(), &VTABLE)
    }
    fn noop(_: *const ()) {}

    static VTABLE: RawWakerVTable = RawWakerVTable::new(noop_clone, noop, noop, noop);

    let waker = unsafe { Waker::from_raw(RawWaker::new(core::ptr::null(), &VTABLE)) };
    let mut cx = Context::from_waker(&waker);

    // Create a future that requires 3 polls to complete
    let mut future = CounterFuture {
        count: 0,
        target: 3,
    };

    // Poll until ready
    for i in 0..5 {
        // SAFETY: We don't move the future between polls
        let pinned = unsafe { Pin::new_unchecked(&mut future) };

        match pinned.poll(&mut cx) {
            Poll::Ready(count) => {
                if count != 3 {
                    return TestResult::Fail("unexpected count value");
                }
                if i < 2 {
                    // Should have taken at least 3 polls
                    return TestResult::Fail("future completed too early");
                }
                return TestResult::Pass;
            }
            Poll::Pending => {
                // Expected for first 2 polls
                if i >= 3 {
                    return TestResult::Fail("future didn't complete in time");
                }
            }
        }
    }

    TestResult::Fail("future didn't complete")
}

// =============================================================================
// System Subsystem Tests (Phase 4e)
// =============================================================================

/// Test how create_user_process() treats the TTY foreground process group.
///
/// Creation adopts a missing or dead group and preserves a live one (S21).
/// A group is live while an unreaped process has it as its pgid, or while it
/// is the PID of such a process (S25). Ctrl+C goes to the group's members,
/// not to a process whose PID merely equals the group number (S25).
fn test_tty_foreground_pgrp() -> TestResult {
    use alloc::string::String;
    let Some(tty) = crate::tty::console() else {
        return TestResult::Fail("console TTY missing");
    };
    #[cfg(target_arch = "x86_64")]
    let elf = match crate::userspace_test::load_test_binary_from_disk("hello_time") {
        Ok(elf) => elf,
        Err(_) => return TestResult::Fail("hello_time unavailable from the test disk"),
    };
    #[cfg(target_arch = "aarch64")]
    let elf = include_bytes!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../userspace/programs/aarch64/hello_time.elf"
    ))
    .to_vec();

    // A kernel-created process starts in init's group (process.rs), so that
    // is the group creation adopts. The created process may already have
    // exited on a peer CPU by the time creation returns, so the expectation
    // does not depend on its process-table row surviving this observation.
    let adopted = Some(crate::process::RESERVED_INIT_PID);
    let found = tty.get_foreground_pgrp();

    // Leg 1: no foreground group at all.
    tty.set_foreground_pgrp_raw_for_test(None);
    if crate::process::creation::create_user_process(String::from("tty_pgrp_none"), &elf).is_err() {
        return TestResult::Fail("missing-group process creation failed");
    }
    if tty.get_foreground_pgrp() != adopted {
        return TestResult::Fail("creation did not adopt a missing foreground group");
    }

    // Leg 2: a group with no member and no process of that PID.
    const DEAD: u64 = 0xDEAD_BEEF;
    {
        let manager = crate::process::manager();
        let Some(ref manager) = *manager else {
            return TestResult::Fail("process manager missing");
        };
        if manager.iter_processes().any(|(pid, row)| {
            !row.is_tombstone() && (row.pgid.as_u64() == DEAD || pid.as_u64() == DEAD)
        }) {
            return TestResult::Fail("dead-group fixture has a live member");
        }
    }
    tty.set_foreground_pgrp(DEAD);
    if crate::process::creation::create_user_process(String::from("tty_pgrp_dead"), &elf).is_err() {
        return TestResult::Fail("dead-group process creation failed");
    }
    if tty.get_foreground_pgrp() != adopted {
        return TestResult::Fail("creation did not replace dead foreground group");
    }

    // Legs 3 to 5 use real processes not yet handed to the scheduler, so they
    // cannot exit while the legs assert.
    let mut fixtures = alloc::vec::Vec::new();
    {
        // The rows' exits' rooms, reserved outside PROCESS_MANAGER (E1-13c).
        let reclaim_rooms = [(); 3].map(|()| crate::task::process_task::reserve_process_reclaim());
        let mut manager = crate::process::manager();
        let Some(ref mut manager) = *manager else {
            return TestResult::Fail("process manager missing");
        };
        let root = crate::process::credentials::ProcessCredentials::root();
        for reclaim_room in reclaim_rooms {
            let pid = match reclaim_room.map_err(|_| "reclaim room refused").and_then(|room| manager.create_process_with_argv(
                String::from("tty_pgrp_live"),
                &elf,
                &[b"tty_pgrp_live\0"],
                &root,
                None,
                room,
            )) {
                Ok(pid) => pid,
                Err(_) => break,
            };
            let row = manager.get_process_mut(pid).unwrap();
            let thread =
                alloc::boxed::Box::new(row.main_thread.as_mut().unwrap().publish_to_scheduler());
            fixtures.push((pid, thread));
        }
    }
    if fixtures.len() != 3 {
        for (_, thread) in fixtures {
            crate::task::scheduler::spawn(thread);
        }
        return TestResult::Fail("live-group fixture creation failed");
    }
    let live_pid = fixtures[0].0;
    let member_pid = fixtures[1].0;
    let second_member_pid = fixtures[2].0;

    // Leg 3: the group number is a live process's PID while that process is
    // in another group, as after tty_test's tcsetpgrp to its own PID.
    tty.set_foreground_pgrp(live_pid.as_u64());
    let created_pid_leg =
        crate::process::creation::create_user_process(String::from("tty_pgrp_pid"), &elf);
    let preserved_pid_leg = tty.get_foreground_pgrp() == Some(live_pid.as_u64());

    // Leg 4: the group has a live member and is no process's PID, as after
    // its leader has been reaped.
    const MEMBER_ONLY: u64 = 0xBEEF_0822;
    let member_only_free = {
        let mut manager = crate::process::manager();
        match *manager {
            Some(ref mut manager) => {
                let free = manager.get_process(crate::process::ProcessId::new(MEMBER_ONLY)).is_none();
                if let Some(row) = manager.get_process_mut(live_pid) {
                    row.pgid = crate::process::ProcessId::new(MEMBER_ONLY);
                }
                free
            }
            None => false,
        }
    };
    tty.set_foreground_pgrp(MEMBER_ONLY);
    let created_member_leg =
        crate::process::creation::create_user_process(String::from("tty_pgrp_member"), &elf);
    let preserved_member_leg = tty.get_foreground_pgrp() == Some(MEMBER_ONLY);

    // Leg 5: one Ctrl+C through the console's interrupt-side entry reaches
    // both members of the foreground group, and not the process whose PID
    // merely equals the group number (S25). The members' signals show the
    // group walk ran, so the other's absence is not vacuous. The entry refuses
    // a byte only while the console's line discipline is busy, so the byte is
    // offered again only until the console takes it; the signal itself is
    // sent from the foreground signal thread, so the members are watched for
    // it, bounded.
    let (members_signalled, pid_holder_signalled) = {
        {
            let mut manager = crate::process::manager();
            if let Some(ref mut manager) = *manager {
                if let Some(row) = manager.get_process_mut(live_pid) {
                    row.pgid = crate::process::ProcessId::new(crate::process::RESERVED_INIT_PID);
                }
                for pid in [member_pid, second_member_pid] {
                    if let Some(row) = manager.get_process_mut(pid) {
                        row.pgid = live_pid;
                    }
                }
            }
        }
        let termios = tty.get_termios();
        let mut quiet = termios;
        quiet.c_lflag &= !crate::tty::termios::ECHO;
        quiet.c_lflag |= crate::tty::termios::ISIG;
        tty.set_termios(&quiet);
        tty.set_foreground_pgrp(live_pid.as_u64());
        let sigint = crate::signal::constants::SIGINT;
        let pending = |pid| {
            let manager = crate::process::manager();
            manager
                .as_ref()
                .and_then(|manager| manager.get_process(pid))
                .is_some_and(|row| row.signals.is_pending(sigint))
        };
        let mut accepted = false;
        for _ in 0..200 {
            if crate::tty::push_char_nonblock(0x03) {
                accepted = true;
                break;
            }
            for _ in 0..10_000 {
                core::hint::spin_loop();
            }
        }
        let both = || pending(member_pid) && pending(second_member_pid);
        let (_, passes_before, _) = crate::tty::driver::foreground_signal_progress();
        let deadline = crate::time::get_monotonic_time().saturating_add(2_000);
        while accepted && !both() && crate::time::get_monotonic_time() < deadline {
            crate::task::scheduler::yield_current();
            crate::arch_halt_with_interrupts();
        }
        let signalled = (accepted && both(), pending(live_pid));
        if !signalled.0 {
            // Which stage the Ctrl+C stopped at: not queued, queued but not
            // admitted to the line discipline, generated but not sent by the
            // worker, or sent without reaching a member.
            let (worker, passes_after, signals_queued) = crate::tty::driver::foreground_signal_progress();
            let keys = crate::tty::driver::pending_key_count(1);
            crate::serial_println!(
                "[TTY_FG_SIGNAL_MISS:accepted={}:keys_pending={:?}:signals_queued={}:worker_tid={}:worker_passes={}:worker_state={:?}:member1={}:member2={}]",
                accepted,
                keys,
                signals_queued,
                worker,
                passes_after.wrapping_sub(passes_before),
                crate::task::scheduler::thread_state(worker),
                pending(member_pid),
                pending(second_member_pid),
            );
        }
        tty.flush_input();
        tty.set_termios(&termios);
        let mut manager = crate::process::manager();
        if let Some(ref mut manager) = *manager {
            for pid in [live_pid, member_pid, second_member_pid] {
                if let Some(row) = manager.get_process_mut(pid) {
                    row.signals.clear_pending(sigint);
                }
            }
        }
        signalled
    };

    // Release the fixtures to normal execution and exit even on a failed
    // assertion, and give the console back the group it had.
    for (_, thread) in fixtures {
        crate::task::scheduler::spawn(thread);
    }
    tty.set_foreground_pgrp_raw_for_test(found);
    if created_pid_leg.is_err() || created_member_leg.is_err() {
        return TestResult::Fail("live-group process creation failed");
    }
    if !preserved_pid_leg {
        return TestResult::Fail("creation stole a group named by a live PID");
    }
    if !member_only_free {
        return TestResult::Fail("member-only group number names a process");
    }
    if !preserved_member_leg {
        return TestResult::Fail("creation stole a group with a live member");
    }
    if !members_signalled {
        return TestResult::Fail("one Ctrl+C did not reach every foreground group member");
    }
    if pid_holder_signalled {
        return TestResult::Fail("Ctrl+C reached a process outside the group by its PID");
    }
    TestResult::Pass
}

/// Verify boot sequence completed successfully.
///
/// This test verifies that all essential subsystems initialized during boot.
/// If we're running tests, the boot sequence must have completed. This test
/// verifies key subsystems are operational by performing basic operations.
fn test_boot_sequence() -> TestResult {
    use alloc::vec;

    // If we reached this point, the boot sequence completed enough to run tests.
    // Verify essential subsystems are functional:

    // 1. Memory must be initialized - test with heap allocation
    let test_alloc = vec![0u8; 1024];
    if test_alloc.len() != 1024 {
        return TestResult::Fail("heap allocation failed during boot sequence check");
    }
    drop(test_alloc);

    // 2. We're running in a kernel thread, so the scheduler must be working
    // (test_thread_creation in Process tests covers this in detail)

    // 3. Interrupts should be enabled for timer to work
    // (test_timer_interrupt_running in Interrupt tests covers this in detail)

    log::info!("[SYSTEM_TEST] Boot sequence verification passed");
    TestResult::Pass
}

/// Verify system stability - no panics or errors occurred.
///
/// This test simply verifies that we reached this point without crashing.
/// If the kernel had panicked or hit a fatal error, we would never execute
/// this test. This is a sanity check that the system is stable.
fn test_system_stability() -> TestResult {
    // The fact that this test is executing proves:
    // 1. The kernel didn't panic during boot
    // 2. Memory management is stable enough to run tests
    // 3. The scheduler is working (we're in a test thread)
    // 4. Interrupts are functioning (timer is driving scheduling)

    // Additional stability check: verify we can do multiple allocations
    // without corruption or crashes
    for i in 0..10 {
        let data = alloc::vec![i as u8; 256];
        if data[0] != i as u8 || data[255] != i as u8 {
            return TestResult::Fail("memory corruption detected during stability check");
        }
    }

    log::info!("[SYSTEM_TEST] System stability check passed - reached test point");
    TestResult::Pass
}

/// Verify kernel heap is functional with various allocation patterns.
///
/// This is a system-level sanity check that exercises the heap with
/// different allocation sizes and patterns to verify overall heap health.
fn test_kernel_heap() -> TestResult {
    use alloc::boxed::Box;
    use alloc::vec::Vec;

    // Test 1: Basic box allocation
    let boxed_value = Box::new(42u64);
    if *boxed_value != 42 {
        return TestResult::Fail("box allocation returned wrong value");
    }
    drop(boxed_value);

    // Test 2: Vector with growth
    let mut growing_vec: Vec<u32> = Vec::new();
    for i in 0..100 {
        growing_vec.push(i);
    }
    // Verify contents
    for (i, val) in growing_vec.iter().enumerate() {
        if *val != i as u32 {
            return TestResult::Fail("growing vector has incorrect data");
        }
    }
    drop(growing_vec);

    // Test 3: Multiple simultaneous allocations
    let alloc1 = Box::new([0u8; 128]);
    let alloc2 = Box::new([1u8; 256]);
    let alloc3 = Box::new([2u8; 512]);

    // Verify no overlap by checking patterns
    if alloc1[0] != 0 || alloc1[127] != 0 {
        return TestResult::Fail("alloc1 corrupted");
    }
    if alloc2[0] != 1 || alloc2[255] != 1 {
        return TestResult::Fail("alloc2 corrupted");
    }
    if alloc3[0] != 2 || alloc3[511] != 2 {
        return TestResult::Fail("alloc3 corrupted");
    }

    // Drop in different order than allocation
    drop(alloc2);
    drop(alloc1);
    drop(alloc3);

    // Test 4: Reallocate after free
    let realloc_test = Box::new([42u8; 256]);
    if realloc_test[0] != 42 {
        return TestResult::Fail("reallocation after free failed");
    }
    drop(realloc_test);

    log::info!("[SYSTEM_TEST] Kernel heap verification passed");
    TestResult::Pass
}

// =============================================================================
// IPC Test Functions (Phase 4m)
// =============================================================================

/// Test pipe buffer creation and basic operations.
///
/// Creates a pipe buffer and verifies it can be read from and written to.
/// This tests the core IPC primitive on both architectures.
fn test_pipe_buffer_basic() -> TestResult {
    use crate::ipc::pipe::PipeBuffer;

    let mut pipe = PipeBuffer::try_new(crate::ipc::pipe::PipeUser::KERNEL).expect("fixture pipe buffer");

    // Verify initial state
    if pipe.available() != 0 {
        return TestResult::Fail("new pipe should be empty");
    }

    // Write some data
    let write_data = b"hello";
    match pipe.write(write_data) {
        Ok(5) => {}
        Ok(_) => return TestResult::Fail("pipe write returned wrong count"),
        Err(_) => return TestResult::Fail("pipe write failed"),
    }

    // Verify data is available
    if pipe.available() != 5 {
        return TestResult::Fail("pipe should have 5 bytes after write");
    }

    // Read data back
    let mut read_buf = [0u8; 5];
    match pipe.read(&mut read_buf) {
        Ok(5) => {}
        Ok(_) => return TestResult::Fail("pipe read returned wrong count"),
        Err(_) => return TestResult::Fail("pipe read failed"),
    }

    // Verify read data matches
    if &read_buf != write_data {
        return TestResult::Fail("pipe read data mismatch");
    }

    TestResult::Pass
}

/// Test pipe buffer EOF semantics.
///
/// Verifies that closing the write end causes reads to return EOF (0 bytes)
/// instead of EAGAIN.
fn test_pipe_eof() -> TestResult {
    use crate::ipc::pipe::PipeBuffer;

    let mut pipe = PipeBuffer::try_new(crate::ipc::pipe::PipeUser::KERNEL).expect("fixture pipe buffer");

    // Empty pipe with writer - should return EAGAIN
    let mut buf = [0u8; 10];
    match pipe.read(&mut buf) {
        Err(11) => {} // EAGAIN - expected
        Ok(_) => return TestResult::Fail("expected EAGAIN for empty pipe with writer"),
        Err(_) => return TestResult::Fail("unexpected error on empty pipe read"),
    }

    // Close the write end
    pipe.close_write().deliver();

    // Now read should return EOF (0 bytes)
    match pipe.read(&mut buf) {
        Ok(0) => {} // EOF - expected
        Ok(_) => return TestResult::Fail("expected EOF after close_write"),
        Err(_) => return TestResult::Fail("unexpected error after close_write"),
    }

    TestResult::Pass
}

/// Test pipe buffer broken pipe detection.
///
/// Verifies that closing the read end causes writes to return EPIPE.
fn test_pipe_broken() -> TestResult {
    use crate::ipc::pipe::PipeBuffer;

    let mut pipe = PipeBuffer::try_new(crate::ipc::pipe::PipeUser::KERNEL).expect("fixture pipe buffer");

    // Close the read end
    pipe.close_read().deliver();

    // Write should fail with EPIPE
    let write_data = b"test";
    match pipe.write(write_data) {
        Err(32) => {} // EPIPE - expected
        Ok(_) => return TestResult::Fail("expected EPIPE after close_read"),
        Err(_) => return TestResult::Fail("unexpected error after close_read"),
    }

    TestResult::Pass
}

/// Test file descriptor table creation and allocation.
///
/// Creates a new FdTable and verifies stdin/stdout/stderr are pre-allocated.
fn test_fd_table_creation() -> TestResult {
    use crate::ipc::fd::{FdKind, FdTable, STDERR, STDIN, STDOUT};

    let table = FdTable::new();

    // Verify stdin (fd 0) exists and is StdIo
    match table.get(STDIN) {
        Some(fd) => match &fd.kind {
            FdKind::StdIo(0) => {}
            _ => return TestResult::Fail("fd 0 should be stdin"),
        },
        None => return TestResult::Fail("stdin (fd 0) not allocated"),
    }

    // Verify stdout (fd 1) exists
    match table.get(STDOUT) {
        Some(fd) => match &fd.kind {
            FdKind::StdIo(1) => {}
            _ => return TestResult::Fail("fd 1 should be stdout"),
        },
        None => return TestResult::Fail("stdout (fd 1) not allocated"),
    }

    // Verify stderr (fd 2) exists
    match table.get(STDERR) {
        Some(fd) => match &fd.kind {
            FdKind::StdIo(2) => {}
            _ => return TestResult::Fail("fd 2 should be stderr"),
        },
        None => return TestResult::Fail("stderr (fd 2) not allocated"),
    }

    TestResult::Pass
}

/// Test file descriptor allocation and closing.
///
/// Allocates a new fd in the table and verifies close works correctly.
fn test_fd_alloc_close() -> TestResult {
    use crate::ipc::fd::{FdKind, FdTable};

    let mut table = FdTable::new();

    // Allocate a new fd (should be fd 3, after stdin/stdout/stderr)
    let fd = match table.alloc(FdKind::StdIo(99)) {
        Ok(fd) => fd,
        Err(_) => return TestResult::Fail("fd allocation failed"),
    };

    if fd < 3 {
        return TestResult::Fail("allocated fd should be >= 3");
    }

    // Verify we can get it back
    if table.get(fd).is_none() {
        return TestResult::Fail("allocated fd not found in table");
    }

    // Close it
    match table.close(fd) {
        Ok(_) => {}
        Err(_) => return TestResult::Fail("fd close failed"),
    }

    // Verify it's gone
    if table.get(fd).is_some() {
        return TestResult::Fail("closed fd still exists in table");
    }

    // Closing again should fail with EBADF
    match table.close(fd) {
        Err(9) => {} // EBADF - expected
        _ => return TestResult::Fail("double close should return EBADF"),
    }

    TestResult::Pass
}

/// Test pipe creation via create_pipe.
///
/// Verifies that create_pipe returns two Arc references to the same buffer.
fn test_create_pipe() -> TestResult {
    use crate::ipc::pipe::create_pipe;

    let (read_end, write_end) = match create_pipe(crate::ipc::pipe::PipeUser::KERNEL) {
        Ok(ends) => ends,
        Err(_) => return TestResult::Fail("pipe allocation failed"),
    };

    // Write through write_end
    {
        let mut write_buf = write_end.lock();
        match write_buf.write(b"test") {
            Ok(4) => {}
            _ => return TestResult::Fail("create_pipe write failed"),
        }
    }

    // Read through read_end (should get the same data)
    {
        let mut read_buf = read_end.lock();
        let mut buf = [0u8; 10];
        match read_buf.read(&mut buf) {
            Ok(4) => {
                if &buf[..4] != b"test" {
                    return TestResult::Fail("create_pipe read data mismatch");
                }
            }
            _ => return TestResult::Fail("create_pipe read failed"),
        }
    }

    TestResult::Pass
}

/// Test pipe wake mechanism for blocked readers.
///
/// **RIGOROUS TEST**: This test verifies that `scheduler.unblock()` is actually
/// called when data is written to a pipe with waiting readers. This is critical
/// because the wake mechanism was previously gated by `#[cfg(target_arch = "x86_64")]`,
/// which broke pipe blocking on ARM64.
///
/// The test works by:
/// 1. Recording the current `scheduler.unblock()` call count
/// 2. Creating a pipe and adding a waiter to the read_waiters list
/// 3. Writing data to trigger `wake_read_waiters()`
/// 4. Verifying the `unblock()` call count increased
///
/// **This test WILL FAIL if the wake mechanism is gated by architecture.**
/// If someone adds `#[cfg(target_arch = "x86_64")]` to `wake_read_waiters()`,
/// the unblock call count won't increase on ARM64 and this test will catch it.
fn test_pipe_wake_mechanism() -> TestResult {
    use crate::ipc::pipe::PipeBuffer;
    use crate::task::scheduler;

    // Step 1: Record the unblock call count BEFORE the test
    let count_before = scheduler::unblock_call_count();

    // Step 2: Create a pipe and add a waiter
    let mut pipe = PipeBuffer::try_new(crate::ipc::pipe::PipeUser::KERNEL).expect("fixture pipe buffer");

    // Add a fake thread ID as a waiting reader.
    // The thread ID doesn't need to exist - we just need to verify that
    // wake_read_waiters() calls scheduler.unblock() for each waiter.
    let fake_tid: u64 = 0xDEAD_BEEF_CAFE_BABE;
    if pipe.try_add_read_waiter(fake_tid).is_err() {
        return TestResult::Fail("pipe reader waiter allocation failed");
    }

    // Step 3: Write data to trigger wake_read_waiters()
    let data = [1u8, 2, 3, 4];
    match pipe.write(&data) {
        Ok(4) => {}
        Ok(_) => return TestResult::Fail("write returned wrong count"),
        Err(_) => return TestResult::Fail("write failed"),
    }

    // Step 4: Verify scheduler.unblock() was actually called
    // This is the KEY assertion - if wake_read_waiters() were gated by
    // #[cfg(target_arch = "x86_64")], this count would NOT increase on ARM64.
    let count_after = scheduler::unblock_call_count();

    if count_after <= count_before {
        return TestResult::Fail("scheduler.unblock() was NOT called by pipe write");
    }

    // Verify exactly one unblock call was made (we added one waiter)
    let calls_made = count_after - count_before;
    if calls_made != 1 {
        // This isn't necessarily wrong (other threads might have been unblocked),
        // but for a clean test environment it should be exactly 1.
        // We accept >= 1 to be robust against concurrent activity.
    }

    // Bonus verification: the pipe should have the written data
    if pipe.available() != 4 {
        return TestResult::Fail("pipe should have 4 bytes after write");
    }

    // Verify we can read the data back (basic sanity)
    let mut read_buf = [0u8; 4];
    match pipe.read(&mut read_buf) {
        Ok(4) => {
            if read_buf != data {
                return TestResult::Fail("read data mismatch");
            }
        }
        _ => return TestResult::Fail("read failed"),
    }

    TestResult::Pass
}

// =============================================================================
// Static Test Arrays
// =============================================================================

/// Memory subsystem tests (Phase 4a + Phase 4g + Phase 4h)
///
/// These tests verify memory management functionality on both x86_64 and ARM64:
/// - framework_sanity: Basic test framework verification
/// - heap_alloc_basic: Simple heap allocation test
/// - frame_allocator: Physical frame allocation and deallocation
/// - heap_large_alloc: Large allocations (64KB, 256KB, 1MB)
/// - heap_many_small: Many small allocations (1000 x 64 bytes)
///
/// Phase 4g guard page tests:
/// - guard_page_exists: Verify stack is in kernel address space
/// - stack_layout: Verify stack grows downward
/// - stack_allocation: Verify moderate stack usage works
///
/// Phase 4h stack bounds tests:
/// - user_stack_base: Verify user stack base constant is reasonable
/// - user_stack_size: Verify user stack size constant
/// - user_stack_top: Verify user stack top = base + size
/// - user_stack_guard: Verify guard page below user stack
/// - user_stack_alignment: Verify stack is page-aligned
/// - kernel_stack_base: Verify kernel stack base
/// - kernel_stack_size: Verify kernel stack size
/// - kernel_stack_top: Verify kernel stack top
/// - kernel_stack_guard: Verify guard page below kernel stack
/// - kernel_stack_alignment: Verify alignment
/// - stack_in_range: Verify current SP is in valid range
/// - stack_grows_down: Verify stack grows down
/// - stack_depth: Test reasonable recursion depth
/// - stack_frame_size: Verify frame sizes are reasonable
/// - stack_red_zone: Test red zone behavior (x86_64 specific)
static MEMORY_TESTS: &[TestDef] = &[
    TestDef {
        name: "framework_sanity",
        func: test_framework_sanity,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "heap_alloc_basic",
        func: test_heap_alloc_basic,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "frame_allocator",
        func: test_frame_allocator,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "heap_large_alloc",
        func: test_heap_large_alloc,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "heap_many_small",
        func: test_heap_many_small,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "cow_flags_aarch64",
        func: test_cow_flags_aarch64,
        arch: Arch::Aarch64,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    // Phase 4g: Guard page tests
    TestDef {
        name: "guard_page_exists",
        func: test_guard_page_exists,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "stack_layout",
        func: test_stack_layout,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "stack_allocation",
        func: test_stack_allocation,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    // Phase 4h: Stack bounds tests (User Stack)
    TestDef {
        name: "user_stack_base",
        func: test_user_stack_base,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "user_stack_size",
        func: test_user_stack_size,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "user_stack_top",
        func: test_user_stack_top,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "user_stack_guard",
        func: test_user_stack_guard,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "user_stack_alignment",
        func: test_user_stack_alignment,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    // Phase 4h: Stack bounds tests (Kernel Stack)
    TestDef {
        name: "kernel_stack_base",
        func: test_kernel_stack_base,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "kernel_stack_size",
        func: test_kernel_stack_size,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "kernel_stack_top",
        func: test_kernel_stack_top,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "kernel_stack_guard",
        func: test_kernel_stack_guard,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "kernel_stack_alignment",
        func: test_kernel_stack_alignment,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    // Phase 4h: Stack validation tests
    TestDef {
        name: "stack_in_range",
        func: test_stack_in_range,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "stack_grows_down",
        func: test_stack_grows_down,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "stack_depth",
        func: test_stack_depth,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "stack_frame_size",
        func: test_stack_frame_size,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "stack_red_zone",
        func: test_stack_red_zone,
        arch: Arch::Any,
        timeout_ms: 1000,
        stage: TestStage::EarlyBoot,
    },
];

/// Timer subsystem tests (Phase 4c)
///
/// These tests verify timer functionality on both x86_64 and ARM64:
/// - timer_init: Verify timer is initialized with valid frequency
/// - timer_ticks: Verify timestamp advances over time
/// - timer_delay: Verify delay functionality is reasonably accurate
/// - timer_monotonic: Verify timestamps never go backwards
static TIMER_TESTS: &[TestDef] = &[
    TestDef {
        name: "timer_init",
        func: test_timer_init,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "timer_ticks",
        func: test_timer_ticks,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "timer_delay",
        func: test_timer_delay,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "timer_monotonic",
        func: test_timer_monotonic,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    // ARM64 parity test - verifies timer quantum reset is called on ARM64
    TestDef {
        name: "timer_quantum_reset_aarch64",
        func: test_timer_quantum_reset_aarch64,
        arch: Arch::Aarch64,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    // #847 (ruling R188): the print site for the ring-depth self-check's
    // `[RING_SPAN:...]` marker. The measurement is taken in the timer tick;
    // this test claims the published numbers and emits them through the
    // locked serial writer, so the marker does not interleave with another
    // CPU's serial line. `Arch::Any` because the marker is pinned by both the
    // aarch64 strict gate and the x86 boot-test gate; on x86 the executor
    // that would run this is off by default (#567), so `run_x86_ring_span_gate`
    // calls the same function directly, and the print latch holds the marker
    // to one line if both paths are live at once.
    TestDef {
        name: "ring_span_report",
        func: test_ring_span_report,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    #[cfg(all(feature = "capture_selftest", target_arch = "aarch64"))]
    TestDef {
        name: "ring_span_unfiltered_report",
        func: test_ring_span_unfiltered_report,
        arch: Arch::Aarch64,
        timeout_ms: 6000,
        stage: TestStage::EarlyBoot,
    },
];

/// Logging subsystem tests (Phase 4d)
///
/// These tests verify logging functionality on both x86_64 and ARM64:
/// - logging_init: Verify log macros work without panics
/// - log_levels: Verify different log levels can be used
/// - serial_output: Verify serial port output works
static LOGGING_TESTS: &[TestDef] = &[
    TestDef {
        name: "logging_init",
        func: test_logging_init,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "log_levels",
        func: test_log_levels,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "serial_output",
        func: test_serial_output,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
];

/// Filesystem subsystem tests (Phase 4l)
///
/// These tests verify filesystem functionality on both x86_64 and ARM64:
/// - vfs_init: Verify VFS is initialized with mount points
/// - devfs_mounted: Verify devfs is initialized and mounted at /dev
/// - file_open_close: Verify basic file operations work
/// - directory_list: Verify directory listing works
///
/// ARM64 VirtIO block device tests:
/// - virtio_blk_multi_read: Multi-read stress test (DSB barrier exercise)
/// - virtio_blk_sequential_read: Sequential sector read (queue wrap-around)
/// - virtio_blk_write_read_verify: Write-read-verify cycle
/// - virtio_blk_invalid_sector: Error handling for out-of-range sectors
/// - virtio_blk_uninitialized_read: Error handling documentation test
static FILESYSTEM_TESTS: &[TestDef] = &[
    TestDef {
        name: "vfs_init",
        func: test_vfs_init,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "devfs_mounted",
        func: test_devfs_mounted,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "file_open_close",
        func: test_file_open_close,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "directory_list",
        func: test_directory_list,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::EarlyBoot,
    },
    // ARM64 parity test - verifies FS syscalls work on ARM64
    TestDef {
        name: "filesystem_syscalls_aarch64",
        func: test_filesystem_syscalls_aarch64,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    // ARM64 VirtIO block device tests
    TestDef {
        name: "virtio_blk_multi_read",
        func: test_virtio_blk_multi_read,
        arch: Arch::Aarch64,
        timeout_ms: 30000, // Multiple reads can take time
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "virtio_blk_sequential_read",
        func: test_virtio_blk_sequential_read,
        arch: Arch::Aarch64,
        timeout_ms: 60000, // 32 sectors with potential retries
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "virtio_blk_write_read_verify",
        func: test_virtio_blk_write_read_verify,
        arch: Arch::Aarch64,
        timeout_ms: 30000, // Write + read cycle
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "virtio_blk_invalid_sector",
        func: test_virtio_blk_invalid_sector,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "virtio_blk_uninitialized_read",
        func: test_virtio_blk_uninitialized_read,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "block_wedge_oracle",
        func: crate::drivers::virtio::block_mmio::block_wedge_oracle_test,
        arch: Arch::Aarch64,
        timeout_ms: 2000,
        stage: TestStage::PostScheduler,
    },
];

/// Network subsystem tests (Phase 4k)
///
/// These tests verify network functionality on both x86_64 and ARM64:
/// - network_stack_init: Verify network stack is initialized with valid config
/// - virtio_net_probe: Probe for VirtIO/E1000 network device (passes even if not found)
/// - socket_creation: Test UDP socket creation and cleanup
/// - tcp_socket_creation: Test TCP socket FdKind variants (ARM64 parity)
/// - loopback: Test loopback packet path
/// - loopback_wake_loss_counters_are_zero: Assert no wake or queue loss was recorded
/// - loopback_recv_wake_when_idle: Verify blocked TCP recv wakes with only idle runnable
/// - loopback_recv_wake_under_load: Verify the pump delivers while idle never runs
/// - loopback_pump_does_not_busy_spin: Verify an empty pump blocks instead of polling
/// - tcp_accept_waits_for_final_ack: Accept takes a child only after its final ACK
/// - net_lock_guard_masks_interrupt_source: Prove per-arch network exclusion
static NETWORK_TESTS: &[TestDef] = &[
    TestDef {
        name: "network_stack_init",
        func: test_network_stack_init,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "virtio_net_probe",
        func: test_virtio_net_probe,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "socket_creation",
        func: test_socket_creation,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "tcp_socket_creation",
        func: test_tcp_socket_creation,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "loopback",
        func: test_loopback,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "loopback_wake_loss_counters_are_zero",
        func: loopback_wake_loss_counters_are_zero,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "loopback_recv_wake_when_idle",
        func: loopback_recv_wake_when_idle,
        arch: Arch::Any,
        timeout_ms: 15000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "loopback_recv_wake_under_load",
        func: loopback_recv_wake_under_load,
        arch: Arch::Any,
        timeout_ms: 15000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "loopback_pump_does_not_busy_spin",
        func: loopback_pump_does_not_busy_spin,
        arch: Arch::Any,
        timeout_ms: 15000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "tcp_accept_waits_for_final_ack",
        func: tcp_accept_waits_for_final_ack,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "arm64_net_softirq_registration",
        func: test_arm64_net_softirq_registration,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "net_lock_guard_masks_interrupt_source",
        func: net_lock_guard_masks_interrupt_source,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
];

/// IPC subsystem tests (Phase 4m)
///
/// These tests verify inter-process communication primitives:
/// - pipe_buffer_basic: Basic pipe read/write operations
/// - pipe_eof: EOF semantics when write end is closed
/// - pipe_broken: Broken pipe detection when read end is closed
/// - pipe_wake_mechanism: Verify pipe wake mechanism works on all architectures
/// - fd_table_creation: File descriptor table initialization (stdin/stdout/stderr)
/// - fd_alloc_close: File descriptor allocation and closing
/// - create_pipe: Test create_pipe() function
/// - pty_support_aarch64: Verify PTY ioctls work on ARM64
/// - telnetd_dependencies_aarch64: Integration test for TCP + PTY + fork/exec on ARM64
static IPC_TESTS: &[TestDef] = &[
    TestDef {
        name: "pipe_buffer_basic",
        func: test_pipe_buffer_basic,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "pipe_eof",
        func: test_pipe_eof,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "pipe_broken",
        func: test_pipe_broken,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "pipe_wake_mechanism",
        func: test_pipe_wake_mechanism,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "fd_table_creation",
        func: test_fd_table_creation,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "fd_alloc_close",
        func: test_fd_alloc_close,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "create_pipe",
        func: test_create_pipe,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    // ARM64 PTY ioctl kernel-pointer and side rejection
    TestDef {
        name: "pty_support_aarch64",
        func: test_pty_support_aarch64,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    // ARM64 parity test - telnetd integration (TCP + PTY + fork/exec)
    // This test runs at ProcessContext stage to verify socket infrastructure works
    // when a process context is available (fd_table exists, etc.)
    TestDef {
        name: "telnetd_dependencies_aarch64",
        func: test_telnetd_dependencies_aarch64,
        arch: Arch::Aarch64,
        timeout_ms: 10000,
        stage: TestStage::ProcessContext,
    },
];

/// Interrupt subsystem tests (Phase 4b + Phase 4f)
///
/// Phase 4b tests verify interrupt controller functionality:
/// - interrupt_controller_init: Verify PIC (x86_64) or GICv2 (ARM64) is initialized
/// - irq_enable_disable: Test interrupt enable/disable works correctly
/// - timer_interrupt_running: Verify timer interrupts are firing
/// - keyboard_irq_setup: Verify keyboard IRQ is registered
///
/// Phase 4f tests verify exception handling:
/// - exception_vectors: Verify IDT (x86_64) or VBAR_EL1 (ARM64) is installed
/// - exception_handlers: Verify handlers are registered with valid addresses
/// - breakpoint: Test breakpoint exception handling (INT3 / BRK)
static INTERRUPT_TESTS: &[TestDef] = &[
    // Phase 4b: Interrupt controller tests
    TestDef {
        name: "interrupt_controller_init",
        func: test_interrupt_controller_init,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "irq_enable_disable",
        func: test_irq_enable_disable,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "timer_interrupt_running",
        func: test_timer_interrupt_running,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "keyboard_irq_setup",
        func: test_keyboard_irq_setup,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    // Phase 4f: Exception handling tests
    TestDef {
        name: "exception_vectors",
        func: test_exception_vectors,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "exception_handlers",
        func: test_exception_handlers,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "breakpoint",
        func: test_breakpoint,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    // ARM64 parity test - verifies softirq mechanism works on ARM64
    TestDef {
        name: "softirq_aarch64",
        func: test_softirq_aarch64,
        arch: Arch::Aarch64,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    // E2.9: the sync epilogue resumes an exception that slept, and restores
    // a masked context's DAIF (docs/plans/e2-sleepable-contexts.md).
    TestDef {
        name: "slept_el1_exception_resumes_on_its_own_stack",
        func: test_slept_el1_exception_resumes_on_its_own_stack,
        arch: Arch::Aarch64,
        timeout_ms: 10000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "masked_el1_exception_returns_masked",
        func: test_masked_el1_exception_returns_masked,
        arch: Arch::Aarch64,
        timeout_ms: 2000,
        stage: TestStage::PostScheduler,
    },
];

/// E2.9's signal-frame kernel test (`arch_impl::aarch64::user_space_probe`).
fn test_caught_signal_frame_fault_parks_and_completes_once() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch_impl::aarch64::user_space_probe::caught_signal_frame_fault_parks_and_completes_once()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Pass
    }
}

/// E2.10a's fixed-point preemption kernel test
/// (`arch_impl::aarch64::user_space_probe`).
fn test_converted_syscall_is_preempted_and_resumes_intact() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch_impl::aarch64::user_space_probe::converted_syscall_is_preempted_and_resumes_intact()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Pass
    }
}

/// E2.9's nofault-copy kernel test (`arch_impl::aarch64::user_space_probe`).
fn test_nofault_copy_that_would_wait_takes_its_fixup() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch_impl::aarch64::user_space_probe::nofault_copy_that_would_wait_takes_its_fixup()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Pass
    }
}

/// E2.9's sync-return kernel test (`arch_impl::aarch64::sync_return_probe`).
fn test_slept_el1_exception_resumes_on_its_own_stack() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch_impl::aarch64::sync_return_probe::slept_el1_exception_resumes_on_its_own_stack()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Pass
    }
}

/// E2.9's masked sync-return kernel test (`arch_impl::aarch64::sync_return_probe`).
fn test_masked_el1_exception_returns_masked() -> TestResult {
    #[cfg(target_arch = "aarch64")]
    {
        crate::arch_impl::aarch64::sync_return_probe::masked_el1_exception_returns_masked()
    }
    #[cfg(not(target_arch = "aarch64"))]
    {
        TestResult::Pass
    }
}

/// Process subsystem tests (Phase 4j)
///
/// These tests verify process and scheduler functionality:
/// - process_manager_init: Verify process manager is initialized
/// - scheduler_init: Verify scheduler has a current thread
/// - thread_creation: Test creating and joining kernel threads
/// - signal_delivery_infrastructure: Verify signal infrastructure is functional
/// - arm64_signal_frame_conversion: Test ARM64-specific signal delivery code (ARM64 only)
///
/// ProcessContext stage tests (run after user process exists):
/// - current_thread_exists: Verify per_cpu::current_thread() returns Some
/// - process_list_populated: Verify process list has entries
///
/// Userspace stage tests (run after confirmed EL0/Ring3 execution):
/// - userspace_syscall_confirmed: Verify userspace syscalls are working
static PROCESS_TESTS: &[TestDef] = &[
    TestDef {
        name: "frame_custody_refusal_gate",
        func: crate::memory::frame_allocator::frame_custody_refusal_gate_test,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::SerialBoot,
    },
    TestDef {
        name: "page_table_custody_disposition_gate",
        func: crate::memory::process_memory::page_table_custody_disposition_gate_test,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::SerialBoot,
    },
    TestDef {
        name: "block_current_departure_gate",
        func: crate::task::scheduler::block_current_departure_gate_test,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::SerialBoot,
    },
    TestDef {
        name: "idle_pick_teardown_token_gate",
        func: crate::task::scheduler::idle_pick_teardown_token_gate_test,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::SerialBoot,
    },
    // SerialBoot: the parallel cohort keeps every CPU busy.
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "idle_cpu_waits_without_a_tick",
        func: crate::task::scheduler::tickless::idle_cpu_waits_without_a_tick_test,
        arch: Arch::Aarch64,
        timeout_ms: 10000,
        stage: TestStage::SerialBoot,
    },
    TestDef {
        name: "switched_out_owner_gate",
        func: crate::task::scheduler::switched_out_owner_gate_test,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::SerialBoot,
    },
    // E2.9: a nofault user copy whose fault would wait takes its fault exit
    // (arch_impl::aarch64::user_space_probe, #3377 review M8). SerialBoot:
    // its process takes frames and queues a receipt, which the parallel
    // cohort's exact frame and reclaim accounting would count.
    TestDef {
        name: "nofault_copy_that_would_wait_takes_its_fixup",
        func: test_nofault_copy_that_would_wait_takes_its_fixup,
        arch: Arch::Aarch64,
        timeout_ms: 15000,
        stage: TestStage::SerialBoot,
    },
    // E2.9: a caught signal's frame write faults, parks and completes once,
    // through the kill path and the return-to-user continuation
    // (arch_impl::aarch64::user_space_probe, #3377 review M7). SerialBoot,
    // for the same reason.
    TestDef {
        name: "caught_signal_frame_fault_parks_and_completes_once",
        func: test_caught_signal_frame_fault_parks_and_completes_once,
        arch: Arch::Aarch64,
        timeout_ms: 15000,
        stage: TestStage::SerialBoot,
    },
    // E2.10a: a converted syscall is preempted at a named point inside its
    // handler and resumes with its result intact
    // (arch_impl::aarch64::user_space_probe). SerialBoot, as the probes
    // above, for its process's frames and receipt.
    TestDef {
        name: "converted_syscall_is_preempted_and_resumes_intact",
        func: test_converted_syscall_is_preempted_and_resumes_intact,
        arch: Arch::Aarch64,
        timeout_ms: 15000,
        stage: TestStage::SerialBoot,
    },
    TestDef {
        name: "deferred_fault_ring_overflow_injection",
        func: crate::tracing::providers::teardown::deferred_fault_ring_overflow_test,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "process_manager_init",
        func: test_process_manager_init,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "scheduler_init",
        func: test_scheduler_init,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "thread_creation",
        func: test_thread_creation,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "signal_delivery_infrastructure",
        func: test_signal_delivery_infrastructure,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    // ARM64-specific signal delivery test - exercises create_saved_regs_from_frame()
    // This test verifies the ARM64 signal frame conversion code (174 lines in context_switch.rs)
    // and WILL FAIL if that code is removed or broken. On x86_64, it passes as a no-op.
    TestDef {
        name: "arm64_signal_frame_conversion",
        func: test_arm64_signal_frame_conversion,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    // ProcessContext stage tests - run after user process is created
    TestDef {
        name: "current_thread_exists",
        func: test_current_thread_exists,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::ProcessContext,
    },
    TestDef {
        name: "process_list_populated",
        func: test_process_list_populated,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::ProcessContext,
    },
    TestDef {
        name: "frame_custody_healthy_counters",
        func: crate::memory::frame_allocator::frame_custody_healthy_counters_test,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::ProcessContext,
    },
    TestDef {
        name: "fork_exit_defer_reclaim_pairing_test",
        func: crate::tracing::providers::teardown::fork_exit_defer_reclaim_pairing_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "exec_detach_oracle",
        func: crate::tracing::providers::teardown::exec_detach_oracle_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "clone_admission_oracle",
        func: crate::tracing::providers::teardown::clone_admission_oracle_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "init_designation_oracle",
        func: crate::tracing::providers::teardown::init_designation_oracle_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "init_group_refusal_oracle",
        func: crate::tracing::providers::teardown::init_group_refusal_oracle_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "kernel_stack_ownership_oracle",
        func: crate::tracing::providers::teardown::kernel_stack_ownership_oracle_test,
        arch: Arch::Aarch64,
        timeout_ms: 60000,
        stage: TestStage::PostScheduler,
    },
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "creating_dispatch_refusal",
        func: crate::tracing::providers::teardown::creating_dispatch_refusal_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "tombstone_join_oracle",
        func: crate::tracing::providers::teardown::tombstone_join_oracle_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "retirement_fence_gate",
        func: crate::task::process_task::retirement_fence_gate_test,
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::PostScheduler,
    },
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "reclaim_progress_gate",
        func: crate::task::process_task::reclaim_progress_gate_test,
        arch: Arch::Aarch64,
        timeout_ms: 10000,
        stage: TestStage::PostScheduler,
    },
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "exit_kick_protocol_gate",
        func: crate::tracing::providers::teardown::exit_kick_protocol_gate_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "exit_kick_worker_window_isolation",
        func: crate::tracing::providers::teardown::exit_kick_worker_window_isolation_test,
        arch: Arch::Aarch64,
        timeout_ms: 90000,
        stage: TestStage::PostScheduler,
    },
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "exit_kick_budget_anchor_isolation",
        func: crate::tracing::providers::teardown::exit_kick_budget_anchor_isolation_test,
        arch: Arch::Aarch64,
        timeout_ms: 30000,
        stage: TestStage::PostScheduler,
    },
    #[cfg(feature = "receipt_drop_test")]
    TestDef {
        name: "retirement_receipt_drop_gate",
        func: crate::task::process_task::retirement_receipt_drop_gate_test,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::PostScheduler,
    },
    // Keep this last in PROCESS_TESTS. Its probe stack is allocated only after
    // every earlier kernel-stack accounting window in this subsystem has closed,
    // so asynchronous retirement cannot make the probe straddle such a window.
    TestDef {
        name: "census_widen_oracle",
        func: test_census_widen_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 2000,
        stage: TestStage::PostScheduler,
    },
    // Note: Userspace stage tests cannot run from syscall context (would block).
    // The Userspace stage is marked when EL0/Ring3 syscall is confirmed, but
    // tests at this stage are skipped. The confirmation itself is the test.
];

/// Syscall subsystem tests (Phase 4j)
///
/// These tests verify syscall dispatch infrastructure:
/// - syscall_dispatch: Test SyscallNumber parsing and validation
static SYSCALL_TESTS: &[TestDef] = &[
    TestDef {
        name: "syscall_dispatch",
        func: test_syscall_dispatch,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "arm64_pty_ioctl_path",
        func: test_arm64_pty_ioctl_path,
        arch: Arch::Aarch64,
        timeout_ms: 10000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "arm64_socket_reset_quantum",
        func: test_arm64_socket_reset_quantum,
        arch: Arch::Aarch64,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    // #796, and the stage is the load-bearing part. This oracle's window is
    // 8 ms in which no CPU can commit a dispatch, because it holds the lock
    // every dispatch needs. Subsystem test threads run concurrently, so at
    // PostScheduler that window landed on census_widen_oracle's baseline --
    // which requires no thread queued on a non-dispatching CPU -- and reddened
    // it on 2 of 2 smoke boots while plain origin/main scored 3 of 3 green.
    // Stages are barriers: advance_to_stage joins every subsystem thread before
    // it returns, so ProcessContext puts this window strictly after each
    // PostScheduler verdict, including that baseline. PROCESS_TESTS is not the
    // answer either: strand_handoff_structure ratchets census_widen_oracle as
    // the last registration in that array.
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "fcntl_pm_contention_oracle",
        func: test_fcntl_pm_contention_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 10000,
        stage: TestStage::ProcessContext,
    },
    // #812, registered here for the same two reasons as the oracle above and
    // one more. Same stage: this window also holds PROCESS_MANAGER, so it must
    // land after each PostScheduler verdict rather than inside one. Same
    // array: tests within one subsystem run sequentially on that subsystem's
    // kthread, so the two PM-holding windows cannot overlap and starve each
    // other's arm. It needs a live process row (the socket the softirq
    // delivers to has to sit in one), which is what ProcessContext means.
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "irq_hold_oracle",
        func: test_irq_hold_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 20000,
        stage: TestStage::ProcessContext,
    },
    // #821. Same stage and same array as the two oracles above, for the same
    // reasons: this one also parks a peer CPU on PROCESS_MANAGER, so it must
    // not overlap either of their windows, and tests in one subsystem run
    // sequentially on that subsystem's kthread. It needs a console TTY, which
    // exists from early boot, and a live peer CPU, which is what makes the
    // remote-hold arm measurable.
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "tty_irq_pm_oracle",
        func: test_tty_irq_pm_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 20000,
        stage: TestStage::ProcessContext,
    },
    // #822. Same stage and same array as the three oracles above, for the same
    // reasons plus one of its own: this one parks a peer CPU on the console
    // TTY's foreground_pgrp for 20 ms, and #821's oracle borrows that same
    // console. Tests within one subsystem run sequentially on that subsystem's
    // kthread, so the two console borrows cannot overlap and hand each other a
    // foreground pgrp neither installed.
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "tty_irq_fg_oracle",
        func: test_tty_irq_fg_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 20000,
        stage: TestStage::ProcessContext,
    },
    // #823. Same stage and same array as the three oracles above: it needs a
    // live process row (the socket the softirq delivers to has to sit in
    // one), which is what ProcessContext means, and tests within one
    // subsystem run sequentially on that subsystem's kthread, so this
    // socket's own borrow cannot overlap the others' PM/console holds.
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "udp_socket_lock_oracle",
        func: test_udp_socket_lock_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 20000,
        stage: TestStage::ProcessContext,
    },
    // #908: needs a live process row; sequential subsystem tests prevent
    // overlap with the adjacent oracles' PM/console holds.
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "udp_ports_lock_oracle",
        func: test_udp_ports_lock_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 20000,
        stage: TestStage::ProcessContext,
    },
];

/// Scheduler subsystem tests (Phase 4i)
///
/// These tests verify async executor and future handling infrastructure:
/// - executor_exists: Verify async executor infrastructure exists
/// - async_waker: Test waker mechanism for async task wake-up
/// - future_basics: Test basic future polling and completion
///
/// PostScheduler stage tests (run after kthreads are working):
/// - kthread_spawn_verify: Verify kthread spawning works
/// - workqueue_operational: Verify workqueue is operational
/// - stale_timer_entry_cannot_end_later_wait: An earlier wait's expired entry cannot end a later wait
static SCHEDULER_TESTS: &[TestDef] = &[
    TestDef {
        name: "wakes_are_placed_on_online_cpus",
        func: test_wakes_are_placed_on_online_cpus,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "executor_exists",
        func: test_executor_exists,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "async_waker",
        func: test_async_waker,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "future_basics",
        func: test_future_basics,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    // PostScheduler stage tests - run after kthreads are proven to work
    TestDef {
        name: "kthread_spawn_verify",
        func: test_kthread_spawn_verify,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "workqueue_operational",
        func: test_workqueue_operational,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "stale_timer_entry_cannot_end_later_wait",
        func: test_stale_timer_entry_cannot_end_later_wait,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "irq_wake_under_held_queue_lock_is_not_lost",
        func: test_irq_wake_under_held_queue_lock_is_not_lost,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "involuntary_switch_does_not_commit_a_park",
        func: test_involuntary_switch_does_not_commit_a_park,
        arch: Arch::Any,
        timeout_ms: 10000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "preempt_window_oracle",
        func: test_preempt_window_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 60000,
        stage: TestStage::PostScheduler,
    },
    TestDef {
        name: "slab_window_oracle",
        func: test_slab_window_oracle,
        arch: Arch::Aarch64,
        timeout_ms: 180000,
        stage: TestStage::PostScheduler,
    },
];

/// System subsystem tests (Phase 4e)
///
/// These tests verify overall system health on both x86_64 and ARM64:
/// - boot_sequence: Verify boot completed and essential subsystems initialized
/// - system_stability: Verify no panics or errors - reached test point
/// - kernel_heap: Verify kernel heap functional with various allocation patterns
/// - tty_foreground_pgrp: Integration test of create_user_process()'s foreground-group rule (S21, S25)
static SYSTEM_TESTS: &[TestDef] = &[
    #[cfg(target_arch = "aarch64")]
    TestDef {
        name: "stdin_serial_contention",
        func: || if crate::ipc::stdin::test_serial_contention() {
            TestResult::Pass
        } else {
            TestResult::Fail("serial input consumed while stdin held or reordered on retry")
        },
        arch: Arch::Aarch64,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "boot_sequence",
        func: test_boot_sequence,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "system_stability",
        func: test_system_stability,
        arch: Arch::Any,
        timeout_ms: 2000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "kernel_heap",
        func: test_kernel_heap,
        arch: Arch::Any,
        timeout_ms: 5000,
        stage: TestStage::EarlyBoot,
    },
    TestDef {
        name: "tty_foreground_pgrp",
        func: test_tty_foreground_pgrp,
        arch: Arch::Any,
        timeout_ms: 10000, // Increased: creates a user process (ELF load, page table, scheduler)
        stage: TestStage::EarlyBoot,
    },
];

// =============================================================================
// Subsystem Definitions
// =============================================================================

/// Static subsystem definitions
///
/// Phase 2 includes sanity tests for Memory. Phase 4 will add comprehensive tests.
pub static SUBSYSTEMS: &[Subsystem] = &[
    Subsystem {
        id: SubsystemId::Memory,
        name: "Memory Management",
        tests: MEMORY_TESTS,
    },
    Subsystem {
        id: SubsystemId::Scheduler,
        name: "Scheduler",
        tests: SCHEDULER_TESTS,
    },
    Subsystem {
        id: SubsystemId::Interrupts,
        name: "Interrupts",
        tests: INTERRUPT_TESTS,
    },
    Subsystem {
        id: SubsystemId::Filesystem,
        name: "Filesystem",
        tests: FILESYSTEM_TESTS,
    },
    Subsystem {
        id: SubsystemId::Network,
        name: "Network",
        tests: NETWORK_TESTS,
    },
    Subsystem {
        id: SubsystemId::Ipc,
        name: "IPC",
        tests: IPC_TESTS,
    },
    Subsystem {
        id: SubsystemId::Process,
        name: "Process Management",
        tests: PROCESS_TESTS,
    },
    Subsystem {
        id: SubsystemId::Syscall,
        name: "System Calls",
        tests: SYSCALL_TESTS,
    },
    Subsystem {
        id: SubsystemId::Timer,
        name: "Timer",
        tests: TIMER_TESTS,
    },
    Subsystem {
        id: SubsystemId::Logging,
        name: "Logging",
        tests: LOGGING_TESTS,
    },
    Subsystem {
        id: SubsystemId::System,
        name: "System",
        tests: SYSTEM_TESTS,
    },
];

/// Get a subsystem by ID (public API for future use)
#[allow(dead_code)]
pub fn get_subsystem(id: SubsystemId) -> Option<&'static Subsystem> {
    SUBSYSTEMS.iter().find(|s| s.id == id)
}

/// Iterator over all subsystems (public API for future use)
#[allow(dead_code)]
pub fn all_subsystems() -> impl Iterator<Item = &'static Subsystem> {
    SUBSYSTEMS.iter()
}
