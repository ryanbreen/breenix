//! VirtIO Transport Layer
//!
//! Provides VirtIO device communication via platform-specific transports:
//! - x86_64: Legacy I/O port interface (PCI-based)
//! - ARM64: MMIO interface (memory-mapped)
//!
//! # VirtIO Legacy Interface (x86_64)
//!
//! The legacy interface uses I/O ports for device configuration:
//! - Device features, guest features at offsets 0x00-0x07
//! - Queue management at offsets 0x08-0x11
//! - Device status at offset 0x12
//! - ISR status at offset 0x13
//! - Device-specific config at offset 0x14+
//!
//! # VirtIO MMIO Interface (ARM64)
//!
//! The MMIO interface uses memory-mapped registers at fixed addresses.
//! QEMU virt machine provides devices at 0x0a000000+.

#[cfg(target_arch = "aarch64")]
mod barrier;
#[cfg(target_arch = "x86_64")]
pub mod block;
pub mod blk_queue;
mod blk_wait;
mod blk_config;
#[cfg(target_arch = "x86_64")]
pub mod net_legacy;
#[cfg(target_arch = "x86_64")]
mod pci_x86;
#[cfg(target_arch = "x86_64")]
pub mod queue;
#[cfg(target_arch = "x86_64")]
pub mod scsi;
#[cfg(target_arch = "x86_64")]
mod scsi_command;

#[cfg(target_arch = "aarch64")]
pub mod block_mmio;
#[cfg(target_arch = "aarch64")]
pub mod gpu_mmio;
#[cfg(target_arch = "aarch64")]
pub mod input_mmio;
#[cfg(target_arch = "aarch64")]
pub mod input_decode;
#[cfg(target_arch = "aarch64")]
pub mod mmio;
#[cfg(target_arch = "aarch64")]
pub mod net_mmio;
#[cfg(target_arch = "aarch64")]
pub mod net_pci;
pub mod net_offload;
#[cfg(target_arch = "aarch64")]
pub mod net_tx_queue;
pub mod pci_transport;
#[cfg(target_arch = "aarch64")]
pub mod rng;
#[cfg(target_arch = "aarch64")]
pub mod rng_queue;
#[cfg(target_arch = "aarch64")]
pub mod serial_mmio;
#[cfg(target_arch = "aarch64")]
mod small_queue;
#[cfg(target_arch = "aarch64")]
pub mod sound_mmio;

#[cfg(target_arch = "x86_64")]
use x86_64::instructions::port::Port;

/// VirtIO device status bits
pub mod status {
    /// Guest OS has found the device and recognized it as a VirtIO device
    pub const ACKNOWLEDGE: u8 = 1;
    /// Guest OS knows how to drive the device
    pub const DRIVER: u8 = 2;
    /// Driver is ready
    pub const DRIVER_OK: u8 = 4;
    /// Feature negotiation complete
    pub const FEATURES_OK: u8 = 8;
    /// The device has hit an error it cannot recover from without a reset
    pub const DEVICE_NEEDS_RESET: u8 = 64;
    /// Something went wrong in the guest
    pub const FAILED: u8 = 128;
}

/// VirtIO legacy register offsets (x86_64 I/O port interface)
#[cfg(target_arch = "x86_64")]
mod regs {
    pub const DEVICE_FEATURES: u16 = 0x00;
    pub const GUEST_FEATURES: u16 = 0x04;
    pub const QUEUE_ADDRESS: u16 = 0x08;
    pub const QUEUE_SIZE: u16 = 0x0C;
    pub const QUEUE_SELECT: u16 = 0x0E;
    pub const QUEUE_NOTIFY: u16 = 0x10;
    pub const DEVICE_STATUS: u16 = 0x12;
    pub const ISR_STATUS: u16 = 0x13;
    /// The device-specific configuration, while MSI-X is off.
    pub const DEVICE_CONFIG: u16 = 0x14;
    // These come first when MSI-X is on (virtio 1.0, 4.1.4.8).
    pub const CONFIG_MSIX_VECTOR: u16 = 0x14;
    pub const QUEUE_MSIX_VECTOR: u16 = 0x16;
    pub const DEVICE_CONFIG_AFTER_MSIX: u16 = 0x18;
}

/// Status reads that `init` allows a reset to take.
#[cfg(target_arch = "x86_64")]
const RESET_POLLS: u32 = 1_000_000;

/// VirtIO device abstraction (x86_64 legacy I/O port interface)
///
/// Provides access to the VirtIO legacy I/O port interface.
/// This is only available on x86_64. ARM64 uses VirtIO MMIO instead.
#[cfg(target_arch = "x86_64")]
pub struct VirtioDevice {
    /// Base I/O port address (from PCI BAR0)
    io_base: u16,
    /// Features offered by the device
    device_features: u32,
    /// Features selected by the driver
    driver_features: u32,
    /// Where the device-specific configuration starts.
    config: u16,
}

#[cfg(target_arch = "x86_64")]
impl VirtioDevice {
    /// Create a new VirtIO device from a PCI BAR0 I/O port address
    pub fn new(io_base: u16) -> Self {
        VirtioDevice {
            io_base,
            device_features: 0,
            driver_features: 0,
            config: regs::DEVICE_CONFIG,
        }
    }

    /// The function's MSI-X is on, which moves the device-specific
    /// configuration behind the two vector registers.
    pub fn msix_enabled(&mut self) {
        self.config = regs::DEVICE_CONFIG_AFTER_MSIX;
    }

    /// Raise entry `entry` of the MSI-X table for the selected queue, or no
    /// interrupt for 0xffff. Returns the entry the device took: 0xffff when it
    /// could not (4.1.5.1.2). Only while MSI-X is on.
    pub fn set_queue_msix_vector(&self, entry: u16) -> u16 {
        self.write_u16(regs::QUEUE_MSIX_VECTOR, entry);
        self.read_u16(regs::QUEUE_MSIX_VECTOR)
    }

    /// As `set_queue_msix_vector`, for changes of the configuration.
    pub fn set_config_msix_vector(&self, entry: u16) -> u16 {
        self.write_u16(regs::CONFIG_MSIX_VECTOR, entry);
        self.read_u16(regs::CONFIG_MSIX_VECTOR)
    }

    /// Read a byte from device I/O port
    fn read_u8(&self, offset: u16) -> u8 {
        let mut port = Port::<u8>::new(self.io_base + offset);
        unsafe { port.read() }
    }

    /// Write a byte to device I/O port
    fn write_u8(&self, offset: u16, value: u8) {
        let mut port = Port::<u8>::new(self.io_base + offset);
        unsafe { port.write(value) }
    }

    /// Read a u16 from device I/O port
    fn read_u16(&self, offset: u16) -> u16 {
        let mut port = Port::<u16>::new(self.io_base + offset);
        unsafe { port.read() }
    }

    /// Write a u16 to device I/O port
    fn write_u16(&self, offset: u16, value: u16) {
        let mut port = Port::<u16>::new(self.io_base + offset);
        unsafe { port.write(value) }
    }

    /// Read a u32 from device I/O port
    fn read_u32(&self, offset: u16) -> u32 {
        let mut port = Port::<u32>::new(self.io_base + offset);
        unsafe { port.read() }
    }

    /// Write a u32 to device I/O port
    fn write_u32(&self, offset: u16, value: u32) {
        let mut port = Port::<u32>::new(self.io_base + offset);
        unsafe { port.write(value) }
    }

    /// Read device features
    pub fn read_device_features(&self) -> u32 {
        self.read_u32(regs::DEVICE_FEATURES)
    }

    /// Write guest/driver features
    pub fn write_driver_features(&self, features: u32) {
        self.write_u32(regs::GUEST_FEATURES, features);
    }

    /// Read device status
    pub fn read_status(&self) -> u8 {
        self.read_u8(regs::DEVICE_STATUS)
    }

    /// Write device status
    pub fn write_status(&self, status: u8) {
        self.write_u8(regs::DEVICE_STATUS, status);
    }

    /// Reset the device
    pub fn reset(&self) {
        self.write_status(0);
    }

    /// Read ISR status (acknowledges interrupt)
    pub fn read_isr(&self) -> u8 {
        self.read_u8(regs::ISR_STATUS)
    }

    /// Select a virtqueue for configuration
    pub fn select_queue(&self, queue: u16) {
        self.write_u16(regs::QUEUE_SELECT, queue);
    }

    /// Get the size of the currently selected queue
    pub fn get_queue_size(&self) -> u16 {
        self.read_u16(regs::QUEUE_SIZE)
    }
    /// Set the physical address of the currently selected queue, as its
    /// 4 KiB page number (`dma::queue_page_number`), and return the page
    /// number written. A queue the register cannot reach is an error, and
    /// the register is not written.
    pub fn set_queue_address(&self, phys_addr: u64) -> Result<u32, &'static str> {
        let page_num = crate::memory::dma::queue_page_number(phys_addr)?;
        self.write_u32(regs::QUEUE_ADDRESS, page_num);
        Ok(page_num)
    }

    /// Get the physical address of the currently selected queue
    /// Returns the PFN (page frame number), multiply by 4096 for actual address
    pub fn get_queue_address(&self) -> u32 {
        self.read_u32(regs::QUEUE_ADDRESS)
    }

    /// Notify the device that there are buffers in a queue
    pub fn notify_queue(&self, queue: u16) {
        self.write_u16(regs::QUEUE_NOTIFY, queue);
    }

    /// Read a byte from device-specific configuration
    pub fn read_config_u8(&self, offset: u16) -> u8 {
        self.read_u8(self.config + offset)
    }

    /// Read a 16-bit field from device-specific configuration.
    fn read_config_u16(&self, offset: u16) -> u16 {
        self.read_u16(self.config + offset)
    }

    /// Read a u32 from device-specific configuration
    fn read_config_u32(&self, offset: u16) -> u32 {
        self.read_u32(self.config + offset)
    }

    /// Read a u64 from device-specific configuration (as two u32s)
    pub fn read_config_u64(&self, offset: u16) -> u64 {
        let low = self.read_config_u32(offset) as u64;
        let high = self.read_config_u32(offset + 4) as u64;
        (high << 32) | low
    }

    /// Initialize the device
    ///
    /// Performs the VirtIO initialization sequence:
    /// 1. Reset device
    /// 2. Set ACKNOWLEDGE status
    /// 3. Set DRIVER status
    /// 4. Read and negotiate features
    ///
    /// The legacy interface has no FEATURES_OK bit: a driver leaves out the
    /// steps that set and check it (virtio 1.0, 3.1.2).
    ///
    /// Returns Ok(()) on success, Err with description on failure.
    pub fn init(&mut self, requested_features: u32) -> Result<(), &'static str> {
        // Step 0: Deactivate all queues BEFORE reset
        // This ensures QEMU properly clears its internal queue state (last_avail_idx).
        // Without this, QEMU may retain stale state from the UEFI bootloader.
        for queue_idx in 0..16 {
            self.select_queue(queue_idx);
            // Writing 0 to queue address deactivates the queue
            self.write_u32(regs::QUEUE_ADDRESS, 0);
        }

        // Step 1: Reset the device. It is done when the status reads 0 (virtio 1.0,
        // 4.1.4.3.2). One status read is a port access of about a microsecond, so
        // the bound is on the order of a second. A reset that ends later would undo
        // the features and queues set below, so the device is not used.
        self.reset();
        if !(0..RESET_POLLS).any(|_| self.read_status() == 0) {
            return Err("VirtIO reset timed out");
        }

        // Step 2: Set ACKNOWLEDGE status bit
        self.write_status(status::ACKNOWLEDGE);

        // Step 3: Set DRIVER status bit
        self.write_status(status::ACKNOWLEDGE | status::DRIVER);

        // Step 4: Read device features and negotiate
        self.device_features = self.read_device_features();
        self.driver_features = self.device_features & requested_features;
        log::debug!(
            "VirtIO: Device features={:#x}, requested={:#x}, negotiated={:#x}",
            self.device_features,
            requested_features,
            self.driver_features
        );
        self.write_driver_features(self.driver_features);
        Ok(())
    }

    /// Mark the device as ready (set DRIVER_OK)
    ///
    /// Call this after configuring all virtqueues.
    pub fn driver_ok(&self) {
        let status = self.read_status();
        self.write_status(status | status::DRIVER_OK);
    }
}
