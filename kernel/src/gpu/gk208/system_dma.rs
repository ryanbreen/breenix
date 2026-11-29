//! Owned coherent system pages. No page is exposed to an engine in M5.3.
use super::dma_policy;
use crate::memory::frame_allocator;
use alloc::vec::Vec;
use x86_64::structures::paging::PhysFrame;
static PLATFORM: spin::Once<(Option<u64>, u64)> = spin::Once::new();
static REMAPPING_REGISTERS: spin::Once<Result<Vec<usize>, &'static str>> = spin::Once::new();
pub fn set_platform(rsdp: Option<u64>, offset: u64) {
    PLATFORM.call_once(|| (rsdp, offset));
}
/// Observe firmware remapping state without changing it. Active translation is
/// refused: this driver has no platform IOVA mapping service yet.
pub fn translation_status() -> Result<Vec<u32>, &'static str> {
    let &(rsdp, offset) = PLATFORM.get().ok_or("DMA platform context unavailable")?;
    // DRHD bases are fixed platform data. Keep their UC mappings for the
    // platform lifetime rather than leaking a new mapping for each DMA page.
    // The status loop below samples GSTS independently of cached addresses.
    let registers = if let Some(registers) = REMAPPING_REGISTERS.get() {
        registers
    } else {
        let table = crate::arch_impl::x86_64::acpi::dma_remapping_table(rsdp, offset)?;
        let units = if table.is_empty() { Vec::new() } else { dma_policy::dmar_units(&table)? };
        let mut registers = Vec::new();
        registers.try_reserve_exact(units.len()).map_err(|_| "DRHD mapping metadata allocation")?;
        // Once mapping begins, keep the result. A mapping failure can follow
        // successful mappings of earlier units, which must not be duplicated.
        REMAPPING_REGISTERS.call_once(|| {
            for base in units {
                registers.push(crate::memory::map_mmio(base, 4096)?);
            }
            Ok(registers)
        })
    }.as_ref().map_err(|error| *error)?;
    let mut statuses = Vec::new();
    statuses.try_reserve_exact(registers.len()).map_err(|_| "DRHD status allocation")?;
    for &mapped in registers {
        // SAFETY: retained UC mapping of the DRHD page, GSTS at offset 1Ch.
        let status = unsafe { ((mapped + 0x1c) as *const u32).read_volatile() };
        if status == u32::MAX {
            return Err("unreadable VT-d global status");
        }
        statuses.push(status);
    }
    dma_policy::identity_page(4096, &statuses)?;
    Ok(statuses)
}
pub struct Pages {
    frames: Vec<PhysFrame>,
    owner: Option<crate::gpu::dma_owner::Allocation>,
}
impl Pages {
    #[track_caller]
    pub fn new(count: usize, statuses: &[u32]) -> Result<Self, &'static str> {
        if count == 0 || count > 256 {
            return Err("bounded DMA page request required");
        }
        dma_policy::identity_page(4096, statuses)?;
        let mut pages = Self { frames: Vec::new(), owner: None };
        pages
            .frames
            .try_reserve_exact(count)
            .map_err(|_| "DMA frame list allocation failed")?;
        for _ in 0..count {
            let frame = frame_allocator::allocate_frame().ok_or("no system DMA frame")?;
            let address = frame.start_address().as_u64();
            if let Err(e) = dma_policy::identity_page(address, statuses) {
                frame_allocator::deallocate_frame(frame);
                return Err(e);
            }
            pages.frames.push(frame);
            // SAFETY: the fresh WB direct-map frame belongs to this allocation.
            unsafe {
                core::ptr::write_bytes(pages.va(pages.frames.len() - 1) as *mut u8, 0, 4096);
            }
        }
        pages.owner = Some(crate::gpu::dma_owner::Allocation::new(count, "system-dma")
            .ok_or("native DMA owner table full")?);
        Ok(pages)
    }
    pub fn identify(&self, owner: &'static str, context: u32) {
        if let Some(tag) = &self.owner { tag.identify(owner, 0, context); }
    }
    pub fn address(&self, index: usize) -> u64 {
        self.frames[index].start_address().as_u64()
    }
    pub fn va(&self, index: usize) -> u64 {
        crate::memory::physical_memory_offset().as_u64() + self.address(index)
    }
    /// Write words across independently allocated coherent pages. The caller
    /// owns the command slot until its engine receipt; publication is separate.
    pub fn write(&self, offset: usize, words: &[u32]) -> Result<(), &'static str> {
        let bytes = words.len().checked_mul(4).ok_or("DMA write extent")?;
        if offset % 4 != 0 || offset.checked_add(bytes).is_none_or(|end| end > self.frames.len() * 4096) {
            return Err("DMA write extent");
        }
        let mut done = 0;
        while done < words.len() {
            let at = offset + done * 4;
            let count = ((4096 - at % 4096) / 4).min(words.len() - done);
            // SAFETY: this allocation owns each bounded WB frame; the caller
            // holds its unpublished/retired slot, and source storage is separate.
            unsafe {
                core::ptr::copy_nonoverlapping(words[done..].as_ptr(),
                    (self.va(at / 4096) + (at % 4096) as u64) as *mut u32, count);
            }
            done += count;
        }
        Ok(())
    }
    pub fn publish(&self) {
        for i in 0..self.frames.len() {
            crate::gpu_cache::clean(self.va(i), 4096);
        }
    }
    pub fn observe(&self) {
        for i in 0..self.frames.len() {
            crate::gpu_cache::invalidate(self.va(i), 4096);
        }
    }
}
impl crate::gpu_observation::Memory for Pages {
    fn invalidate(&self,offset:usize,length:usize) {
        assert!(offset.checked_add(length).is_some_and(|end|end<=self.frames.len()*4096));
        for i in offset/4096..(offset+length).div_ceil(4096) {
            crate::gpu_cache::invalidate(self.va(i),4096);
        }
    }
    fn copy(&self,offset:usize,out:&mut [u8]) {
        assert!(offset.checked_add(out.len()).is_some_and(|end|end<=self.frames.len()*4096));
        let mut done=0;
        while done<out.len() {
            let at=offset+done;let count=(4096-at%4096).min(out.len()-done);
            // SAFETY: this Pages owns the bounded frame and the observation
            // boundary invalidated the device-written span before this copy.
            unsafe {core::ptr::copy_nonoverlapping((self.va(at/4096)+at as u64%4096) as *const u8,out[done..].as_mut_ptr(),count);}
            done+=count;
        }
    }
}
impl Drop for Pages {
    fn drop(&mut self) {
        for f in self.frames.drain(..) {
            frame_allocator::deallocate_frame(f);
        }
    }
}
