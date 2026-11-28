//! Where an AHCI port's DMA memory goes (its command list, received-FIS
//! area, command tables and sector buffers), with no kernel dependencies, so
//! `tools/kmem-host-tests` drives it over the zoned frame allocator.
//!
//! AHCI 1.3.1, 3.1.1: CAP.S64A (bit 31) says the HBA can address 64 bits.
//! Without it, each address the port is given (PxCLB, PxFB, the command
//! tables' and PRDs' bases) must be below 4 GiB.

/// CAP.S64A: the HBA supports 64-bit addressing.
pub const CAP_S64A: u32 = 1 << 31;

/// The first physical address of `bytes` of DMA memory for a port on an HBA
/// whose capabilities are `cap`; an empty result leaves the port unattached.
/// `alloc(frames, below_4g)` takes a physically contiguous run and gives its
/// first physical address; `give_back(phys, frames)` returns one. Without
/// S64A the run is asked for below 4 GiB, and the address is checked again.
pub fn place(
    cap: u32,
    bytes: u64,
    alloc: impl FnOnce(usize, bool) -> Option<u64>,
    give_back: impl FnOnce(u64, usize),
) -> Option<u64> {
    let frames = bytes.div_ceil(4096) as usize;
    let phys = alloc(frames, cap & CAP_S64A == 0)?;
    if cap & CAP_S64A == 0 && phys + bytes > 1 << 32 {
        give_back(phys, frames);
        return None;
    }
    Some(phys)
}
