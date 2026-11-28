//! Validate the advertised PCI windows before mapping and publishing ECAM.
use super::*;

pub fn init_qemu_pci() {
    let Ok(blob) = qemu_dtb() else {
        return;
    };
    let (ecam_base, ecam_size, mmio_base, mmio_size) = match fdt::pci_host(blob) {
        Ok(Some(host)) => (host.ecam.start, host.ecam.len(), host.mmio.start, host.mmio.len()),
        // Legacy layout only when a valid tree has no PCI host node.
        Ok(None) => (0x40_10000000, 0x10000000, 0x10000000, 0x2eff0000),
        Err(_) => return,
    };
    // ECAM covers at least the two buses scanned below. Bound the mapping to
    // one ECAM segment and the active output address width.
    // BAR accesses still use HHDM, whose QEMU Device block ends at 1 GiB.
    if ecam_base == 0 || ecam_base & 0xfff != 0 || ecam_size & 0xfff != 0
        || !(0x20_0000..=0x1000_0000).contains(&ecam_size)
        || ecam_base.checked_add(ecam_size).is_none_or(|end| end > active_boot_pa_limit())
        || mmio_base == 0 || mmio_size == 0
        || mmio_base.checked_add(mmio_size).is_none_or(|end| end > 0x4000_0000)
    {
        return;
    }
    let Some(ecam_virt) = map_qemu_ecam(ecam_base, ecam_size) else {
        return;
    };
    PCI_ECAM_VIRT.store(ecam_virt, Ordering::Relaxed);
    PCI_ECAM_BASE.store(ecam_base, Ordering::Relaxed);
    PCI_ECAM_SIZE.store(ecam_size, Ordering::Relaxed);
    PCI_MMIO_BASE.store(mmio_base, Ordering::Relaxed);
    PCI_MMIO_SIZE.store(mmio_size, Ordering::Relaxed);
    // Bus range 0-1 (QEMU virt only uses bus 0; limit to avoid slow ECAM scans)
    PCI_BUS_START.store(0, Ordering::Relaxed);
    PCI_BUS_END.store(1, Ordering::Relaxed);
}
