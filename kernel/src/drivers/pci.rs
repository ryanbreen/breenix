//! PCI Bus Enumeration and Device Discovery
//!
//! This module provides PCI configuration space access and device enumeration
//! for discovering and initializing PCI devices.
//!
//! # Architecture
//!
//! PCI uses two I/O ports for configuration space access:
//! - CONFIG_ADDRESS (0xCF8): Write the address of the config register to read/write
//! - CONFIG_DATA (0xCFC): Read/write the configuration data
//!
//! The address format is:
//! ```text
//! Bit 31    : Enable bit (must be 1)
//! Bits 23-16: Bus number (0-255)
//! Bits 15-11: Device number (0-31)
//! Bits 10-8 : Function number (0-7)
//! Bits 7-2  : Register offset (32-bit aligned)
//! Bits 1-0  : Must be 0
//! ```

use alloc::vec::Vec;
use core::{fmt, sync::atomic::AtomicBool};
use spin::Mutex;
#[cfg(target_arch = "x86_64")]
use x86_64::instructions::port::Port;

/// PCI configuration address port (x86 only - ARM64 uses ECAM)
#[cfg(target_arch = "x86_64")]
const CONFIG_ADDRESS: u16 = 0xCF8;
/// PCI configuration data port (x86 only - ARM64 uses ECAM)
#[cfg(target_arch = "x86_64")]
const CONFIG_DATA: u16 = 0xCFC;

/// Maximum number of PCI buses to scan (x86 only; ARM64 uses platform_config bus range)
#[cfg(not(target_arch = "aarch64"))]
const MAX_BUS: u8 = 255;
/// Maximum number of devices per bus
const MAX_DEVICE: u8 = 32;
/// Maximum number of functions per device
const MAX_FUNCTION: u8 = 8;

/// VirtIO vendor ID
pub const VIRTIO_VENDOR_ID: u16 = 0x1AF4;
/// VirtIO block device ID (legacy)
pub const VIRTIO_BLOCK_DEVICE_ID_LEGACY: u16 = 0x1001;
/// VirtIO block device ID (modern)
pub const VIRTIO_BLOCK_DEVICE_ID_MODERN: u16 = 0x1042;
/// VirtIO SCSI host ID (legacy)
pub const VIRTIO_SCSI_DEVICE_ID_LEGACY: u16 = 0x1004;
/// VirtIO SCSI host ID (modern)
pub const VIRTIO_SCSI_DEVICE_ID_MODERN: u16 = 0x1048;
/// VirtIO network device ID (legacy)
pub const VIRTIO_NET_DEVICE_ID_LEGACY: u16 = 0x1000;
/// VirtIO network device ID (modern)
pub const VIRTIO_NET_DEVICE_ID_MODERN: u16 = 0x1041;
/// VirtIO GPU device ID (modern only, no legacy transitional)
pub const VIRTIO_GPU_DEVICE_ID_MODERN: u16 = 0x1050;

/// PCI Capability ID for MSI
pub const PCI_CAP_ID_MSI: u8 = 0x05;
/// PCI Capability ID for MSI-X
pub const PCI_CAP_ID_MSIX: u8 = 0x11;

const PCI_COMMAND_OFFSET: u8 = 0x04;
/// Command register bit 10, Interrupt Disable (PCI Local Bus 3.0, 6.2.2).
const PCI_COMMAND_INTX_DISABLE: u16 = 1 << 10;

// The MSI capability structure (PCI Local Bus 3.0, 6.8.1). Offsets are from
// the capability's first byte.
/// Message Control.
const MSI_MESSAGE_CONTROL: u8 = 0x02;
/// Message Address, bits 31:2 of a DWORD-aligned address.
const MSI_MESSAGE_ADDRESS: u8 = 0x04;
/// Message Upper Address, present when the function is 64-bit capable.
const MSI_MESSAGE_UPPER_ADDRESS: u8 = 0x08;
/// Message Data follows the address: after Message Address, or after
/// Message Upper Address in the 64-bit layout.
const MSI_MESSAGE_DATA_32: u8 = 0x08;
const MSI_MESSAGE_DATA_64: u8 = 0x0c;
/// Mask Bits, present when the function is per-vector masking capable.
const MSI_MASK_BITS_32: u8 = 0x0c;
const MSI_MASK_BITS_64: u8 = 0x10;
/// Message Control bit 0, MSI Enable.
const MSI_CONTROL_ENABLE: u16 = 1 << 0;
/// Message Control bits 6:4, Multiple Message Enable: 000 grants one message.
const MSI_CONTROL_MULTIPLE_MESSAGE_ENABLE: u16 = 0b111 << 4;
/// Message Control bit 7, 64 bit address capable.
const MSI_CONTROL_64BIT: u16 = 1 << 7;
/// Message Control bit 8, per-vector masking capable.
const MSI_CONTROL_PER_VECTOR_MASKING: u16 = 1 << 8;
/// Mask Bits bit 0 masks the first (here the only) message.
const MSI_MASK_FIRST_MESSAGE: u32 = 1;

/// Intel vendor ID (for reference - common in QEMU)
pub const INTEL_VENDOR_ID: u16 = 0x8086;
/// Red Hat / QEMU vendor ID
pub const QEMU_VENDOR_ID: u16 = 0x1B36;

/// PCI device class codes
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
#[repr(u8)]
pub enum DeviceClass {
    Legacy = 0x00,
    MassStorage = 0x01,
    Network = 0x02,
    Display = 0x03,
    Multimedia = 0x04,
    Memory = 0x05,
    Bridge = 0x06,
    SimpleCommunication = 0x07,
    BaseSystemPeripheral = 0x08,
    InputDevice = 0x09,
    DockingStation = 0x0A,
    Processor = 0x0B,
    SerialBus = 0x0C,
    Wireless = 0x0D,
    IntelligentIO = 0x0E,
    SatelliteCommunication = 0x0F,
    Encryption = 0x10,
    SignalProcessing = 0x11,
    Unknown = 0xFF,
}

impl DeviceClass {
    fn from_u8(value: u8) -> Self {
        match value {
            0x00 => DeviceClass::Legacy,
            0x01 => DeviceClass::MassStorage,
            0x02 => DeviceClass::Network,
            0x03 => DeviceClass::Display,
            0x04 => DeviceClass::Multimedia,
            0x05 => DeviceClass::Memory,
            0x06 => DeviceClass::Bridge,
            0x07 => DeviceClass::SimpleCommunication,
            0x08 => DeviceClass::BaseSystemPeripheral,
            0x09 => DeviceClass::InputDevice,
            0x0A => DeviceClass::DockingStation,
            0x0B => DeviceClass::Processor,
            0x0C => DeviceClass::SerialBus,
            0x0D => DeviceClass::Wireless,
            0x0E => DeviceClass::IntelligentIO,
            0x0F => DeviceClass::SatelliteCommunication,
            0x10 => DeviceClass::Encryption,
            0x11 => DeviceClass::SignalProcessing,
            _ => DeviceClass::Unknown,
        }
    }
}

/// Base Address Register (BAR) information
#[derive(Debug, Copy, Clone)]
pub struct Bar {
    /// Physical address of the BAR
    pub address: u64,
    /// Size of the BAR region in bytes
    pub size: u64,
    /// Whether this is an I/O port BAR (vs memory-mapped)
    pub is_io: bool,
    /// Whether this is a 64-bit BAR (occupies two BAR slots)
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub is_64bit: bool,
    /// Whether the memory is prefetchable
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub prefetchable: bool,
}

impl Bar {
    /// Create an empty/invalid BAR
    const fn empty() -> Self {
        Bar {
            address: 0,
            size: 0,
            is_io: false,
            is_64bit: false,
            prefetchable: false,
        }
    }

    /// Check if this BAR is valid (has non-zero size)
    pub fn is_valid(&self) -> bool {
        self.size > 0
    }
}

/// Represents a PCI device
#[derive(Clone)]
pub struct Device {
    /// Set on the inventory entry only after a successful attach.
    pub driver: Option<&'static str>,
    /// Bus number (0-255)
    pub bus: u8,
    /// Device/slot number (0-31)
    pub device: u8,
    /// Function number (0-7)
    pub function: u8,
    /// Vendor ID
    pub vendor_id: u16,
    /// Device ID
    pub device_id: u16,
    /// Revision ID
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub revision_id: u8,
    /// Device class
    pub class: DeviceClass,
    /// Raw class-code byte as read from config dword 0x08, bits 31-24 --
    /// unlike `class`, this field is never assigned through
    /// `DeviceClass::from_u8`, so it stays byte-faithful for class codes
    /// outside that enum's explicit arms (`DeviceClass::Unknown` collapses
    /// every such code, including a genuine `0xFF`, to the same value).
    /// claim-lint:ok: the only write site is `raw_class: class_code` in
    /// `probe_device()` below, a plain assignment with no `from_u8` call on
    /// the right-hand side -- grep -n raw_class kernel/src/drivers/pci.rs
    /// shows every occurrence.
    pub raw_class: u8,
    /// Device subclass
    pub subclass: u8,
    /// Programming interface
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub prog_if: u8,
    /// Interrupt line
    pub interrupt_line: u8,
    /// Interrupt pin
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub interrupt_pin: u8,
    /// Whether this is a multifunction device
    pub multifunction: bool,
    /// Base Address Registers (up to 6 for standard devices)
    pub bars: [Bar; 6],
}

impl Device {
    /// Check if this is a VirtIO device
    pub fn is_virtio(&self) -> bool {
        self.vendor_id == VIRTIO_VENDOR_ID
    }

    /// Check if this is a VirtIO block device
    pub fn is_virtio_block(&self) -> bool {
        self.is_virtio()
            && (self.device_id == VIRTIO_BLOCK_DEVICE_ID_LEGACY
                || self.device_id == VIRTIO_BLOCK_DEVICE_ID_MODERN)
    }

    /// Check if this is a VirtIO SCSI host
    #[cfg(target_arch = "x86_64")]
    pub fn is_virtio_scsi(&self) -> bool {
        self.is_virtio() && matches!(self.device_id, VIRTIO_SCSI_DEVICE_ID_LEGACY | VIRTIO_SCSI_DEVICE_ID_MODERN)
    }

    /// Check if this is a VirtIO network device
    pub fn is_virtio_net(&self) -> bool {
        self.is_virtio()
            && (self.device_id == VIRTIO_NET_DEVICE_ID_LEGACY
                || self.device_id == VIRTIO_NET_DEVICE_ID_MODERN)
    }

    /// Check if this is any network controller
    pub fn is_network(&self) -> bool {
        self.class == DeviceClass::Network
    }

    /// Get the first valid memory-mapped BAR
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub fn get_mmio_bar(&self) -> Option<&Bar> {
        self.bars.iter().find(|bar| bar.is_valid() && !bar.is_io)
    }

    /// Get the first valid I/O port BAR
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub fn get_io_bar(&self) -> Option<&Bar> {
        self.bars.iter().find(|bar| bar.is_valid() && bar.is_io)
    }

    /// Enable bus mastering for DMA
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub fn enable_bus_master(&self) {
        let command = pci_read_config_word(self.bus, self.device, self.function, 0x04);
        // Set bit 2 (Bus Master Enable)
        pci_write_config_word(self.bus, self.device, self.function, 0x04, command | 0x04);
    }

    /// Enable memory space access
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub fn enable_memory_space(&self) {
        let command = pci_read_config_word(self.bus, self.device, self.function, 0x04);
        // Set bit 1 (Memory Space Enable)
        pci_write_config_word(self.bus, self.device, self.function, 0x04, command | 0x02);
    }

    /// Enable I/O space access
    #[allow(dead_code)] // Part of public API, will be used by VirtIO driver
    pub fn enable_io_space(&self) {
        let command = pci_read_config_word(self.bus, self.device, self.function, 0x04);
        // Set bit 0 (I/O Space Enable)
        pci_write_config_word(self.bus, self.device, self.function, 0x04, command | 0x01);
    }

    /// Disable legacy INTx interrupts (set DisINTx bit in PCI Command register).
    pub fn disable_intx(&self) {
        let command = pci_read_config_word(self.bus, self.device, self.function, PCI_COMMAND_OFFSET);
        pci_write_config_word(
            self.bus,
            self.device,
            self.function,
            PCI_COMMAND_OFFSET,
            command | PCI_COMMAND_INTX_DISABLE,
        );
    }

    /// Enable legacy INTx interrupts (clear DisINTx bit in PCI Command register).
    pub fn enable_intx(&self) {
        let command = pci_read_config_word(self.bus, self.device, self.function, PCI_COMMAND_OFFSET);
        pci_write_config_word(
            self.bus,
            self.device,
            self.function,
            PCI_COMMAND_OFFSET,
            command & !PCI_COMMAND_INTX_DISABLE,
        );
    }

    /// Disable PCI MSI. Clears the MSI Enable bit in the MSI Message Control register.
    /// Returns true if MSI was found and disabled, false if no MSI capability exists.
    pub fn disable_msi(&self) -> bool {
        if let Some(cap_offset) = self.find_msi_capability() {
            let msg_ctrl =
                pci_read_config_word(self.bus, self.device, self.function, cap_offset + 2);
            // Clear bit 0 (MSI Enable)
            pci_write_config_word(
                self.bus,
                self.device,
                self.function,
                cap_offset + 2,
                msg_ctrl & !0x0001,
            );
            true
        } else {
            false
        }
    }

    /// Find the MSI capability in the PCI capability list.
    ///
    /// Returns the config space offset of the MSI capability, or None if not found.
    pub fn find_msi_capability(&self) -> Option<u8> {
        // Check PCI Status register bit 4: Capabilities List exists
        let status = pci_read_config_word(self.bus, self.device, self.function, 0x06);
        if (status & (1 << 4)) == 0 {
            return None;
        }

        // Capabilities pointer at offset 0x34
        let mut cap_ptr = pci_read_config_byte(self.bus, self.device, self.function, 0x34);

        while cap_ptr != 0 {
            let cap_id = pci_read_config_byte(self.bus, self.device, self.function, cap_ptr);
            if cap_id == PCI_CAP_ID_MSI {
                return Some(cap_ptr);
            }
            cap_ptr = pci_read_config_byte(self.bus, self.device, self.function, cap_ptr + 1);
        }
        None
    }

    /// Program the MSI capability at `cap_offset` to send one message, with
    /// message address `address` (a DWORD-aligned 32-bit address) and message
    /// data `data`, and enable it in place of INTx.
    ///
    /// From the MSI capability structure (PCI Local Bus 3.0, 6.8.1): MSI is
    /// off while the message is programmed, and where the function can mask
    /// its messages the one message stays masked until MSI is on. Multiple
    /// Message Enable 000 grants one message, so the function sends `data`
    /// unchanged. A 64-bit capable function's upper address is written as 0. INTx is
    /// disabled in the command register as well (PCI Local Bus 3.0, 6.2.2).
    pub fn configure_msi(&self, cap_offset: u8, address: u32, data: u16) {
        let (bus, device, function) = (self.bus, self.device, self.function);
        let control = pci_read_config_word(bus, device, function, cap_offset + MSI_MESSAGE_CONTROL);
        let wide = control & MSI_CONTROL_64BIT != 0;
        let maskable = control & MSI_CONTROL_PER_VECTOR_MASKING != 0;
        let (data_at, mask_at) = if wide {
            (
                cap_offset + MSI_MESSAGE_DATA_64,
                cap_offset + MSI_MASK_BITS_64,
            )
        } else {
            (
                cap_offset + MSI_MESSAGE_DATA_32,
                cap_offset + MSI_MASK_BITS_32,
            )
        };

        let one_message = control & !(MSI_CONTROL_ENABLE | MSI_CONTROL_MULTIPLE_MESSAGE_ENABLE);
        pci_write_config_word(
            bus,
            device,
            function,
            cap_offset + MSI_MESSAGE_CONTROL,
            one_message,
        );
        if maskable {
            pci_write_config_dword(bus, device, function, mask_at, MSI_MASK_FIRST_MESSAGE);
        }
        pci_write_config_dword(
            bus,
            device,
            function,
            cap_offset + MSI_MESSAGE_ADDRESS,
            address & !0b11,
        );
        if wide {
            pci_write_config_dword(
                bus,
                device,
                function,
                cap_offset + MSI_MESSAGE_UPPER_ADDRESS,
                0,
            );
        }
        pci_write_config_word(bus, device, function, data_at, data);
        self.disable_intx();
        pci_write_config_word(
            bus,
            device,
            function,
            cap_offset + MSI_MESSAGE_CONTROL,
            one_message | MSI_CONTROL_ENABLE,
        );
        if maskable {
            pci_write_config_dword(bus, device, function, mask_at, 0);
        }
    }

    /// Find the MSI-X capability in the PCI capability list.
    ///
    /// Returns the config space offset of the MSI-X capability, or None if not found.
    pub fn find_msix_capability(&self) -> Option<u8> {
        self.find_capability(PCI_CAP_ID_MSIX)
    }

    /// Read MSI-X table size from the capability.
    /// Returns the number of MSI-X vectors (Table Size + 1).
    pub fn msix_table_size(&self, cap_offset: u8) -> u16 {
        let msg_ctrl = pci_read_config_word(self.bus, self.device, self.function, cap_offset + 2);
        (msg_ctrl & 0x07FF) + 1 // Bits 10:0 = Table Size (N-1)
    }

    /// Read MSI-X Table BAR index and offset.
    /// Returns (bar_index, offset_within_bar).
    pub fn msix_table_location(&self, cap_offset: u8) -> (u8, u32) {
        let table_offset_bir =
            pci_read_config_dword(self.bus, self.device, self.function, cap_offset + 4);
        let bar_index = (table_offset_bir & 0x07) as u8;
        let offset = table_offset_bir & !0x07;
        (bar_index, offset)
    }

    /// Enable MSI-X (set Enable bit in Message Control, clear Function Mask).
    pub fn enable_msix(&self, cap_offset: u8) {
        let msg_ctrl = pci_read_config_word(self.bus, self.device, self.function, cap_offset + 2);
        // Bit 15: MSI-X Enable, Bit 14: Function Mask (clear to unmask)
        let new_ctrl = (msg_ctrl | (1 << 15)) & !(1 << 14);
        pci_write_config_word(
            self.bus,
            self.device,
            self.function,
            cap_offset + 2,
            new_ctrl,
        );
    }

    /// Disable MSI-X (clear Enable bit in Message Control).
    pub fn disable_msix(&self, cap_offset: u8) {
        let msg_ctrl = pci_read_config_word(self.bus, self.device, self.function, cap_offset + 2);
        let new_ctrl = msg_ctrl & !(1 << 15);
        pci_write_config_word(
            self.bus,
            self.device,
            self.function,
            cap_offset + 2,
            new_ctrl,
        );
    }

    /// Configure a single MSI-X table entry.
    ///
    /// `cap_offset`: config space offset of the MSI-X capability
    /// `vector_index`: which MSI-X vector to program (0-based)
    /// `address`: MSI target address (e.g. GICv2m doorbell)
    /// `data`: MSI data value (e.g. SPI number)
    ///
    /// The MSI-X table is memory-mapped in the BAR indicated by the capability.
    /// Each entry is 16 bytes: addr_lo(4) + addr_hi(4) + data(4) + vector_ctrl(4).
    pub fn configure_msix_entry(&self, cap_offset: u8, vector_index: u16, address: u64, data: u32) {
        let (bar_index, table_offset) = self.msix_table_location(cap_offset);
        if bar_index as usize >= 6 || !self.bars[bar_index as usize].is_valid() {
            return;
        }
        let bar_base = self.bars[bar_index as usize].address;
        const HHDM_BASE: u64 = 0xFFFF_0000_0000_0000;
        let virt_base = if bar_base >= HHDM_BASE {
            bar_base
        } else {
            HHDM_BASE + bar_base
        };
        let entry_addr = virt_base + table_offset as u64 + (vector_index as u64 * 16);

        unsafe {
            // Address low (offset 0)
            core::ptr::write_volatile(entry_addr as *mut u32, address as u32);
            // Address high (offset 4)
            core::ptr::write_volatile((entry_addr + 4) as *mut u32, (address >> 32) as u32);
            // Data (offset 8)
            core::ptr::write_volatile((entry_addr + 8) as *mut u32, data);
            // Vector Control (offset 12): 0 = unmasked
            core::ptr::write_volatile((entry_addr + 12) as *mut u32, 0);
        }
    }

    /// Find any PCI capability by ID. Returns the config space offset, or None.
    pub fn find_capability(&self, cap_id: u8) -> Option<u8> {
        let status = pci_read_config_word(self.bus, self.device, self.function, 0x06);
        if (status & (1 << 4)) == 0 {
            return None;
        }
        let mut cap_ptr = pci_read_config_byte(self.bus, self.device, self.function, 0x34);
        while cap_ptr != 0 {
            let id = pci_read_config_byte(self.bus, self.device, self.function, cap_ptr);
            if id == cap_id {
                return Some(cap_ptr);
            }
            cap_ptr = pci_read_config_byte(self.bus, self.device, self.function, cap_ptr + 1);
        }
        None
    }

    /// Put the function in D0 through its power management capability (ID
    /// 0x01): PowerState, bits 1:0 of the PMCSR at capability + 4 (PCI Bus
    /// Power Management Interface specification). Returns the previous state
    /// (0=D0, 1=D1, 2=D2, 3=D3hot) when the function has the capability.
    pub fn set_power_state_d0(&self) -> Option<u8> {
        let pm_cap = self.find_capability(0x01)?;
        let pmcsr = pci_read_config_word(self.bus, self.device, self.function, pm_cap + 4);
        let current_state = (pmcsr & 0x03) as u8; // Bits [1:0] = power state
        if current_state != 0 {
            // Not in D0 — transition to D0 by clearing bits [1:0]
            let new_pmcsr = pmcsr & !0x03;
            pci_write_config_word(self.bus, self.device, self.function, pm_cap + 4, new_pmcsr);
            // The power management specification allows the function 10 ms
            // after a D3hot to D0 transition before it is accessed.
            // Hardware-settle delay (NOT event polling). Allowlisted per
            // docs/polling-allowlist.md.
            for _ in 0..10_000_000u64 {
                core::hint::spin_loop();
            }
        }
        Some(current_state)
    }

    /// Dump all PCI capabilities for diagnostics (prints to serial).
    pub fn dump_capabilities(&self) {
        let status = pci_read_config_word(self.bus, self.device, self.function, 0x06);
        if (status & (1 << 4)) == 0 {
            crate::serial_println!(
                "[pci] {:02x}:{:02x}.{}: no capabilities list",
                self.bus,
                self.device,
                self.function
            );
            return;
        }
        let mut cap_ptr = pci_read_config_byte(self.bus, self.device, self.function, 0x34);
        crate::serial_println!(
            "[pci] {:02x}:{:02x}.{}: capabilities:",
            self.bus,
            self.device,
            self.function
        );
        while cap_ptr != 0 {
            let id = pci_read_config_byte(self.bus, self.device, self.function, cap_ptr);
            let cap_name = match id {
                0x01 => "PM",
                0x05 => "MSI",
                0x10 => "PCIe",
                0x11 => "MSI-X",
                0x12 => "SATA",
                _ => "?",
            };
            // Read the full dword at cap_ptr for extra context
            let dw0 = pci_read_config_dword(self.bus, self.device, self.function, cap_ptr);
            let dw1 = pci_read_config_dword(self.bus, self.device, self.function, cap_ptr + 4);
            crate::serial_println!(
                "  cap 0x{:02x} ({}) @ 0x{:02x}: dw0=0x{:08x} dw1=0x{:08x}",
                id,
                cap_name,
                cap_ptr,
                dw0,
                dw1
            );
            cap_ptr = pci_read_config_byte(self.bus, self.device, self.function, cap_ptr + 1);
        }
    }

    /// Dump full 256-byte PCI config space in milestone format for byte-for-byte comparison.
    /// Output format: `[M1] label +offset: XXXXXXXX XXXXXXXX XXXXXXXX XXXXXXXX`
    pub fn dump_config_space_256(&self, label: &str) {
        for offset in (0u8..=240).step_by(16) {
            let dw0 = pci_read_config_dword(self.bus, self.device, self.function, offset);
            let dw1 = pci_read_config_dword(self.bus, self.device, self.function, offset + 4);
            let dw2 = pci_read_config_dword(self.bus, self.device, self.function, offset + 8);
            let dw3 = pci_read_config_dword(self.bus, self.device, self.function, offset + 12);
            crate::serial_println!(
                "[M1] {} +{:03x}: {:08x} {:08x} {:08x} {:08x}",
                label,
                offset,
                dw0,
                dw1,
                dw2,
                dw3
            );
        }
    }

}

impl fmt::Display for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:02x}:{:02x}.{} {:04x}:{:04x} {:?}/{:02x}",
            self.bus,
            self.device,
            self.function,
            self.vendor_id,
            self.device_id,
            self.class,
            self.subclass
        )
    }
}

impl fmt::Debug for Device {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PciDevice")
            .field(
                "location",
                &format_args!("{:02x}:{:02x}.{}", self.bus, self.device, self.function),
            )
            .field("vendor_id", &format_args!("{:#06x}", self.vendor_id))
            .field("device_id", &format_args!("{:#06x}", self.device_id))
            .field("class", &self.class)
            .field("subclass", &format_args!("{:#04x}", self.subclass))
            .field("irq", &self.interrupt_line)
            .finish()
    }
}

// Configuration mechanism 1 (PCI Local Bus §3.2.2.3) has a shared
// address latch. Serialize both halves against other CPUs and local IRQs.
#[cfg(target_arch = "x86_64")]
static CONFIG_PORTS: crate::sync::IrqSpinLock<()> = crate::sync::IrqSpinLock::new(());

/// PCI configuration mechanism 1. Keep CF8 and CFC serialized for
/// devices requiring a native byte or word transaction at a dword boundary.
#[cfg(target_arch = "x86_64")]
pub(super) fn config_access<R>(address: u32, access: impl FnOnce(u16) -> R) -> R {
    let _ports = CONFIG_PORTS.lock();
    unsafe { Port::<u32>::new(CONFIG_ADDRESS).write(address); }
    access(CONFIG_DATA)
}

/// Read a 32-bit value from PCI configuration space
#[cfg(target_arch = "x86_64")]
pub(crate) fn pci_read_config_dword(bus: u8, device: u8, function: u8, offset: u8) -> u32 {
    // Build the configuration address
    let address: u32 = 0x8000_0000
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset & 0xFC) as u32);

    let _ports = CONFIG_PORTS.lock();
    unsafe {
        let mut addr_port = Port::<u32>::new(CONFIG_ADDRESS);
        let mut data_port = Port::<u32>::new(CONFIG_DATA);

        addr_port.write(address);
        data_port.read()
    }
}

/// Write a 32-bit value to PCI configuration space
#[cfg(target_arch = "x86_64")]
pub(crate) fn pci_write_config_dword(bus: u8, device: u8, function: u8, offset: u8, value: u32) {
    let address: u32 = 0x8000_0000
        | ((bus as u32) << 16)
        | ((device as u32) << 11)
        | ((function as u32) << 8)
        | ((offset & 0xFC) as u32);

    let _ports = CONFIG_PORTS.lock();
    unsafe {
        let mut addr_port = Port::<u32>::new(CONFIG_ADDRESS);
        let mut data_port = Port::<u32>::new(CONFIG_DATA);

        addr_port.write(address);
        data_port.write(value);
    }
}

#[cfg(target_arch = "aarch64")]
#[path = "pci_ecam.rs"]
mod ecam;
#[cfg(target_arch = "aarch64")]
pub(crate) use ecam::{address as ecam_address, pci_read_config_dword, pci_write_config_dword};

/// Read a 16-bit value from PCI configuration space
#[allow(dead_code)] // Used by Device methods, which are part of public API
pub(crate) fn pci_read_config_word(bus: u8, device: u8, function: u8, offset: u8) -> u16 {
    let dword = pci_read_config_dword(bus, device, function, offset & 0xFC);
    let shift = ((offset & 2) * 8) as u32;
    ((dword >> shift) & 0xFFFF) as u16
}

/// Write a 16-bit value to PCI configuration space
#[allow(dead_code)] // Used by Device methods, which are part of public API
pub(crate) fn pci_write_config_word(bus: u8, device: u8, function: u8, offset: u8, value: u16) {
    let dword_offset = offset & 0xFC;
    let mut dword = pci_read_config_dword(bus, device, function, dword_offset);
    let shift = ((offset & 2) * 8) as u32;
    let mask = !(0xFFFF << shift);
    dword = (dword & mask) | ((value as u32) << shift);
    pci_write_config_dword(bus, device, function, dword_offset, dword);
}

/// Read an 8-bit value from PCI configuration space
#[allow(dead_code)] // Part of low-level API, will be used by VirtIO driver
pub(crate) fn pci_read_config_byte(bus: u8, device: u8, function: u8, offset: u8) -> u8 {
    let dword = pci_read_config_dword(bus, device, function, offset & 0xFC);
    let shift = ((offset & 3) * 8) as u32;
    ((dword >> shift) & 0xFF) as u8
}

/// Write an 8-bit value to PCI configuration space
#[allow(dead_code)] // Part of low-level API
pub(crate) fn pci_write_config_byte(bus: u8, device: u8, function: u8, offset: u8, value: u8) {
    let dword_offset = offset & 0xFC;
    let mut dword = pci_read_config_dword(bus, device, function, dword_offset);
    let shift = ((offset & 3) * 8) as u32;
    let mask = !(0xFF << shift);
    dword = (dword & mask) | ((value as u32) << shift);
    pci_write_config_dword(bus, device, function, dword_offset, dword);
}

/// Read a BAR address without writing 0xFFFFFFFF for sizing.
/// Used for devices where BAR sizing disrupts the device's internal state
/// (e.g., Parallels vxHC). Sets size to 0x1000 (4KB minimum) since we
/// can't determine the actual size without the destructive write.
fn read_bar_no_sizing(bus: u8, device: u8, function: u8, bar_index: u8) -> (Bar, bool) {
    let offset = 0x10 + (bar_index * 4);
    let bar_low = pci_read_config_dword(bus, device, function, offset);

    if bar_low & 0x01 != 0 {
        // I/O space BAR
        let address = (bar_low & 0xFFFF_FFFC) as u64;
        (
            Bar {
                address,
                size: 0x100,
                is_io: true,
                is_64bit: false,
                prefetchable: false,
            },
            false,
        )
    } else {
        let bar_type = (bar_low >> 1) & 0x03;
        let prefetchable = (bar_low & 0x08) != 0;
        if bar_type == 0x02 {
            // 64-bit BAR
            let bar_high = pci_read_config_dword(bus, device, function, offset + 4);
            let address = ((bar_high as u64) << 32) | ((bar_low & 0xFFFF_FFF0) as u64);
            (
                Bar {
                    address,
                    size: 0x1000,
                    is_io: false,
                    is_64bit: true,
                    prefetchable,
                },
                true,
            )
        } else {
            // 32-bit BAR
            let address = (bar_low & 0xFFFF_FFF0) as u64;
            (
                Bar {
                    address,
                    size: 0x1000,
                    is_io: false,
                    is_64bit: false,
                    prefetchable,
                },
                false,
            )
        }
    }
}

/// Decode a BAR from PCI configuration space
fn decode_bar(bus: u8, device: u8, function: u8, bar_index: u8) -> (Bar, bool) {
    let offset = 0x10 + (bar_index * 4);

    // Read current BAR value
    let bar_low = pci_read_config_dword(bus, device, function, offset);

    // Check for I/O space BAR
    if bar_low & 0x01 != 0 {
        // I/O space BAR
        // Write all 1s to get size
        pci_write_config_dword(bus, device, function, offset, 0xFFFF_FFFF);
        let size_mask = pci_read_config_dword(bus, device, function, offset);
        // Restore original value
        pci_write_config_dword(bus, device, function, offset, bar_low);

        let address = (bar_low & 0xFFFF_FFFC) as u64;
        let size = if size_mask == 0 || size_mask == 0xFFFF_FFFF {
            0
        } else {
            (!(size_mask & 0xFFFF_FFFC)).wrapping_add(1) as u64
        };

        (
            Bar {
                address,
                size,
                is_io: true,
                is_64bit: false,
                prefetchable: false,
            },
            false, // Not a 64-bit BAR, don't skip next
        )
    } else {
        // Memory space BAR
        let bar_type = (bar_low >> 1) & 0x03;
        let prefetchable = (bar_low & 0x08) != 0;

        if bar_type == 0x02 {
            // 64-bit BAR
            let bar_high = pci_read_config_dword(bus, device, function, offset + 4);

            // Write all 1s to get size
            pci_write_config_dword(bus, device, function, offset, 0xFFFF_FFFF);
            pci_write_config_dword(bus, device, function, offset + 4, 0xFFFF_FFFF);
            let size_low = pci_read_config_dword(bus, device, function, offset);
            let size_high = pci_read_config_dword(bus, device, function, offset + 4);
            // Restore original values
            pci_write_config_dword(bus, device, function, offset, bar_low);
            pci_write_config_dword(bus, device, function, offset + 4, bar_high);

            let address = ((bar_high as u64) << 32) | ((bar_low & 0xFFFF_FFF0) as u64);
            let size_mask = ((size_high as u64) << 32) | ((size_low & 0xFFFF_FFF0) as u64);
            let size = if size_mask == 0 {
                0
            } else {
                (!size_mask).wrapping_add(1)
            };

            (
                Bar {
                    address,
                    size,
                    is_io: false,
                    is_64bit: true,
                    prefetchable,
                },
                true, // 64-bit BAR, skip next BAR slot
            )
        } else {
            // 32-bit BAR
            // Write all 1s to get size
            pci_write_config_dword(bus, device, function, offset, 0xFFFF_FFFF);
            let size_mask = pci_read_config_dword(bus, device, function, offset);
            // Restore original value
            pci_write_config_dword(bus, device, function, offset, bar_low);

            let address = (bar_low & 0xFFFF_FFF0) as u64;
            let size = if size_mask == 0 || size_mask == 0xFFFF_FFFF {
                0
            } else {
                (!(size_mask & 0xFFFF_FFF0)).wrapping_add(1) as u64
            };

            (
                Bar {
                    address,
                    size,
                    is_io: false,
                    is_64bit: false,
                    prefetchable,
                },
                false,
            )
        }
    }
}

/// Probe for a device at the given bus/device/function
fn probe_device(bus: u8, device: u8, function: u8) -> Option<Device> {
    let vendor_device = pci_read_config_dword(bus, device, function, 0x00);

    // 0xFFFFFFFF indicates no device present
    if vendor_device == 0xFFFF_FFFF {
        return None;
    }

    let vendor_id = vendor_device as u16;
    let device_id = (vendor_device >> 16) as u16;

    // Read class/subclass/prog_if/revision
    let class_reg = pci_read_config_dword(bus, device, function, 0x08);
    let revision_id = class_reg as u8;
    let prog_if = (class_reg >> 8) as u8;
    let subclass = (class_reg >> 16) as u8;
    let class_code = (class_reg >> 24) as u8;

    // Read header type (to check multifunction)
    let header_reg = pci_read_config_dword(bus, device, function, 0x0C);
    let header_type = (header_reg >> 16) as u8;
    let multifunction = (header_type & 0x80) != 0;

    // Read interrupt info
    let int_reg = pci_read_config_dword(bus, device, function, 0x3C);
    let interrupt_line = int_reg as u8;
    let interrupt_pin = (int_reg >> 8) as u8;

    // Decode BARs
    // Skip destructive BAR sizing (write 0xFFFFFFFF) for USB controllers
    // (class=0x0C, subclass=0x03). On Parallels, the BAR disable/re-enable
    // from sizing corrupts the vxHC's internal USB emulation state.
    let skip_xhci_sizing = class_code == 0x0C && subclass == 0x03;
    // QEMU's ARM64 machine has no firmware that gave it an address (`assign_bars`).
    #[cfg(target_arch = "aarch64")]
    let skip_xhci_sizing = skip_xhci_sizing && !crate::platform_config::is_qemu();
    let mut bars = [Bar::empty(); 6];
    let mut bar_index = 0;
    while bar_index < 6 {
        if skip_xhci_sizing {
            let (bar, skip_next) = read_bar_no_sizing(bus, device, function, bar_index);
            bars[bar_index as usize] = bar;
            bar_index += 1;
            if skip_next && bar_index < 6 {
                bar_index += 1;
            }
        } else {
            let (bar, skip_next) = decode_bar(bus, device, function, bar_index);
            bars[bar_index as usize] = bar;
            bar_index += 1;
            if skip_next && bar_index < 6 {
                bar_index += 1; // Skip the next BAR slot for 64-bit BARs
            }
        }
    }

    #[cfg(target_arch = "x86_64")]
    if class_code == 0x0c
        && subclass == 3
        && prog_if == 0x30
        && !crate::drivers::fw_cfg::present()
    {
        // Unknown until the metal xHCI driver measures it during attachment.
        bars[0].size = 0;
    }

    Some(Device {
        driver: None,
        bus,
        device,
        function,
        vendor_id,
        device_id,
        revision_id,
        class: DeviceClass::from_u8(class_code),
        raw_class: class_code,
        subclass,
        prog_if,
        interrupt_line,
        interrupt_pin,
        multifunction,
        bars,
    })
}

pub(crate) fn inventory<T>(f: impl FnOnce(&[Device]) -> T) -> T {
    f(PCI_DEVICES.lock().as_deref().unwrap_or_default())
}

/// The bus, the device, and the function of the one with the number `unit` among those
/// that `driver` has.
pub(crate) fn address_of(driver: &str, unit: usize) -> Option<(u8, u8, u8)> {
    inventory(|devices| {
        let one = devices.iter().filter(|device| device.driver == Some(driver)).nth(unit)?;
        Some((one.bus, one.device, one.function))
    })
}

pub(crate) fn claim(bus: u8, dev: u8, func: u8, driver: &'static str) {
    if let Some(d) = PCI_DEVICES.lock().iter_mut().flatten()
        .find(|d| (d.bus,d.device,d.function) == (bus,dev,func)) {
        d.driver = Some(driver);
    }
}

impl Device {
    pub(crate) fn claim(&self, driver: &'static str) {
        claim(self.bus, self.device, self.function, driver);
    }
}

/// Global list of discovered PCI devices
static PCI_DEVICES: Mutex<Option<Vec<Device>>> = Mutex::new(None);
/// Track whether PCI enumeration has completed
static PCI_INITIALIZED: AtomicBool = AtomicBool::new(false);

/// Get a human-readable vendor name for common vendors
fn vendor_name(vendor_id: u16) -> &'static str {
    match vendor_id {
        VIRTIO_VENDOR_ID => "VirtIO",
        INTEL_VENDOR_ID => "Intel",
        QEMU_VENDOR_ID => "QEMU/RedHat",
        0x1022 => "AMD",
        0x10DE => "NVIDIA",
        0x14E4 => "Broadcom",
        0x10EC => "Realtek",
        _ => "Unknown",
    }
}

/// Report storage, network and display functions by class code (`device_class`).
fn report_class(dev: &Device) {
    let class = match dev.class {
        DeviceClass::MassStorage => super::device_class::Class::Storage,
        DeviceClass::Network => super::device_class::Class::Network,
        DeviceClass::Display => super::device_class::Class::Display,
        _ => return,
    };
    super::device_class::found(
        class,
        format_args!(
            "pci {:02x}:{:02x}.{} [{:04x}:{:04x}] subclass {:#04x}",
            dev.bus, dev.device, dev.function, dev.vendor_id, dev.device_id, dev.subclass
        ),
    );
}

/// Enumerate all PCI devices on the bus
///
/// Returns the total number of devices found.
pub fn enumerate() -> usize {
    log::info!("PCI: Starting bus enumeration...");

    let mut devices = Vec::new();
    let mut virtio_block_count = 0;
    let mut network_count = 0;

    // Use platform-specific bus range on ARM64 (Parallels faults on out-of-range buses)
    #[cfg(target_arch = "aarch64")]
    let (bus_start, bus_end) = (
        crate::platform_config::pci_bus_start(),
        crate::platform_config::pci_bus_end(),
    );
    #[cfg(not(target_arch = "aarch64"))]
    let (bus_start, bus_end) = (0u8, MAX_BUS);

    for bus in bus_start..=bus_end {
        for device in 0..MAX_DEVICE {
            // First check function 0
            if let Some(dev) = probe_device(bus, device, 0) {
                let is_multifunction = dev.multifunction;

                // Log ALL discovered devices for visibility
                log::info!(
                    "PCI: {:02x}:{:02x}.{} [{:04x}:{:04x}] {} {:?}/0x{:02x} IRQ={}",
                    dev.bus,
                    dev.device,
                    dev.function,
                    dev.vendor_id,
                    dev.device_id,
                    vendor_name(dev.vendor_id),
                    dev.class,
                    dev.subclass,
                    dev.interrupt_line
                );

                // Log BAR info for all devices with valid BARs
                for (i, bar) in dev.bars.iter().enumerate() {
                    if bar.is_valid() {
                        log::debug!(
                            "PCI:   BAR{}: addr={:#x} size={:#x} {}",
                            i,
                            bar.address,
                            bar.size,
                            if bar.is_io { "I/O" } else { "MMIO" }
                        );
                    }
                }

                report_class(&dev);

                // Track specific device types
                if dev.is_virtio_block() {
                    virtio_block_count += 1;
                }
                if dev.is_network() {
                    network_count += 1;
                    log::info!(
                        "PCI:   -> Network controller detected!{}",
                        if dev.is_virtio_net() {
                            " (VirtIO-net)"
                        } else {
                            ""
                        }
                    );
                    // Boot stage marker for E1000 detection
                    if dev.vendor_id == 0x8086 && dev.device_id == 0x100e {
                        log::info!("E1000 network device found");
                    }
                }

                devices.push(dev);

                // If multifunction, check other functions
                if is_multifunction {
                    for function in 1..MAX_FUNCTION {
                        if let Some(func_dev) = probe_device(bus, device, function) {
                            log::info!(
                                "PCI: {:02x}:{:02x}.{} [{:04x}:{:04x}] {} {:?}/0x{:02x} IRQ={}",
                                func_dev.bus,
                                func_dev.device,
                                func_dev.function,
                                func_dev.vendor_id,
                                func_dev.device_id,
                                vendor_name(func_dev.vendor_id),
                                func_dev.class,
                                func_dev.subclass,
                                func_dev.interrupt_line
                            );

                            report_class(&func_dev);

                            if func_dev.is_virtio_block() {
                                virtio_block_count += 1;
                            }
                            if func_dev.is_network() {
                                network_count += 1;
                                log::info!(
                                    "PCI:   -> Network controller detected!{}",
                                    if func_dev.is_virtio_net() {
                                        " (VirtIO-net)"
                                    } else {
                                        ""
                                    }
                                );
                                // Boot stage marker for E1000 detection
                                if func_dev.vendor_id == 0x8086 && func_dev.device_id == 0x100e {
                                    log::info!("E1000 network device found");
                                }
                            }
                            devices.push(func_dev);
                        }
                    }
                }
            }
        }
    }

    let device_count = devices.len();
    log::info!(
        "PCI: Enumeration complete. Found {} devices ({} VirtIO block, {} network)",
        device_count,
        virtio_block_count,
        network_count
    );

    // Store devices globally
    *PCI_DEVICES.lock() = Some(devices);
    PCI_INITIALIZED.store(true, core::sync::atomic::Ordering::Release);

    device_count
}

/// Assign MMIO addresses to PCI BARs that have no address yet.
///
/// On QEMU virt (ARM64), there is no firmware to assign BAR addresses.
/// This function walks all discovered devices and assigns addresses from
/// the PCI MMIO window for any BAR with address==0 but size>0.
///
/// Must be called after `enumerate()`.
#[cfg(target_arch = "aarch64")]
pub fn assign_bars() {
    let mmio_base = crate::platform_config::pci_mmio_base();
    let mmio_size = crate::platform_config::pci_mmio_size();
    if mmio_base == 0 || mmio_size == 0 {
        return;
    }

    // Start allocating from 0x10000000 + 0x01000000 to avoid conflicts with
    // VirtIO MMIO devices that QEMU places at 0x0a000000-0x0a003fff.
    // The PCI MMIO window is 0x10000000 - 0x3efeffff.
    let mut next_addr = mmio_base + 0x01000000; // 0x11000000

    let mut devices = PCI_DEVICES.lock();
    let Some(ref mut devs) = *devices else { return };

    for dev in devs.iter_mut() {
        for bar_idx in 0..6u8 {
            let bar = &mut dev.bars[bar_idx as usize];
            if bar.size > 0 && !bar.is_io && bar.address == 0 {
                // Align the allocation to the BAR size (PCI spec requirement)
                let align = bar.size;
                next_addr = (next_addr + align - 1) & !(align - 1);

                if next_addr + bar.size > mmio_base + mmio_size {
                    log::warn!("PCI: MMIO window exhausted, cannot assign BAR{} for {:02x}:{:02x}.{}",
                        bar_idx, dev.bus, dev.device, dev.function);
                    continue;
                }

                // Write the BAR address to PCI config space
                let offset = 0x10 + bar_idx * 4;
                let bar_value = next_addr as u32 | if bar.prefetchable { 0x08 } else { 0x00 }
                    | if bar.is_64bit { 0x04 } else { 0x00 };
                pci_write_config_dword(dev.bus, dev.device, dev.function, offset, bar_value);
                if bar.is_64bit {
                    pci_write_config_dword(dev.bus, dev.device, dev.function, offset + 4, (next_addr >> 32) as u32);
                }

                log::info!("PCI: Assigned BAR{} for {:02x}:{:02x}.{} -> {:#x} (size {:#x})",
                    bar_idx, dev.bus, dev.device, dev.function, next_addr, bar.size);

                bar.address = next_addr;
                next_addr += bar.size;
            }
        }

        // Enable memory space and bus mastering for devices with assigned BARs
        let has_mmio_bar = dev.bars.iter().any(|b| b.is_valid() && !b.is_io && b.address != 0);
        if has_mmio_bar {
            dev.enable_memory_space();
            dev.enable_bus_master();
        }
    }
}

/// Get a copy of all discovered PCI devices
pub fn get_devices() -> Option<Vec<Device>> {
    PCI_DEVICES.lock().clone()
}

/// Find a specific device by vendor and device ID
#[allow(dead_code)] // Part of public API, will be used by VirtIO driver
pub fn find_device(vendor_id: u16, device_id: u16) -> Option<Device> {
    let devices = PCI_DEVICES.lock();
    devices
        .as_ref()?
        .iter()
        .find(|d| d.vendor_id == vendor_id && d.device_id == device_id)
        .cloned()
}

/// Find a device by PCI class code, subclass, and programming interface.
pub fn find_by_class(class: DeviceClass, subclass: u8, prog_if: u8) -> Option<Device> {
    let devices = PCI_DEVICES.lock();
    devices
        .as_ref()?
        .iter()
        .find(|d| d.class == class && d.subclass == subclass && d.prog_if == prog_if)
        .cloned()
}

fn matching_devices(mut matches: impl FnMut(&Device) -> bool) -> Result<Vec<Device>, &'static str> {
    let devices = PCI_DEVICES.lock();
    let mut found = Vec::new();
    for device in devices.as_deref().unwrap_or_default() {
        if matches(device) {
            found.try_reserve(1).map_err(|_| "PCI device list allocation")?;
            found.push(device.clone());
        }
    }
    Ok(found)
}

/// Snapshot the VirtIO block devices.
pub fn find_virtio_block_devices() -> Result<Vec<Device>, &'static str> {
    matching_devices(Device::is_virtio_block)
}

/// Snapshot the VirtIO SCSI hosts.
#[cfg(target_arch = "x86_64")]
pub fn find_virtio_scsi_devices() -> Result<Vec<Device>, &'static str> {
    matching_devices(Device::is_virtio_scsi)
}

/// Snapshot the network controller devices.
#[allow(dead_code)] // Part of public API, will be used by network driver
pub fn find_network_devices() -> Result<Vec<Device>, &'static str> {
    matching_devices(Device::is_network)
}

/// Snapshot the VirtIO network devices.
#[allow(dead_code)] // Part of public API, will be used by VirtIO-net driver
pub fn find_virtio_net_devices() -> Result<Vec<Device>, &'static str> {
    matching_devices(Device::is_virtio_net)
}

// =============================================================================
// Enumerated-PCI-function fact dump (x86-64 only)
// =============================================================================

/// Print one fact line per enumerated PCI function, plus one total line.
///
/// Facts only. This function holds no expected-device set, prints no
/// PASS/FAIL verdict, logs nothing at ERROR level, and cannot redden a boot:
/// every field it emits is a transcription of a value `enumerate()` already
/// parsed out of live PCI config space (vendor/device from config dword
/// 0x00, subclass from 0x08, `interrupt_line` from 0x3C, BAR address and
/// size from `decode_bar()`). The `class=` field prints `Device::raw_class`,
/// the untouched config-dword-0x08 byte -- not `Device::class`, which is
/// `DeviceClass::from_u8(raw_class)` and therefore lossy: any class code
/// outside that enum's 18 explicit arms collapses to `DeviceClass::Unknown`
/// (discriminant `0xFF`), indistinguishable from a genuine `0xFF` byte.
/// `raw_class` has no such catch-all, so it stays byte-faithful for every
/// class code. The expectations live in the gate scripts --
/// `docker/qemu/run-x86-boot-tests.sh` and
/// `docker/qemu/run-x86-prod-profile-boot-test.sh` -- which derive the set of
/// devices to expect from their own QEMU `-device`/`-netdev` flag bytes and
/// assert against these lines.
/// claim-lint:ok: mechanical description of the function defined
/// immediately below in this file; the measured per-profile visibility is
/// in planning/green-program/bus/BUS-X86-ENUM-GATE-2026-09-04.md (#784).
///
/// Line shape, one per enumerated function, in enumeration order:
///
/// ```text
/// PCI_FN 00:03.0 1af4:1001 class=01/00 bar0=0xc040/0x40 irq=0x0b
/// ```
///
/// followed by exactly one
///
/// ```text
/// PCI_FN_TOTAL 9
/// ```
///
/// `bar0=` is BAR index 0's `address`/`size` verbatim (printed as `0x0/0x0`
/// for a BAR 0 whose decoded size is 0); `irq=` is the raw `interrupt_line`
/// config byte,
/// whose `0xff` value is the PCI "unknown / not connected" sentinel.
///
/// Printed with `serial_println!` (COM1). That path -- `serial::_print` in
/// `kernel/src/serial.rs`, a file whose only cfg is the crate-level
/// `#![cfg(target_arch = "x86_64")]` -- carries no feature gate and no log
/// level filter, so these lines appear in the zero-feature production
/// profile exactly as they do under `boot_tests,testing,external_test_bins`.
/// Both x86-64 gate scripts capture COM1 and COM2 to
/// `$OUTPUT_DIR/serial_user.txt` and `$OUTPUT_DIR/serial_kernel.txt` and
/// grep across `serial_*.txt`, so both read this stream.
///
/// Called from `drivers::init()` immediately after `pci::enumerate()`. Metal
/// xHCI defers the census until the driver publishes the measured BAR0. There
/// is no `assign_bars()` step to sequence after on this arch:
/// `pci::assign_bars()` is `#[cfg(target_arch = "aarch64")]` and its only
/// call site is the aarch64 arm of `drivers::init()`, so on x86-64 "after
/// enumeration" is also "after the last BAR value the kernel writes before
/// driver init".
#[cfg(target_arch = "x86_64")]
pub fn dump_enumerated_functions() {
    let devices = get_devices().unwrap_or_default();

    // Keep enumeration order and the terminal total line even when metal
    // xHCI has not yet measured its firmware-owned BAR.
    if !crate::drivers::fw_cfg::present()
        && devices
            .iter()
            .find(|dev| dev.raw_class == 0x0c && dev.subclass == 3 && dev.prog_if == 0x30)
            .is_some_and(|dev| dev.bars[0].size == 0)
    {
        return;
    }
    for dev in &devices {
        dump_function(dev);
    }

    crate::serial_println!("PCI_FN_TOTAL {}", devices.len());
}

/// Publish the metal driver's measured BAR instead of the probe's placeholder.
#[cfg(target_arch = "x86_64")]
pub fn publish_xhci_bar0(device: &Device, address: u64, size: u64) {
    let mut devices = PCI_DEVICES.lock();
    if let Some(dev) = devices.as_mut().and_then(|devices| {
        devices.iter_mut().find(|dev| {
            (dev.bus, dev.device, dev.function) == (device.bus, device.device, device.function)
        })
    }) {
        dev.bars[0].address = address;
        dev.bars[0].size = size;
    }
    drop(devices);
    dump_enumerated_functions();
}

#[cfg(target_arch = "x86_64")]
fn dump_function(dev: &Device) {
    let bar0 = &dev.bars[0];
    crate::serial_println!(
            "PCI_FN {:02x}:{:02x}.{} {:04x}:{:04x} class={:02x}/{:02x} bar0={:#x}/{:#x} irq={:#04x}",
            dev.bus,
            dev.device,
            dev.function,
            dev.vendor_id,
            dev.device_id,
            dev.raw_class,
            dev.subclass,
            bar0.address,
            bar0.size,
            dev.interrupt_line
    );
    if dev.class == DeviceClass::Display {
        dump_display(dev);
    }
}

/// Firmware-owned display resources, read without changing the display mode or
/// enabling DMA or interrupts. Subsystem IDs are the type-0 header's dword 0x2c
/// (PCI Local Bus 3.0, 6.2.4). Link fields are PCI Express Base Specification
/// 4.0 section 7.5.3, Link Capabilities (+0x0c) and Link Status (+0x12), bits 3:0 and 9:4.
#[cfg(target_arch = "x86_64")]
fn dump_display(dev: &Device) {
    let subsystem = pci_read_config_dword(dev.bus, dev.device, dev.function, 0x2c);
    crate::serial_println!(
        "PCI_DISPLAY {:02x}:{:02x}.{} subsystem={:04x}:{:04x} irq={:#04x} pin={} bars={}",
        dev.bus, dev.device, dev.function, subsystem as u16, (subsystem >> 16) as u16,
        dev.interrupt_line, dev.interrupt_pin, dev.bars.iter().filter(|bar| bar.is_valid()).count()
    );
    for (index, bar) in dev.bars.iter().enumerate().filter(|(_, bar)| bar.is_valid()) {
        crate::serial_println!(
            "PCI_DISPLAY_BAR {:02x}:{:02x}.{} index={} address={:#x} size={:#x} kind={} prefetch={} width={}",
            dev.bus, dev.device, dev.function, index, bar.address, bar.size,
            if bar.is_io { "io" } else { "mem" }, u8::from(bar.prefetchable),
            if bar.is_64bit { 64 } else { 32 }
        );
    }
    if let Some(offset) = dev.find_capability(0x10).filter(|offset| *offset <= 0xe8) {
        let cap = pci_read_config_dword(dev.bus, dev.device, dev.function, offset + 0x0c);
        let status = pci_read_config_word(dev.bus, dev.device, dev.function, offset + 0x12);
        crate::serial_println!(
            "PCI_DISPLAY_LINK {:02x}:{:02x}.{} cap={:#x} status={:#x} speed={} width={} max_speed={} max_width={}",
            dev.bus, dev.device, dev.function, cap, status,
            status & 0x0f, (status >> 4) & 0x3f, cap & 0x0f, (cap >> 4) & 0x3f
        );
    }
}
