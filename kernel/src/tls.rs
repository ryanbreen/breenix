use alloc::vec::Vec;
use spin::Mutex;
/// Thread Local Storage (TLS) implementation for x86_64
///
/// On x86_64, TLS is typically implemented using segment registers:
/// - FS: Used for thread-local storage in user space
/// - GS: Used for per-CPU data in kernel space
///
/// For now, we'll implement a simple TLS system using the GS segment
/// since we're in kernel space and don't have proper threading yet.
use x86_64::VirtAddr;

/// Size of the TLS block for each thread
pub const TLS_SIZE: usize = 4096; // 4KB per thread

/// Thread Control Block (TCB) - stored at the base of TLS
#[repr(C)]
#[derive(Debug, Clone)]
pub struct ThreadControlBlock {
    /// Self-pointer (points to itself) - required by some TLS models
    pub self_ptr: *mut ThreadControlBlock,
    /// Thread ID
    pub thread_id: u64,
    /// Stack pointer for this thread
    pub stack_pointer: VirtAddr,
    /// Reserved space for future use
    pub reserved: [u64; 5],
}

impl ThreadControlBlock {
    pub fn new(thread_id: u64, stack_pointer: VirtAddr) -> Self {
        let tcb = Self {
            self_ptr: core::ptr::null_mut(),
            thread_id,
            stack_pointer,
            reserved: [0; 5],
        };
        // Self-pointer will be set when TCB is placed in memory
        tcb
    }
}

/// TLS management structure
pub struct TlsManager {
    /// Next available thread ID
    #[allow(dead_code)]
    next_thread_id: u64,
    /// Allocated TLS blocks
    tls_blocks: Vec<VirtAddr>,
}

static TLS_MANAGER: Mutex<Option<TlsManager>> = Mutex::new(None);

/// Initialize the TLS system
pub fn init() {
    log::info!("Initializing Thread Local Storage (TLS) system...");

    let manager = TlsManager {
        next_thread_id: 1, // Thread ID 0 is reserved for the kernel
        tls_blocks: Vec::new(),
    };

    *TLS_MANAGER.lock() = Some(manager);

    // Set up initial TLS for the kernel thread
    if let Err(e) = setup_kernel_tls() {
        log::error!("Failed to set up kernel TLS: {:?}", e);
    } else {
        log::info!("TLS system initialized successfully");
    }
}

/// Set up TLS for the boot kernel thread
fn setup_kernel_tls() -> Result<(), &'static str> {
    // Allocate TLS block for kernel (doesn't acquire TLS_MANAGER lock)
    let tls_block = allocate_tls_block()?;

    // Register the TLS block with the manager
    // NOTE: TLS_MANAGER was just initialized and we're single-threaded here,
    // so this lock acquisition is safe (no interrupts enabled yet).
    // Boot, before PID 1 runs: a refusal stops the boot (plan 7.4).
    if let Some(ref mut manager) = *TLS_MANAGER.lock() {
        manager.tls_blocks.try_reserve(1).expect("boot: kernel TLS entry");
        crate::task::fallible::push_reserved(&mut manager.tls_blocks, tls_block);
    }

    // Create TCB for kernel thread
    let tcb = ThreadControlBlock::new(0, VirtAddr::new(0));

    // Write TCB to the beginning of TLS block
    unsafe {
        let tcb_ptr = tls_block.as_mut_ptr::<ThreadControlBlock>();
        tcb_ptr.write(tcb);
        (*tcb_ptr).self_ptr = tcb_ptr;
    }

    // CRITICAL: For kernel TLS we still use GS, but this will be replaced by per-CPU setup
    // This is temporary - per-CPU init will overwrite this with per-CPU data
    set_fs_base(tls_block)?;

    log::info!("Kernel TLS block allocated at {:#x}", tls_block);

    Ok(())
}

/// Allocate a new TLS block (just the memory, caller handles registration)
///
/// NOTE: This function does NOT lock TLS_MANAGER or register the block.
/// The caller must handle registration if needed (e.g., via register_thread_tls
/// or by holding the TLS_MANAGER lock and pushing to tls_blocks directly).
fn allocate_tls_block() -> Result<VirtAddr, &'static str> {
    use crate::memory::frame_allocator::allocate_frame;
    use crate::memory::layout::KERNEL_TLS_REGION_BASE;
    use crate::memory::paging;
    use x86_64::structures::paging::{Mapper, Page, PageTableFlags, Size4KiB};

    // Allocate a frame for TLS
    let frame = allocate_frame().ok_or("Failed to allocate frame for TLS")?;

    // Find a virtual address for TLS (use dedicated TLS region)
    // TLS blocks start at KERNEL_TLS_REGION_BASE (0xffffc90040000000)
    static mut NEXT_TLS_ADDR: u64 = KERNEL_TLS_REGION_BASE;

    let virt_addr = unsafe {
        let addr = VirtAddr::new(NEXT_TLS_ADDR);
        NEXT_TLS_ADDR += TLS_SIZE as u64;
        addr
    };

    // Map the frame to the virtual address
    let page = Page::<Size4KiB>::containing_address(virt_addr);
    let flags = PageTableFlags::PRESENT | PageTableFlags::WRITABLE | PageTableFlags::NO_EXECUTE;

    unsafe {
        let mut mapper = paging::get_mapper();
        let mut frame_allocator = crate::memory::frame_allocator::GlobalFrameAllocator;

        mapper
            .map_to(page, frame, flags, &mut frame_allocator)
            .map_err(|_| "Failed to map TLS page")?
            .flush();
    }

    // NOTE: We no longer lock TLS_MANAGER here to avoid recursive locking.
    // The caller (allocate_thread_tls_with_stack) already holds the lock
    // and will push to tls_blocks directly.

    Ok(virt_addr)
}

/// Set the FS base register to point to a TLS block
/// CRITICAL: We use FS for user TLS to avoid conflicts with GS-based per-CPU data
fn set_fs_base(base: VirtAddr) -> Result<(), &'static str> {
    use x86_64::registers::model_specific::FsBase;

    // On x86_64, we set the FS base using MSRs for user TLS
    // GS remains dedicated to per-CPU kernel data
    FsBase::write(base);

    log::trace!("Set FS base to {:#x}", base);

    Ok(())
}

/// Setup SWAPGS support by configuring KERNEL_GS_BASE MSR
/// CRITICAL: Now that user TLS uses FS, GS always points to per-CPU data
/// SWAPGS is no longer needed for TLS switching but may be needed for other purposes
pub fn setup_swapgs_support() -> Result<(), &'static str> {
    use x86_64::registers::model_specific::{GsBase, KernelGsBase};

    // Read current GS base (should be per-CPU data)
    let kernel_gs = GsBase::read();

    // Set KERNEL_GS_BASE to the same value
    // This maintains the contract that GS always points to per-CPU data
    KernelGsBase::write(kernel_gs);

    log::info!(
        "SWAPGS support configured: GS always per-CPU = {:#x}, user TLS uses FS",
        kernel_gs
    );

    Ok(())
}

/// Allocate TLS for a new thread
#[allow(dead_code)]
pub fn allocate_thread_tls() -> Result<u64, &'static str> {
    // Use a dummy stack pointer for now, will be updated when thread starts
    allocate_thread_tls_with_stack(VirtAddr::new(0))
}

/// Allocate TLS for a new thread with a specific stack pointer
#[allow(dead_code)]
pub fn allocate_thread_tls_with_stack(stack_pointer: VirtAddr) -> Result<u64, &'static str> {
    // Disable interrupts to prevent deadlock with timer interrupt handler
    // that might access scheduler/TLS during our allocation
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut manager_lock = TLS_MANAGER.lock();
        let manager = manager_lock.as_mut().ok_or("TLS manager not initialized")?;

        // Room for the entry before the block, so a refusal leaks no block.
        manager.tls_blocks.try_reserve(1).map_err(|_| "TLS registration allocation failed")?;
        // Allocate TLS block (doesn't lock TLS_MANAGER - we already hold it)
        let tls_block = allocate_tls_block()?;

        // Register the TLS block with the manager
        crate::task::fallible::push_reserved(&mut manager.tls_blocks, tls_block);

        // Get thread ID
        let thread_id = manager.next_thread_id;
        manager.next_thread_id += 1;

        // Create and write TCB
        let tcb = ThreadControlBlock::new(thread_id, stack_pointer);
        unsafe {
            let tcb_ptr = tls_block.as_mut_ptr::<ThreadControlBlock>();
            tcb_ptr.write(tcb);
            (*tcb_ptr).self_ptr = tcb_ptr;
        }

        log::info!("Allocated TLS for thread {} at {:#x}", thread_id, tls_block);

        Ok(thread_id)
    })
}

/// Make room for thread `thread_id`'s registration, so that
/// `register_thread_tls` for it does not allocate: fork reserves before it
/// publishes the child and registers after (E1-13). No logging, so it may be
/// called under PROCESS_MANAGER.
pub fn reserve_thread_tls(thread_id: u64) -> Result<(), &'static str> {
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut manager_lock = TLS_MANAGER.lock();
        let manager = manager_lock.as_mut().ok_or("TLS manager not initialized")?;
        let needed = (thread_id as usize + 1).saturating_sub(manager.tls_blocks.len());
        manager
            .tls_blocks
            .try_reserve(needed)
            .map_err(|_| "TLS registration allocation failed")
    })
}

/// Register a thread with a specific TLS block. Refused, with the thread
/// unregistered, when the table cannot grow to hold `thread_id`; after
/// `reserve_thread_tls(thread_id)` it does not allocate.
pub fn register_thread_tls(thread_id: u64, tls_block: VirtAddr) -> Result<(), &'static str> {
    // Disable interrupts to prevent deadlock with context switch TLS access
    x86_64::instructions::interrupts::without_interrupts(|| {
        let mut manager_lock = TLS_MANAGER.lock();
        let manager = manager_lock.as_mut().ok_or("TLS manager not initialized")?;

        // Ensure the tls_blocks vector is large enough
        let needed = (thread_id as usize + 1).saturating_sub(manager.tls_blocks.len());
        manager
            .tls_blocks
            .try_reserve(needed)
            .map_err(|_| "TLS registration allocation failed")?;
        while manager.tls_blocks.len() <= thread_id as usize {
            // Add placeholder entries, into the room reserved above.
            crate::task::fallible::push_reserved(&mut manager.tls_blocks, VirtAddr::new(0));
        }

        // Set the TLS block for this thread
        manager.tls_blocks[thread_id as usize] = tls_block;

        log::debug!(
            "Registered thread {} with TLS block {:#x}",
            thread_id,
            tls_block
        );
        Ok(())
    })
}

/// ARCH_SET_FS updates both the live MSR and the state restored on dispatch.
/// Syscall entry pins the current thread while this lock-free update runs.
pub fn set_user_fs_base(base: u64) -> crate::syscall::SyscallResult {
    use crate::syscall::{errno, SyscallResult};
    if base >= crate::memory::layout::USER_STACK_REGION_END {
        return SyscallResult::Err(errno::EPERM as u64);
    }
    let Some(thread) = crate::per_cpu::current_thread() else {
        return SyscallResult::Err(errno::ESRCH as u64);
    };
    thread.context.user_fs_base = base;
    thread.context.user_fs_base_set = true;
    x86_64::registers::model_specific::FsBase::write(VirtAddr::new(base));
    SyscallResult::Ok(0)
}

/// Exec discards the old image's FS base. Clear the current thread's
/// ARCH_SET_FS state and install the base its next dispatch would restore,
/// because exec returns to the new image without a context switch.
pub fn install_exec_fs_base(thread_id: u64) {
    if let Some(thread) = crate::per_cpu::current_thread() {
        if thread.id == thread_id {
            thread.context.user_fs_base = 0;
            thread.context.user_fs_base_set = false;
        }
    }
    if switch_tls(thread_id).is_err() {
        x86_64::registers::model_specific::FsBase::write(VirtAddr::new(0));
    }
}

/// Switch to a different thread's TLS
/// CRITICAL: Now uses FS base for user TLS, leaving GS for per-CPU data
#[allow(dead_code)]
pub fn switch_tls(thread_id: u64) -> Result<(), &'static str> {
    // 0 is the no-thread sentinel: nothing to switch to, and kernel threads use
    // per-CPU GS rather than user TLS anyway.
    if thread_id == 0 {
        // For kernel threads, clear FS base (no user TLS needed)
        // GS remains pointing to per-CPU data
        set_fs_base(VirtAddr::new(0))?;
        return Ok(());
    }

    // The dispatcher has already installed this thread in per-CPU state.
    // An arch_prctl base belongs to the user runtime, not the TLS block cache.
    if let Some(thread) = crate::per_cpu::current_thread() {
        if thread.id == thread_id {
            if thread.context.user_fs_base_set {
                x86_64::registers::model_specific::FsBase::write(VirtAddr::new(
                    thread.context.user_fs_base,
                ));
                return Ok(());
            }
        }
    }

    // Disable interrupts to prevent deadlock. This function may be called from
    // both normal context and interrupt context (during context switch).
    // without_interrupts is safe in both cases - it saves/restores the IF flag.
    x86_64::instructions::interrupts::without_interrupts(|| {
        let manager_lock = TLS_MANAGER.lock();
        let manager = manager_lock.as_ref().ok_or("TLS manager not initialized")?;

        // Check if thread is registered
        if thread_id >= manager.tls_blocks.len() as u64 {
            return Err("Invalid thread ID");
        }

        let tls_block = manager.tls_blocks[thread_id as usize];
        if tls_block.is_null() {
            return Err("Thread has no TLS block allocated");
        }

        // CRITICAL: Use FS for user TLS, preserving GS for per-CPU kernel data
        set_fs_base(tls_block)?;

        Ok(())
    })
}

/// Get the current thread's TCB
/// CRITICAL: Now reads from FS base since user TLS moved to FS
#[allow(dead_code)]
pub fn current_tcb() -> Option<&'static ThreadControlBlock> {
    use x86_64::registers::model_specific::FsBase;

    unsafe {
        let fs_base = FsBase::read();
        if fs_base.as_u64() == 0 {
            return None;
        }

        let tcb_ptr = fs_base.as_ptr::<ThreadControlBlock>();
        Some(&*tcb_ptr)
    }
}

/// Get the current thread ID
#[allow(dead_code)]
pub fn current_thread_id() -> u64 {
    current_tcb().map(|tcb| tcb.thread_id).unwrap_or(0)
}

/// Read a u64 value from TLS at the given offset
/// CRITICAL: Now uses FS segment since user TLS moved to FS
/// Safety: The offset must be valid within the TLS block
#[allow(dead_code)]
pub unsafe fn read_tls_u64(offset: usize) -> u64 {
    use core::arch::asm;

    let value: u64;

    asm!(
        "mov {}, fs:[{}]",
        out(reg) value,
        in(reg) offset,
        options(nostack, preserves_flags)
    );

    value
}

/// Read a u32 value from TLS at the given offset
/// CRITICAL: Now uses FS segment since user TLS moved to FS
/// Safety: The offset must be valid within the TLS block
#[allow(dead_code)]
pub unsafe fn read_tls_u32(offset: usize) -> u32 {
    use core::arch::asm;

    let value: u32;

    asm!(
        "mov {:e}, fs:[{}]",
        out(reg) value,
        in(reg) offset,
        options(nostack, preserves_flags)
    );

    value
}

/// Write a u64 value to TLS at the given offset
/// CRITICAL: Now uses FS segment since user TLS moved to FS
/// Safety: The offset must be valid within the TLS block
#[allow(dead_code)]
pub unsafe fn write_tls_u64(offset: usize, value: u64) {
    use core::arch::asm;

    asm!(
        "mov fs:[{}], {}",
        in(reg) offset,
        in(reg) value,
        options(nostack, preserves_flags)
    );
}

/// Write a u32 value to TLS at the given offset
/// CRITICAL: Now uses FS segment since user TLS moved to FS
/// Safety: The offset must be valid within the TLS block
#[allow(dead_code)]
pub unsafe fn write_tls_u32(offset: usize, value: u32) {
    use core::arch::asm;

    asm!(
        "mov fs:[{}], {:e}",
        in(reg) offset,
        in(reg) value,
        options(nostack, preserves_flags)
    );
}

/// Get the TLS block address for a specific thread
#[allow(dead_code)]
pub fn get_thread_tls_block(thread_id: u64) -> Option<VirtAddr> {
    // Disable interrupts to prevent deadlock with timer interrupt
    // that might call switch_tls during context switch
    x86_64::instructions::interrupts::without_interrupts(|| {
        let manager_lock = TLS_MANAGER.lock();
        let manager = manager_lock.as_ref()?;

        // Check if thread_id is valid
        if thread_id >= manager.tls_blocks.len() as u64 {
            return None;
        }

        Some(manager.tls_blocks[thread_id as usize])
    })
}

/// Get the current thread's TLS base address
/// CRITICAL: Now reads from FS base since user TLS moved to FS
#[allow(dead_code)]
pub fn current_tls_base() -> u64 {
    use x86_64::registers::model_specific::FsBase;

    FsBase::read().as_u64()
}

/// Test TLS functionality
#[cfg(feature = "testing")]
#[allow(dead_code)]
pub fn test_tls() {
    log::info!("Testing TLS functionality...");

    // Test 1: Read current thread ID
    let thread_id = current_thread_id();
    log::info!("Current thread ID: {}", thread_id);
    assert_eq!(thread_id, 0, "Kernel thread should have ID 0");

    // Test 2: Read TCB
    if let Some(tcb) = current_tcb() {
        log::info!("TCB self-pointer: {:p}", tcb.self_ptr);
        log::info!("TCB thread ID: {}", tcb.thread_id);
        assert_eq!(tcb.thread_id, 0, "TCB should have thread ID 0");
    } else {
        panic!("Failed to get current TCB");
    }

    // Test 3: Direct TLS read/write
    unsafe {
        // Write a test value to TLS (after TCB)
        let test_offset = core::mem::size_of::<ThreadControlBlock>();
        write_tls_u32(test_offset, 0xDEADBEEF_u32);

        // Read it back
        let value: u32 = read_tls_u32(test_offset);
        assert_eq!(value, 0xDEADBEEF, "TLS read/write failed");
        log::info!("TLS read/write test passed: {:#x}", value);
    }

    log::info!("All TLS tests passed!");
}
