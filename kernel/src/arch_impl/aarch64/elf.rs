//! ARM64 ELF64 loader for userspace programs.

#[path = "../../elf_headers.rs"]
mod elf_headers;
use elf_headers::{read_header, read_program_header, segment_bytes};
pub use elf_headers::{Elf64Header, Elf64ProgramHeader};

/// ELF magic number
pub const ELF_MAGIC: [u8; 4] = [0x7f, b'E', b'L', b'F'];

/// ELF class (64-bit)
pub const ELFCLASS64: u8 = 2;

/// ELF data encoding (little-endian)
pub const ELFDATA2LSB: u8 = 1;

/// ARM64 machine type (EM_AARCH64)
pub const EM_AARCH64: u16 = 0xB7;

/// Program header types
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SegmentType {
    Null = 0,
    Load = 1,
    Dynamic = 2,
    Interp = 3,
    Note = 4,
    Shlib = 5,
    Phdr = 6,
    Tls = 7,
}

/// ELF segment flags
pub mod flags {
    pub const PF_X: u32 = 1; // Executable
    pub const PF_W: u32 = 2; // Writable
    pub const PF_R: u32 = 4; // Readable
}

/// Result of loading an ELF binary
#[derive(Debug)]
pub struct LoadedElf {
    /// Entry point address
    pub entry_point: u64,
    /// End of loaded segments (page-aligned, start of heap)
    pub segments_end: u64,
    pub image_size: u64,
    pub segments: alloc::sync::Arc<alloc::vec::Vec<crate::memory::address_space::Segment>>,
    pub data_size: u64,
    /// Lowest loaded address
    pub load_base: u64,
    /// Virtual address of program headers in their mapped PT_LOAD segment, 0
    /// when none holds them (`exec_elf::HeaderTable`)
    pub phdr_vaddr: u64,
    /// Number of program headers
    pub phnum: u16,
    /// Size of each program header entry
    pub phentsize: u16,
}

/// Validate an ELF header for ARM64
fn validate_elf_header(data: &[u8]) -> Result<Elf64Header, &'static str> {
    let header = read_header(data).ok_or("ELF file too small")?;

    // Check magic
    if header.magic != ELF_MAGIC {
        return Err("Invalid ELF magic");
    }

    // Check 64-bit
    if header.class != ELFCLASS64 {
        return Err("Not a 64-bit ELF");
    }

    // Check little-endian
    if header.data != ELFDATA2LSB {
        return Err("Not little-endian ELF");
    }

    // Check executable type
    if header.elf_type != 2 {
        return Err("Not an executable ELF");
    }

    // Check ARM64 machine type
    if header.machine != EM_AARCH64 {
        return Err("Not an ARM64 ELF");
    }

    if header.entry >= crate::memory::layout::USER_STACK_REGION_END {
        return Err("ELF address outside userspace");
    }

    Ok(header)
}

// =============================================================================
// ELF loading into ProcessPageTable (for process isolation)
// =============================================================================

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::{Page, PageTableFlags, PhysAddr, PhysFrame, Size4KiB, VirtAddr};

/// Load ELF into a specific page table (for process isolation)
///
/// This function loads an ARM64 ELF binary into a process's page table.
/// The kernel never switches to the process page table during loading.
///
/// # Arguments
/// * `data` - The raw ELF file data
/// * `page_table` - Mutable reference to the process's page table
///
/// # Returns
/// * `Ok(LoadedElf)` - Information about the loaded program
/// * `Err(&'static str)` - Error description if loading failed
pub fn load_elf_into_page_table(
    data: &[u8],
    page_table: &mut crate::memory::process_memory::ProcessPageTable,
) -> Result<LoadedElf, &'static str> {
    // Validate ELF header
    let header = validate_elf_header(data)?;

    log::debug!(
        "[elf-arm64] Loading ELF into process page table: entry={:#x}, {} program headers",
        header.entry,
        header.phnum
    );

    let mut image_size = 0u64;
    let mut segments = alloc::vec::Vec::new();
    let mut data_size = 0u64;
    let mut max_segment_end: u64 = 0;
    let mut min_load_addr: u64 = u64::MAX;
    let mut header_table = crate::exec_elf::HeaderTable::new(header.phoff, header.phnum)
        .ok_or("Program header overflow")?;

    for i in 0..header.phnum as usize {
        let ph = read_program_header(data, &header, i)?;

        // This loader maps absolute p_vaddr addresses (load bias zero).
        header_table.note(ph.p_type, ph.p_offset, ph.p_vaddr, ph.p_filesz);

        if ph.p_type == SegmentType::Load as u32 {
            let bytes = (ph.p_vaddr & 4095)
                .checked_add(ph.p_memsz)
                .and_then(|n| n.checked_add(4095))
                .ok_or("Segment size overflow")?
                & !4095;
            segments.try_reserve(1).map_err(|_| "segment allocation")?;
            segments.push(crate::memory::address_space::Segment {
                start: ph.p_vaddr & !4095,
                bytes,
                flags: ph.p_flags,
                offset: ph.p_offset & !4095,
            });
            image_size = image_size.checked_add(bytes).ok_or("Image size overflow")?;
            if ph.p_flags & 2 != 0 {
                data_size = data_size.checked_add(bytes).ok_or("Data size overflow")?;
            }
            load_segment_into_page_table(data, &ph, page_table)?;

            // Track address range
            if ph.p_vaddr < min_load_addr {
                min_load_addr = ph.p_vaddr;
            }
            let segment_end = ph.p_vaddr + ph.p_memsz;
            if segment_end > max_segment_end {
                max_segment_end = segment_end;
            }
        }
    }

    // Page-align the heap start (4KB alignment)
    let heap_start = (max_segment_end + 0xfff) & !0xfff;

    finish_image_load();

    let load_base = if min_load_addr == u64::MAX {
        0
    } else {
        min_load_addr
    };
    let phdr_vaddr = header_table.address(crate::memory::layout::USER_STACK_REGION_END).unwrap_or(0);

    log::debug!(
        "[elf-arm64] Loaded: base={:#x}, end={:#x}, entry={:#x}",
        load_base,
        heap_start,
        header.entry
    );

    Ok(LoadedElf {
        entry_point: header.entry,
        segments_end: heap_start,
        image_size,
        segments: alloc::sync::Arc::try_new(segments).map_err(|_| "segment allocation")?,
        data_size,
        load_base,
        phdr_vaddr,
        phnum: header.phnum,
        phentsize: header.phentsize,
    })
}

/// Load a single ELF segment into a process page table.
///
/// This function:
/// 1. Calculates the page range needed for the segment
/// 2. Allocates physical frames for each page
/// 3. Maps pages into the process page table with appropriate permissions
/// 4. Copies segment data using physical memory access (kernel stays in its own address space)
/// 5. Zeros the BSS region (memsz - filesz)
fn load_segment_into_page_table(
    data: &[u8],
    ph: &Elf64ProgramHeader,
    page_table: &mut crate::memory::process_memory::ProcessPageTable,
) -> Result<(), &'static str> {
    let file = segment_bytes(data, ph)?;
    let file_size = file.len();
    let mem_size = ph.p_memsz as usize;
    let vaddr = VirtAddr::new(ph.p_vaddr);

    if ph.p_vaddr.checked_add(ph.p_memsz).is_none_or(|end| end > crate::memory::layout::USER_STACK_REGION_END) {
        return Err("ELF address outside userspace");
    }
    // An empty segment maps nothing; its last byte would be vaddr - 1.
    if mem_size == 0 {
        return Ok(());
    }

    log::trace!(
        "[elf-arm64] Loading segment: vaddr={:#x}, filesz={:#x}, memsz={:#x}, flags={:#x}",
        vaddr.as_u64(),
        file_size,
        mem_size,
        ph.p_flags
    );

    // Calculate page range
    let start_page = Page::<Size4KiB>::containing_address(vaddr);
    let end_addr = VirtAddr::new(vaddr.as_u64() + mem_size as u64 - 1);
    let end_page = Page::<Size4KiB>::containing_address(end_addr);

    for page in Page::range_inclusive(start_page, end_page) {
        let page_vaddr = page.start_address();
        let phys_ptr = map_image_page(page_table, page_vaddr.as_u64(), ph.p_flags)
            .map_err(|_| "Failed to map page in process page table")?;

        // Calculate offset within the page where data should go.
        // For the first page of a non-page-aligned segment (p_vaddr not aligned),
        // data starts partway into the page.
        let page_offset = if vaddr.as_u64() > page_vaddr.as_u64() {
            (vaddr.as_u64() - page_vaddr.as_u64()) as usize
        } else {
            0usize
        };

        // Calculate which part of the file data maps to this page
        let page_file_offset = if page_vaddr.as_u64() >= vaddr.as_u64() {
            page_vaddr.as_u64() - vaddr.as_u64()
        } else {
            0
        };

        // Limit copy to the remaining space in this page to prevent buffer overflow.
        // Without this, non-page-aligned segments (e.g., a data segment at 0x4005ff78)
        // would write past the end of the physical frame, corrupting adjacent memory.
        let bytes_available_in_page = (4096 - page_offset) as u64;
        let copy_start_in_file = page_file_offset;
        let copy_end_in_file =
            core::cmp::min(page_file_offset + bytes_available_in_page, file_size as u64);

        if copy_start_in_file < file_size as u64 && copy_end_in_file > copy_start_in_file {
            let bytes = &file[copy_start_in_file as usize..copy_end_in_file as usize];

            // SAFETY: `map_image_page` gave the direct-map address of a whole page
            // that this unpublished table owns, and `bytes` ends within it.
            unsafe {
                let dst = phys_ptr.add(page_offset);
                core::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
                sync_image_range(dst, bytes.len());
            }
        }
    }

    let page_count = {
        let mut count = 0u64;
        for _ in Page::range_inclusive(start_page, end_page) {
            count += 1;
        }
        count
    };

    log::trace!(
        "[elf-arm64] Successfully loaded segment with {} pages",
        page_count
    );

    Ok(())
}


pub(crate) fn map_image_page(
    table: &mut crate::memory::process_memory::ProcessPageTable,
    address: u64,
    segment_flags: u32,
) -> Result<*mut u8, i32> {
    use crate::syscall::errno::{ENOEXEC, ENOMEM};
    let page = Page::<Size4KiB>::containing_address(VirtAddr::new(address));
    let mut flags = PageTableFlags::PRESENT | PageTableFlags::USER_ACCESSIBLE;
    if segment_flags & flags::PF_W != 0 {
        flags |= PageTableFlags::WRITABLE;
    }
    if segment_flags & flags::PF_X == 0 {
        flags |= PageTableFlags::NO_EXECUTE;
    }
    let (frame, fresh) = if let Some(phys) = table.translate_page(page.start_address()) {
        if !table.owns_image_page(address) {
            return Err(ENOEXEC);
        }
        (PhysFrame::containing_address(PhysAddr::new(phys.as_u64())), false)
    } else {
        let new_frame = crate::memory::frame_allocator::allocate_frame().ok_or(ENOMEM)?;
        if table.map_page(page, new_frame, flags).is_err() {
            let _ = crate::memory::frame_allocator::deallocate_leaf_frame(new_frame);
            return Err(ENOMEM);
        }
        (new_frame, true)
    };
    let ptr = (crate::memory::physical_memory_offset().as_u64()
        + frame.start_address().as_u64()) as *mut u8;
    if fresh {
        // SAFETY: the new unpublished page owns this full frame.
        unsafe { core::ptr::write_bytes(ptr, 0, 4096); }
        sync_image_range(ptr, 4096);
    }
    Ok(ptr)
}

// HHDM writes must reach the point of unification before user instruction fetch.
pub(crate) fn sync_image_range(ptr: *mut u8, len: usize) {
    let mut address = ptr as usize & !63;
    let end = ptr as usize + len;
    // SAFETY: the caller supplies a range in the kernel's direct map.
    unsafe {
        while address < end {
            core::arch::asm!("dc cvau, {}", in(reg) address, options(nostack));
            address += 64;
        }
        core::arch::asm!("dsb ish", options(nostack, preserves_flags));
    }
}

pub(crate) fn finish_image_load() {
    // The segments are loaded: invalidate the instruction cache.
    // Data was written through HHDM (TTBR1) but will be fetched through TTBR0
    // (user VA). A whole-cache invalidate is required because per-line ic ivau
    // with HHDM addresses doesn't reliably invalidate user VA cache sets on
    // Apple Silicon where the VIPT i-cache index extends beyond the page offset.
    // A filesystem image blocks on reads between its copies and this call, so
    // the loader may resume on another CPU: invalidate the Inner Shareable
    // domain's I-caches, as kernel/src/arch_impl/aarch64/cache.rs sync_user_page does.
    unsafe {
        core::arch::asm!(
            "dsb ish",    // Ensure the data cache cleans are visible
            "ic ialluis", // Invalidate instruction caches, Inner Shareable, to PoU
            "dsb ish",  // Ensure i-cache invalidation completes
            "isb",      // Synchronize instruction stream
            options(nostack, preserves_flags)
        );
    }
}
