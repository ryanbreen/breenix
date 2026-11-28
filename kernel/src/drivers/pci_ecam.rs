//! ARM64 PCI configuration-space access through the mapped ECAM window.

pub(crate) fn address(bus: u8, device: u8, function: u8, offset: u8) -> u64 {
    crate::platform_config::pci_ecam_virt_base()
        + ((u64::from(bus) << 20) | (u64::from(device) << 15)
            | (u64::from(function) << 12) | u64::from(offset))
}

pub(crate) fn pci_read_config_dword(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    let ecam_base = crate::platform_config::pci_ecam_base();
    if ecam_base == 0 {
        return 0xFFFF_FFFF; // No PCI
    }

    let addr = address(bus, device, function, offset & 0xfc);

    let virt = addr as *const u32;
    unsafe { core::ptr::read_volatile(virt) }
}

pub(crate) fn pci_write_config_dword(bus: u8, device: u8, function: u8, offset: u8, value: u32) {
    let ecam_base = crate::platform_config::pci_ecam_base();
    if ecam_base == 0 {
        return; // No PCI
    }

    let addr = address(bus, device, function, offset & 0xfc);

    let virt = addr as *mut u32;
    unsafe { core::ptr::write_volatile(virt, value) }
}
