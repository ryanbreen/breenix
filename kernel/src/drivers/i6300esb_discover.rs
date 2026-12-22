//! Locate the watchdog's PCI function and its mapped registers.
use super::*;

/// Call after PCI enumeration and BAR assignment. The first healthy feeder
/// round arms the timer.
pub fn discover() -> Result<Watchdog<MmioBus>, &'static str> {
    if !crate::platform_config::is_qemu() || crate::platform_config::pci_ecam_base() == 0 {
        return Err("i6300esb requires QEMU PCI");
    }
    let device = pci::find_device(0x8086, 0x25ab).ok_or("i6300esb absent")?;
    let bar = &device.bars[0];
    if bar.is_io || bar.address == 0 || bar.size < 0x10 {
        return Err("i6300esb BAR0 not assigned");
    }
    device.enable_memory_space();
    // BAR0 uses the low Device window in the HHDM.
    const HHDM: u64 = 0xffff_0000_0000_0000;
    let config = pci::ecam_address(device.bus, device.device, device.function, 0);
    let watchdog = Watchdog::new(MmioBus {
        config: config as usize,
        bar0: (HHDM + bar.address) as usize,
    });
    crate::fs::devfs::watchdog::record_boot_status(watchdog.previous_expired());
    Ok(watchdog)
}
