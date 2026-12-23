//! Intel 300641-004US, sections 16.4.15–16.5.3. BAR0 is memory,
//! CONFIG is a word, and LOCK is a byte. Dword RMW cannot substitute.
use super::{Bus, Watchdog, ENABLE, LOCK, LOCKED};
use crate::drivers::pci;
use crate::syscall::errno;
use x86_64::instructions::port::Port;

pub(crate) type Deadline = Watchdog<PortBus>;

pub(crate) struct PortBus {
    config: u32,
    bar: usize,
}

pub(crate) fn discover() -> Result<Option<Deadline>, u64> {
    let Some(device) = pci::find_device(pci::INTEL_VENDOR_ID, 0x25ab) else {
        return Ok(None);
    };
    let bar = &device.bars[0];
    if bar.is_io || bar.address == 0 || bar.size < 16 {
        return Err(errno::ENODEV as u64);
    }
    // PCI configuration mechanism 1, bus, device, and function.
    let config = 0x8000_0000 | (u32::from(device.bus) << 16)
        | (u32::from(device.device) << 11) | (u32::from(device.function) << 8);
    let lock = pci::config_access(config | u32::from(LOCK), |port| unsafe {
        Port::<u8>::new(port).read()
    });
    // Do not take over a running or firmware-locked timer.
    if lock & (LOCKED | ENABLE) != 0 {
        return Err(errno::EBUSY as u64);
    }
    let offset = (bar.address & 0xfff) as usize;
    let page = crate::memory::map_mmio(bar.address & !0xfff, offset + 16)
        .map_err(|_| errno::ENOMEM as u64)?;
    device.enable_memory_space();
    let watchdog = Watchdog::new(PortBus { config, bar: page + offset });
    crate::fs::devfs::watchdog::record_boot_status(watchdog.previous_expired());
    Ok(Some(watchdog))
}

impl Bus for PortBus {
    fn config_read16(&mut self, offset: u16) -> u16 {
        pci::config_access(self.config | u32::from(offset), |port| unsafe {
            Port::<u16>::new(port).read()
        })
    }
    fn config_write16(&mut self, offset: u16, value: u16) {
        pci::config_access(self.config | u32::from(offset), |port| unsafe {
            Port::<u16>::new(port).write(value)
        });
    }
    fn config_read8(&mut self, offset: u16) -> u8 {
        pci::config_access(self.config | u32::from(offset), |port| unsafe {
            Port::<u8>::new(port).read()
        })
    }
    fn config_write8(&mut self, offset: u16, value: u8) {
        pci::config_access(self.config | u32::from(offset), |port| unsafe {
            Port::<u8>::new(port).write(value)
        });
    }
    fn mmio_read16(&mut self, offset: u16) -> u16 {
        unsafe { core::ptr::read_volatile((self.bar + usize::from(offset)) as *const u16) }
    }
    fn mmio_write8(&mut self, offset: u16, value: u8) {
        unsafe { core::ptr::write_volatile((self.bar + usize::from(offset)) as *mut u8, value) }
    }
    fn mmio_write16(&mut self, offset: u16, value: u16) {
        unsafe { core::ptr::write_volatile((self.bar + usize::from(offset)) as *mut u16, value) }
    }
    fn mmio_write32(&mut self, offset: u16, value: u32) {
        unsafe { core::ptr::write_volatile((self.bar + usize::from(offset)) as *mut u32, value) }
    }
}
