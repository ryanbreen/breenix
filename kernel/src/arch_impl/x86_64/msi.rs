//! Message-signalled interrupts on x86-64, delivered through the local APIC.
//!
//! A PCI function with an MSI capability is given one vector from
//! `FIRST_VECTOR..FIRST_VECTOR + VECTORS` and programmed (PCI Local Bus
//! specification 3.0, 6.8.1) to write that vector to one processor's local
//! APIC. Each vector's IDT gate (`entry`) runs the driver's handler with no
//! lock and acknowledges the local APIC. This needs no knowledge of how the
//! platform wires INTx, which is why drivers on firmware other than QEMU's use
//! it (`irq::pci_intx_routing_known`).
//!
//! `enable_msix` does the same for a function with the MSI-X capability (6.8.2),
//! whose messages are in a table in one of its memory BARs: the first entry is
//! programmed and the others stay masked, so the driver gives its device the
//! entry number 0.
//!
//! Messages go to one processor, the one the I/O APIC routes go to
//! (`set_destination`), so device interrupts land on the same CPU either way.
use core::sync::atomic::{AtomicU32, AtomicUsize, Ordering};

use x86_64::structures::idt::InterruptStackFrame;

use crate::drivers::pci::{pci_read_config_word, pci_write_config_dword, pci_write_config_word, Device};

/// The first MSI vector, and how many there are. Above the I/O APIC's ISA
/// vectors (0x20-0x2f), below the system call gate (0x80).
pub const FIRST_VECTOR: u8 = 0x50;
pub const VECTORS: usize = 16;

/// Each vector's handler as a `fn()` address; 0 while the vector is free.
static HANDLERS: [AtomicUsize; VECTORS] = [const { AtomicUsize::new(0) }; VECTORS];
/// The function programmed with each vector: `bus << 16 | device << 11 |
/// function << 8 | capability offset`, or `NO_DEVICE`.
static DEVICES: [AtomicU32; VECTORS] = [const { AtomicU32::new(NO_DEVICE) }; VECTORS];
/// What /proc/interrupts says of each vector: what raises it, and for whom.
static LABELS: [spin::Once<(&'static str, &'static str)>; VECTORS] = [const { spin::Once::new() }; VECTORS];
const NO_DEVICE: u32 = u32::MAX;
/// The kernel address of the MSI-X table entry that raises each vector; 0 for
/// a vector raised by MSI, or by no function.
static MSIX_ENTRIES: [AtomicUsize; VECTORS] = [const { AtomicUsize::new(0) }; VECTORS];
/// The APIC id messages are addressed to; `NO_DESTINATION` until
/// `set_destination` accepts one, so no message is enabled before then.
static DESTINATION: AtomicU32 = AtomicU32::new(NO_DESTINATION);
const NO_DESTINATION: u32 = u32::MAX;

/// Processor id programmed as the physical destination for PCI MSI.
pub(crate) fn destination() -> Option<u32> {
    let id = DESTINATION.load(Ordering::Acquire);
    (id != NO_DESTINATION).then_some(id)
}

// MSI capability layout (PCI Local Bus 3.0, 6.8.1).
const CONTROL: u8 = 2;
const ADDRESS: u8 = 4;
const CONTROL_ENABLE: u16 = 1 << 0;
const CONTROL_MULTIPLE_ENABLE: u16 = 0b111 << 4;
const CONTROL_64BIT: u16 = 1 << 7;
const CONTROL_MASKABLE: u16 = 1 << 8;
// MSI-X capability and table entry layout (PCI Local Bus 3.0, 6.8.2).
const MSIX_ENABLE: u16 = 1 << 15;
const MSIX_FUNCTION_MASK: u16 = 1 << 14;
const MSIX_ENTRY_BYTES: usize = 16;
const MSIX_ENTRY_MASKED: u32 = 1;
const COMMAND: u8 = 0x04;
const COMMAND_INTX_DISABLE: u16 = 1 << 10;

/// Whether MSI can be used: the local APIC is active and the FADT does not
/// forbid it.
pub fn available() -> bool {
    super::apic::active() && super::platform::msi_allowed()
}

pub(super) fn label(index: usize) -> (&'static str, &'static str) {
    LABELS[index].get().copied().unwrap_or(("PCI-MSI", ""))
}

/// Reserve a local-APIC interrupt gate without programming a PCI function.
pub(super) fn reserve(handler: fn(), name: &'static str) -> Result<u8, &'static str> {
    let index = (0..VECTORS).find(|&index| HANDLERS[index]
        .compare_exchange(0, handler as usize, Ordering::AcqRel, Ordering::Relaxed).is_ok())
        .ok_or("no free local interrupt vector")?;
    LABELS[index].call_once(|| ("LAPIC", name));
    Ok(FIRST_VECTOR + index as u8)
}

/// A vector whose gate runs `handler`, as its index, and the message that
/// raises it.
fn take_vector(handler: fn()) -> Result<(usize, u32, u32), &'static str> {
    let index = (0..VECTORS)
        .find(|&index| {
            HANDLERS[index]
                .compare_exchange(0, handler as usize, Ordering::AcqRel, Ordering::Relaxed)
                .is_ok()
        })
        .ok_or("no free MSI vector")?;
    let destination = DESTINATION.load(Ordering::Acquire);
    let Some((address, data)) = super::msi_message::compose(FIRST_VECTOR + index as u8, destination) else {
        HANDLERS[index].store(0, Ordering::Release);
        return Err(if destination == NO_DESTINATION {
            "MSI has no destination processor"
        } else {
            "MSI destination APIC id does not fit the message"
        });
    };
    Ok((index, address, data))
}

fn disable_intx(device: &Device) {
    let (bus, slot, function) = (device.bus, device.device, device.function);
    let command = pci_read_config_word(bus, slot, function, COMMAND);
    pci_write_config_word(bus, slot, function, COMMAND, command | COMMAND_INTX_DISABLE);
}

/// The kernel address of `device`'s MSI-X table and its number of entries.
fn map_msix_table(device: &Device, capability: u8) -> Result<(usize, usize), &'static str> {
    let entries = usize::from(device.msix_table_size(capability));
    let (bar, offset) = device.msix_table_location(capability);
    let bar = device.bars.get(usize::from(bar))
        .filter(|bar| bar.is_valid() && !bar.is_io && bar.address != 0)
        .ok_or("the MSI-X table is in no memory BAR")?;
    let bytes = entries * MSIX_ENTRY_BYTES;
    if u64::from(offset) + bytes as u64 > bar.size {
        return Err("the MSI-X table does not fit its BAR");
    }
    let phys = bar.address + u64::from(offset);
    let in_page = (phys & 0xfff) as usize;
    let mapped = crate::memory::map_mmio(phys & !0xfff, in_page + bytes)?;
    Ok((mapped + in_page, entries))
}

/// Write the 32-bit field `field` of the MSI-X table entry at `entry`.
fn write_entry(entry: usize, field: usize, value: u32) {
    // SAFETY: `entry` is one of the entries `map_msix_table` mapped for good,
    // and `field` is below 4.
    unsafe { core::ptr::write_volatile((entry as *mut u32).add(field), value) }
}

/// Program the first entry of `device`'s MSI-X table to raise one vector whose
/// gate runs `handler`, keep the others masked, and turn INTx off. Returns the
/// vector. The driver tells the device which of its events use entry 0.
/// `name` is what /proc/interrupts calls it.
pub fn enable_msix(device: &Device, handler: fn(), name: &'static str) -> Result<u8, &'static str> {
    if !available() {
        return Err("MSI-X unavailable: no local APIC, or the FADT forbids it");
    }
    let capability = device.find_msix_capability().ok_or("no MSI-X capability")?;
    device.enable_memory_space();
    let (table, entries) = map_msix_table(device, capability)?;
    let (index, address, data) = take_vector(handler)?;
    LABELS[index].call_once(|| ("PCI-MSI-X", name));
    let (bus, slot, function) = (device.bus, device.device, device.function);
    // The function is masked as a whole while its table is written.
    let control = pci_read_config_word(bus, slot, function, capability + CONTROL);
    pci_write_config_word(bus, slot, function, capability + CONTROL, control | MSIX_ENABLE | MSIX_FUNCTION_MASK);
    for entry in (0..entries).map(|entry| table + entry * MSIX_ENTRY_BYTES) {
        write_entry(entry, 3, MSIX_ENTRY_MASKED);
    }
    write_entry(table, 0, address);
    write_entry(table, 1, 0);
    write_entry(table, 2, data);
    write_entry(table, 3, 0);
    disable_intx(device);
    MSIX_ENTRIES[index].store(table, Ordering::Release);
    pci_write_config_word(bus, slot, function, capability + CONTROL, (control | MSIX_ENABLE) & !MSIX_FUNCTION_MASK);
    Ok(FIRST_VECTOR + index as u8)
}

/// Program `device`'s MSI capability to raise one vector whose gate runs
/// `handler`, and turn its INTx off. Returns the vector. `name` is what
/// /proc/interrupts calls it.
pub fn enable(device: &Device, handler: fn(), name: &'static str) -> Result<u8, &'static str> {
    if !available() {
        return Err("MSI unavailable: no local APIC, or the FADT forbids it");
    }
    let capability = device.find_msi_capability().ok_or("no MSI capability")?;
    let (index, address, data) = take_vector(handler)?;
    LABELS[index].call_once(|| ("PCI-MSI", name));
    let (bus, slot, function) = (device.bus, device.device, device.function);
    let control = pci_read_config_word(bus, slot, function, capability + CONTROL);
    let wide = control & CONTROL_64BIT != 0;
    let data_at = capability + if wide { 12 } else { 8 };
    // Off while it is written, one message, then address, data and unmask.
    let off = control & !(CONTROL_ENABLE | CONTROL_MULTIPLE_ENABLE);
    pci_write_config_word(bus, slot, function, capability + CONTROL, off);
    pci_write_config_dword(bus, slot, function, capability + ADDRESS, address);
    if wide {
        pci_write_config_dword(bus, slot, function, capability + ADDRESS + 4, 0);
    }
    pci_write_config_word(bus, slot, function, data_at, data as u16);
    if control & CONTROL_MASKABLE != 0 {
        pci_write_config_dword(bus, slot, function, data_at + 4, 0);
    }
    disable_intx(device);
    DEVICES[index].store(
        (u32::from(bus) << 16) | (u32::from(slot) << 11) | (u32::from(function) << 8) | u32::from(capability),
        Ordering::Release,
    );
    pci_write_config_word(bus, slot, function, capability + CONTROL, off | CONTROL_ENABLE);
    Ok(FIRST_VECTOR + index as u8)
}

/// Address each programmed message, and later ones, to the processor with
/// APIC id `destination`. The message address is one 32-bit configuration
/// write, so a device cannot see half of it. An MSI-X entry is changed while it
/// is masked; a message due meanwhile is sent when it is unmasked. An id the
/// message cannot carry is refused, and the messages already programmed, and
/// those enabled later, keep the destination they had.
pub fn set_destination(destination: u32) -> Result<(), &'static str> {
    let Some((address, _)) = super::msi_message::compose(FIRST_VECTOR, destination) else {
        return Err("MSI destination APIC id does not fit the message");
    };
    DESTINATION.store(destination, Ordering::Release);
    for device in DEVICES.iter().map(|device| device.load(Ordering::Acquire)) {
        if device == NO_DEVICE {
            continue;
        }
        let (bus, slot, function) = ((device >> 16) as u8, ((device >> 11) & 0x1f) as u8, ((device >> 8) & 7) as u8);
        pci_write_config_dword(bus, slot, function, device as u8 + ADDRESS, address);
    }
    for entry in MSIX_ENTRIES.iter().map(|entry| entry.load(Ordering::Acquire)).filter(|&entry| entry != 0) {
        write_entry(entry, 3, MSIX_ENTRY_MASKED);
        write_entry(entry, 0, address);
        write_entry(entry, 3, 0);
    }
    Ok(())
}

#[inline(always)]
fn dispatch(index: usize, frame: &InterruptStackFrame) {
    let _trap_time = crate::task::thread::TrapTime::enter(frame.code_segment.0 & 3 == 3);
    crate::per_cpu::device_irq_begin();
    super::irq::note_message(index);
    let handler = HANDLERS[index].load(Ordering::Acquire);
    if handler != 0 {
        // SAFETY: a nonzero entry was stored from a `fn()` by `enable`.
        let handler: fn() = unsafe { core::mem::transmute(handler) };
        handler();
    }
    super::apic::eoi();
    crate::per_cpu::device_irq_end();
}

macro_rules! entries {
    ($($index:literal),*) => {
        /// The IDT gate for each MSI vector, in vector order.
        pub const ENTRIES: [extern "x86-interrupt" fn(InterruptStackFrame); VECTORS] = [$({
            extern "x86-interrupt" fn entry(frame: InterruptStackFrame) {
                dispatch($index, &frame);
            }
            entry
        }),*];
    };
}

entries!(0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15);
