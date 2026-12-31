//! VirtIO Network Device Driver for ARM64 (PCI Legacy Transport)
//!
//! Implements a network device driver using VirtIO legacy PCI transport.
//! On Parallels, the VirtIO network device (1af4:1000) is a legacy transitional
//! device that exposes registers via BAR0 memory-mapped I/O. Each that the machine
//! has is a port of its own, in the order of the bus.
//!
//! Legacy VirtIO PCI register layout (at BAR0):
//!   0x00: Device Features (read, 32-bit)
//!   0x04: Guest Features (write, 32-bit)
//!   0x08: Queue PFN (r/w, 32-bit)
//!   0x0C: Queue Size (read, 16-bit)
//!   0x0E: Queue Select (write, 16-bit)
//!   0x10: Queue Notify (write, 16-bit)
//!   0x12: Device Status (r/w, 8-bit)
//!   0x13: ISR Status (read, 8-bit)
//!   0x14+: Device config (MAC at 0x14-0x19, link status at 0x1a), which begins at
//!          0x18 while MSI-X is on (Virtio 1.2, 4.1.4.8)

use crate::drivers::pci;
use crate::net::interface::CARDS;
use core::ptr::{read_volatile, write_volatile};

#[path = "tx_hold.rs"]
mod tx_hold;
use core::sync::atomic::{fence, AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};
use spin::Once;

// Legacy VirtIO PCI register offsets (from BAR0)
const REG_DEVICE_FEATURES: usize = 0x00;
const REG_GUEST_FEATURES: usize = 0x04;
const REG_QUEUE_PFN: usize = 0x08;
const REG_QUEUE_SIZE: usize = 0x0C;
const REG_QUEUE_SELECT: usize = 0x0E;
const REG_QUEUE_NOTIFY: usize = 0x10;
const REG_DEVICE_STATUS: usize = 0x12;
const REG_ISR_STATUS: usize = 0x13;
const REG_DEVICE_CONFIG: usize = 0x14;

// VirtIO status bits
const STATUS_ACKNOWLEDGE: u8 = 1;
const STATUS_DRIVER: u8 = 2;
const STATUS_DRIVER_OK: u8 = 4;
const STATUS_FEATURES_OK: u8 = 8;

/// VIRTQ_AVAIL_F_NO_INTERRUPT in the available ring's flags: the driver asks for no
/// interrupt when a buffer is used (Virtio 1.1, 2.6.7). The device may still send one.
const AVAIL_F_NO_INTERRUPT: u16 = 1;

/// VirtIO network features
const FEATURE_MAC: u32 = 1 << 5;
const FEATURE_STATUS: u32 = 1 << 16;
/// The link status in the device configuration, and its bit for a link (5.1.4).
const CONFIG_STATUS: usize = 6;
const STATUS_LINK_UP: u16 = 1;

/// Maximum packet size (MTU + headers)
pub const MAX_PACKET_SIZE: usize = 1514;

/// VirtIO network header — 10 bytes for legacy without MRG_RXBUF
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VirtioNetHdr {
    flags: u8,
    gso_type: u8,
    hdr_len: u16,
    gso_size: u16,
    csum_start: u16,
    csum_offset: u16,
}

/// Virtqueue descriptor
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VirtqDesc {
    addr: u64,
    len: u32,
    flags: u16,
    next: u16,
}

const DESC_F_WRITE: u16 = 2;

/// Legacy VirtIO queue size — must match what the device reports.
/// Parallels reports 256; the driver can't change it on legacy transport.
const VIRTQ_SIZE: usize = 256;

/// Available ring
#[repr(C)]
struct VirtqAvail {
    /// The interrupt handler and the receive drain write it from different processors.
    flags: AtomicU16,
    idx: u16,
    ring: [u16; VIRTQ_SIZE],
}

/// Used ring element
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct VirtqUsedElem {
    id: u32,
    len: u32,
}

/// Used ring
#[repr(C)]
struct VirtqUsed {
    flags: u16,
    idx: u16,
    ring: [VirtqUsedElem; VIRTQ_SIZE],
}

/// Static queue memory — must be aligned to 4KB for VirtIO legacy.
/// Layout per VirtIO 0.9.5 legacy spec:
///   Descriptor table: VIRTQ_SIZE × 16 = 4096 bytes
///   Available ring:   4 + 2×VIRTQ_SIZE = 516 bytes
///   Padding to next 4096 boundary: 3580 bytes
///   Used ring:        4 + 8×VIRTQ_SIZE = 2052 bytes
#[repr(C, align(4096))]
struct QueueMemory {
    desc: [VirtqDesc; VIRTQ_SIZE],
    avail: VirtqAvail,
    _padding: [u8; 8192 - 4096 - (4 + 2 * VIRTQ_SIZE)],
    used: VirtqUsed,
}

/// RX buffer with header
#[repr(C, align(16))]
struct RxBuffer {
    hdr: VirtioNetHdr,
    data: [u8; MAX_PACKET_SIZE],
}

/// TX buffer with header
#[repr(C, align(16))]
#[derive(Clone, Copy)]
struct TxBuffer {
    hdr: VirtioNetHdr,
    data: [u8; MAX_PACKET_SIZE],
}

const PCI_TX_POOL_SIZE: usize = 16;
const EMPTY_PCI_TX_BUFFER: TxBuffer = TxBuffer {
    hdr: VirtioNetHdr {
        flags: 0,
        gso_type: 0,
        hdr_len: 0,
        gso_size: 0,
        csum_start: 0,
        csum_offset: 0,
    },
    data: [0; MAX_PACKET_SIZE],
};

const EMPTY_QUEUE: QueueMemory = QueueMemory {
    desc: [VirtqDesc { addr: 0, len: 0, flags: 0, next: 0 }; VIRTQ_SIZE],
    avail: VirtqAvail { flags: AtomicU16::new(0), idx: 0, ring: [0; VIRTQ_SIZE] },
    _padding: [0; 8192 - 4096 - (4 + 2 * VIRTQ_SIZE)],
    used: VirtqUsed { flags: 0, idx: 0, ring: [VirtqUsedElem { id: 0, len: 0 }; VIRTQ_SIZE] },
};
const EMPTY_RX_BUFFER: RxBuffer = RxBuffer { hdr: EMPTY_PCI_TX_BUFFER.hdr, data: [0; MAX_PACKET_SIZE] };

/// Receive buffers of one device.
const RX_BUFFERS: usize = 4;

// The memory of each device, by its number.
static mut PCI_RX_QUEUES: [QueueMemory; CARDS] = [EMPTY_QUEUE; CARDS];
static mut PCI_TX_QUEUES: [QueueMemory; CARDS] = [EMPTY_QUEUE; CARDS];
static mut PCI_RX_BUFFERS: [[RxBuffer; RX_BUFFERS]; CARDS] = [const { [EMPTY_RX_BUFFER; RX_BUFFERS] }; CARDS];
static mut PCI_TX_BUFFERS: [[TxBuffer; PCI_TX_POOL_SIZE]; CARDS] = [[EMPTY_PCI_TX_BUFFER; PCI_TX_POOL_SIZE]; CARDS];

/// The entry of `unit` in one of the arrays above.
fn of_unit<T>(array: *mut [T; CARDS], unit: usize) -> *mut T {
    debug_assert!(unit < CARDS);
    array.cast::<T>().wrapping_add(unit)
}

fn rx_queue(unit: usize) -> *mut QueueMemory {
    of_unit(&raw mut PCI_RX_QUEUES, unit)
}

fn tx_queue(unit: usize) -> *mut QueueMemory {
    of_unit(&raw mut PCI_TX_QUEUES, unit)
}

/// What the driver keeps of one device beside that memory.
struct Unit {
    /// What does not change once the device is set up, and is set last.
    state: Once<NetPciState>,
    /// The INTID of its interrupt, 0 without one.
    irq: AtomicU32,
    tx_in_flight: [AtomicBool; PCI_TX_POOL_SIZE],
    tx_avail_head: AtomicU16,
    /// How far the used rings have been read. Only the context that drains receive
    /// moves them (`net::process_rx_budgeted`), and any other may read them: the
    /// check after interrupts were asked for again, and the diagnostics.
    rx_last_used: AtomicU16,
    tx_last_used: AtomicU16,
    /// TX slots filled while the RX ring is being consumed, which this device
    /// drops if they are published then (`tx_hold`). The same lock orders each
    /// publish to the TX avail ring.
    tx_hold: crate::irq_safe_mutex::IrqSafeMutex<tx_hold::TxHold<PCI_TX_POOL_SIZE>>,
}

static UNITS: [Unit; CARDS] = [const {
    Unit {
        state: Once::new(),
        irq: AtomicU32::new(0),
        tx_in_flight: [const { AtomicBool::new(false) }; PCI_TX_POOL_SIZE],
        tx_avail_head: AtomicU16::new(0),
        rx_last_used: AtomicU16::new(0),
        tx_last_used: AtomicU16::new(0),
        tx_hold: crate::irq_safe_mutex::IrqSafeMutex::new(tx_hold::TxHold::new()),
    }
}; CARDS];

fn state(unit: usize) -> Option<&'static NetPciState> {
    UNITS.get(unit)?.state.get()
}

// Of the first device alone.
static RX_REARM_SAMPLE_SEQ: AtomicU64 = AtomicU64::new(0);
static RX_REARM_SAMPLES: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
static RX_SOFTIRQ_ENTRY_SAMPLE: AtomicU64 = AtomicU64::new(0);
static RX_SOFTIRQ_EXIT_SAMPLE: AtomicU64 = AtomicU64::new(0);

/// HHDM base for physical-to-virtual translation
const HHDM_BASE: u64 = 0xFFFF_0000_0000_0000;

/// Network device state
struct NetPciState {
    /// BAR0 virtual address (HHDM-mapped)
    bar0_virt: u64,
    mac: [u8; 6],
    device_features: u32,
    guest_features: u32,
    rx_queue_pfn: u32,
    tx_queue_pfn: u32,
    rx_queue_size: u16,
    tx_queue_size: u16,
    /// Where the device configuration begins.
    config: usize,
}

/// Non-hot-path virtio-net queue/register diagnostics for procfs snapshots.
pub struct NetPciDiagSnapshot {
    pub device_status: u8,
    pub isr_status: u8,
    pub device_features: u32,
    pub guest_features: u32,
    pub rx_queue_pfn: u32,
    pub tx_queue_pfn: u32,
    pub rx_queue_size: u16,
    pub tx_queue_size: u16,
    pub rx_queue_align: u32,
    pub rx_queue_vector: u16,
    pub tx_queue_vector: u16,
    pub rx_avail_flags: u16,
    pub rx_avail_idx: u16,
    pub rx_used_flags: u16,
    pub rx_used_idx: u16,
    pub rx_last_used_idx: u16,
    pub rx_posted_gap: u16,
    pub rx_desc0_addr: u64,
    pub rx_desc0_len: u32,
    pub rx_desc0_flags: u16,
    pub rx_desc1_addr: u64,
    pub rx_desc1_len: u32,
    pub rx_desc1_flags: u16,
    pub rx_desc2_addr: u64,
    pub rx_desc2_len: u32,
    pub rx_desc2_flags: u16,
    pub rx_desc3_addr: u64,
    pub rx_desc3_len: u32,
    pub rx_desc3_flags: u16,
    pub rx_ring0: u16,
    pub rx_ring1: u16,
    pub rx_ring2: u16,
    pub rx_ring3: u16,
    pub rx_rearm_sample_seq: u64,
    pub rx_rearm_samples: [u64; 4],
    pub rx_softirq_entry_sample: u64,
    pub rx_softirq_exit_sample: u64,
}

pub struct ManualGicv2mDiagSnapshot {
    pub done: bool,
    pub irq: u32,
    pub doorbell_phys: u64,
    pub before_pend: u32,
    pub after_write_pend: u32,
    pub after_wait_pend: u32,
    pub ack_before: u64,
    pub ack_after: u64,
    pub msi_before: u32,
    pub msi_after: u32,
}

static NET_PCI_MSI_COUNT: AtomicU32 = AtomicU32::new(0);
static MANUAL_GICV2M_TEST_DONE: AtomicBool = AtomicBool::new(false);
static MANUAL_GICV2M_TEST_IRQ: AtomicU32 = AtomicU32::new(0);
static MANUAL_GICV2M_TEST_DOORBELL: AtomicU64 = AtomicU64::new(0);
static MANUAL_GICV2M_TEST_BEFORE_PEND: AtomicU32 = AtomicU32::new(0);
static MANUAL_GICV2M_TEST_AFTER_WRITE_PEND: AtomicU32 = AtomicU32::new(0);
static MANUAL_GICV2M_TEST_AFTER_WAIT_PEND: AtomicU32 = AtomicU32::new(0);
static MANUAL_GICV2M_TEST_ACK_BEFORE: AtomicU64 = AtomicU64::new(0);
static MANUAL_GICV2M_TEST_ACK_AFTER: AtomicU64 = AtomicU64::new(0);
static MANUAL_GICV2M_TEST_MSI_BEFORE: AtomicU32 = AtomicU32::new(0);
static MANUAL_GICV2M_TEST_MSI_AFTER: AtomicU32 = AtomicU32::new(0);

// Legacy register access helpers
#[inline(always)]
fn reg_read_u8(bar0: u64, offset: usize) -> u8 {
    unsafe { read_volatile((bar0 + offset as u64) as *const u8) }
}

#[inline(always)]
fn reg_write_u8(bar0: u64, offset: usize, val: u8) {
    unsafe { write_volatile((bar0 + offset as u64) as *mut u8, val) }
}

#[inline(always)]
fn reg_read_u16(bar0: u64, offset: usize) -> u16 {
    unsafe { read_volatile((bar0 + offset as u64) as *const u16) }
}

#[inline(always)]
fn reg_write_u16(bar0: u64, offset: usize, val: u16) {
    unsafe { write_volatile((bar0 + offset as u64) as *mut u16, val) }
}

#[inline(always)]
fn reg_read_u32(bar0: u64, offset: usize) -> u32 {
    unsafe { read_volatile((bar0 + offset as u64) as *const u32) }
}

#[inline(always)]
fn reg_write_u32(bar0: u64, offset: usize, val: u32) {
    unsafe { write_volatile((bar0 + offset as u64) as *mut u32, val) }
}

/// The GIC INTID of the device's interrupt, if MSI is enabled.
pub fn get_irq(unit: usize) -> Option<u32> {
    Some(UNITS.get(unit)?.irq.load(Ordering::Acquire)).filter(|irq| *irq != 0)
}

/// VirtIO legacy MSI-X register offsets (present when MSI-X is enabled at PCI level).
/// These replace the device config at BAR0+0x14; device config shifts to 0x18.
const MSIX_CONFIG_VECTOR: usize = 0x14;
const MSIX_QUEUE_VECTOR: usize = 0x16;
const MSIX_DEVICE_CONFIG: usize = 0x18;

fn log_rx_queue_activation_readback(stage: &str, unit: usize, bar0_virt: u64) {
    reg_write_u16(bar0_virt, REG_QUEUE_SELECT, 0);
    let pfn = reg_read_u32(bar0_virt, REG_QUEUE_PFN);
    let size = reg_read_u16(bar0_virt, REG_QUEUE_SIZE);
    let vector = reg_read_u16(bar0_virt, MSIX_QUEUE_VECTOR);
    let status = reg_read_u8(bar0_virt, REG_DEVICE_STATUS);
    let isr = reg_read_u8(bar0_virt, REG_ISR_STATUS);
    let (avail_flags, avail_idx, used_idx) = unsafe {
        let q = rx_queue(unit);
        (
            (*q).avail.flags.load(Ordering::Relaxed),
            read_volatile(&(*q).avail.idx),
            read_volatile(&(*q).used.idx),
        )
    };

    crate::serial_println!(
        "[virtio-net-pci] RX queue activation stage={} transport=legacy pfn={:#x} size={} vector={:#x} status={:#x} isr={:#x} avail_flags={:#x} avail_idx={} used_idx={}",
        stage,
        pfn,
        size,
        vector,
        status,
        isr,
        avail_flags,
        avail_idx,
        used_idx
    );
}

fn log_rx_init_window(stage: &str, unit: usize, bar0_virt: u64) {
    reg_write_u16(bar0_virt, REG_QUEUE_SELECT, 0);
    let pfn = reg_read_u32(bar0_virt, REG_QUEUE_PFN);
    let vector = reg_read_u16(bar0_virt, MSIX_QUEUE_VECTOR);
    let status = reg_read_u8(bar0_virt, REG_DEVICE_STATUS);
    let (avail_flags, avail_idx, used_flags, used_idx) = unsafe {
        let q = rx_queue(unit);
        (
            (*q).avail.flags.load(Ordering::Relaxed),
            read_volatile(&(*q).avail.idx),
            read_volatile(&(*q).used.flags),
            read_volatile(&(*q).used.idx),
        )
    };

    crate::serial_println!(
        "[virtio-net-pci] RX init window stage={} pfn={:#x} vector={:#x} status={:#x} avail_flags={:#x} avail_idx={} used_flags={:#x} used_idx={}",
        stage,
        pfn,
        vector,
        status,
        avail_flags,
        avail_idx,
        used_flags,
        used_idx
    );
}

/// Resolve a GICv2m doorbell address. Returns the MSI_SETSPI_NS physical address.
fn resolve_gicv2m_doorbell() -> Option<u64> {
    const PARALLELS_GICV2M_BASE: u64 = 0x0225_0000;
    let gicv2m_base = crate::platform_config::gicv2m_base_phys();
    let base = if gicv2m_base != 0 {
        gicv2m_base
    } else if crate::platform_config::probe_gicv2m(PARALLELS_GICV2M_BASE) {
        PARALLELS_GICV2M_BASE
    } else {
        return None;
    };
    Some(base + 0x40)
}

#[cfg(target_arch = "aarch64")]
fn trace_msix_programming(
    pci_dev: &crate::drivers::pci::Device,
    msix_cap: u8,
    doorbell: u64,
    spi: u32,
    table_size: u16,
    cfg_rb: u16,
    rx_rb: u16,
) {
    let (bar_index, table_offset) = pci_dev.msix_table_location(msix_cap);
    let msg_ctrl =
        pci::pci_read_config_word(pci_dev.bus, pci_dev.device, pci_dev.function, msix_cap + 2);
    let command = pci::pci_read_config_word(pci_dev.bus, pci_dev.device, pci_dev.function, 0x04);

    crate::serial_println!(
        "[virtio-net-pci] MSI-X diag: cap={:#x} table_bar={} table_off={:#x} doorbell={:#x} spi={} vectors={} msg_ctrl={:#x} command={:#x} cfg_vec={:#x} rx_vec={:#x}",
        msix_cap,
        bar_index,
        table_offset,
        doorbell,
        spi,
        table_size,
        msg_ctrl,
        command,
        cfg_rb,
        rx_rb
    );

    if bar_index as usize >= pci_dev.bars.len() || !pci_dev.bars[bar_index as usize].is_valid() {
        crate::serial_println!(
            "[virtio-net-pci] MSI-X diag: invalid table BAR {}",
            bar_index
        );
        return;
    }

    let bar_base = pci_dev.bars[bar_index as usize].address;
    let virt_base = crate::arch_impl::aarch64::constants::HHDM_BASE + bar_base;
    let entries_to_dump = core::cmp::min(table_size, 3);
    for vector in 0..entries_to_dump {
        let entry_addr = virt_base + table_offset as u64 + (vector as u64 * 16);
        let addr_lo = unsafe { read_volatile(entry_addr as *const u32) };
        let addr_hi = unsafe { read_volatile((entry_addr + 4) as *const u32) };
        let data = unsafe { read_volatile((entry_addr + 8) as *const u32) };
        let vector_ctrl = unsafe { read_volatile((entry_addr + 12) as *const u32) };
        crate::serial_println!(
            "[virtio-net-pci] MSI-X entry{}: addr_hi={:#x} addr_lo={:#x} data={:#x} vector_ctrl={:#x}",
            vector,
            addr_hi,
            addr_lo,
            data,
            vector_ctrl
        );
    }
}

/// Set up PCI MSI or MSI-X delivery for the VirtIO network device through GICv2m.
/// Returns where the device configuration begins afterwards.
fn setup_net_pci_msi(unit: usize, pci_dev: &crate::drivers::pci::Device, bar0_virt: u64) -> usize {
    use crate::arch_impl::aarch64::gic;

    pci_dev.dump_capabilities();

    // Try plain MSI first (some VirtIO devices have this)
    if let Some(cap_offset) = pci_dev.find_msi_capability() {
        crate::serial_println!(
            "[virtio-net-pci] Found MSI capability at offset {:#x}",
            cap_offset
        );
        if let Some(doorbell) = resolve_gicv2m_doorbell() {
            let spi = crate::platform_config::allocate_msi_spi();
            if spi != 0 {
                pci_dev.configure_msi(cap_offset, doorbell as u32, spi as u16);
                gic::configure_spi_edge_triggered(spi);
                UNITS[unit].irq.store(spi, Ordering::Relaxed);
                gic::enable_spi(spi);
                crate::serial_println!(
                    "[virtio-net-pci] MSI enabled: SPI {} doorbell={:#x}",
                    spi,
                    doorbell
                );
                return REG_DEVICE_CONFIG;
            }
        }
        crate::serial_println!("[virtio-net-pci] MSI setup failed — trying MSI-X");
    }

    // Try MSI-X (Parallels VirtIO net PCI 1af4:1000 has MSI-X with 3 vectors)
    let msix_cap = match pci_dev.find_msix_capability() {
        Some(cap) => cap,
        None => {
            crate::serial_println!(
                "[virtio-net-pci] No MSI or MSI-X capability — polling fallback"
            );
            return REG_DEVICE_CONFIG;
        }
    };

    let table_size = pci_dev.msix_table_size(msix_cap);
    crate::serial_println!(
        "[virtio-net-pci] MSI-X cap at {:#x}: {} vectors",
        msix_cap,
        table_size
    );

    let doorbell = match resolve_gicv2m_doorbell() {
        Some(d) => d,
        None => {
            crate::serial_println!("[virtio-net-pci] GICv2m not available — polling fallback");
            return REG_DEVICE_CONFIG;
        }
    };

    let spi = crate::platform_config::allocate_msi_spi();
    if spi == 0 {
        crate::serial_println!("[virtio-net-pci] Failed to allocate MSI SPI — polling fallback");
        return REG_DEVICE_CONFIG;
    }

    // Program all MSI-X table entries with the same SPI (single-vector mode).
    for v in 0..table_size {
        pci_dev.configure_msix_entry(msix_cap, v, doorbell, spi);
    }

    gic::configure_spi_edge_triggered(spi);
    // Store IRQ but do NOT enable the SPI yet. The SPI is enabled by
    // enable_msi_spi() after init_common() completes its synchronous
    // ARP/ICMP polling. This avoids the GICv2m level-triggered SPI storm
    // during init (the device fires MSIs for ARP replies, and the level
    // stays asserted through EOI).
    UNITS[unit].irq.store(spi, Ordering::Release);

    // Enable MSI-X at PCI level and disable legacy INTx
    pci_dev.enable_msix(msix_cap);
    pci_dev.disable_intx();

    // Assign VirtIO-level MSI-X vectors.
    // Config change → no interrupt (0xFFFF). Avoids spurious config-change
    // MSIs that could cause an interrupt storm unrelated to packet RX.
    reg_write_u16(bar0_virt, MSIX_CONFIG_VECTOR, 0xFFFF);
    let cfg_rb = reg_read_u16(bar0_virt, MSIX_CONFIG_VECTOR);

    // RX queue (0) → vector 0
    reg_write_u16(bar0_virt, REG_QUEUE_SELECT, 0);
    reg_write_u16(bar0_virt, MSIX_QUEUE_VECTOR, 0);
    let rx_rb = reg_read_u16(bar0_virt, MSIX_QUEUE_VECTOR);

    // TX queue (1) → no interrupt
    reg_write_u16(bar0_virt, REG_QUEUE_SELECT, 1);
    reg_write_u16(bar0_virt, MSIX_QUEUE_VECTOR, 0xFFFF);

    crate::serial_println!(
        "[virtio-net-pci] MSI-X vector assignments: cfg={:#x} rx={:#x}",
        cfg_rb,
        rx_rb
    );
    log_rx_queue_activation_readback("after_msix_vector", unit, bar0_virt);
    #[cfg(target_arch = "aarch64")]
    trace_msix_programming(pci_dev, msix_cap, doorbell, spi, table_size, cfg_rb, rx_rb);

    // Only RX vector must succeed; config vector is intentionally 0xFFFF
    if rx_rb == 0xFFFF {
        crate::serial_println!(
            "[virtio-net-pci] MSI-X: device rejected RX vector — polling fallback"
        );
        pci_dev.disable_msix(msix_cap);
        pci_dev.enable_intx();
        UNITS[unit].irq.store(0, Ordering::Relaxed);
        return REG_DEVICE_CONFIG;
    }

    crate::serial_println!(
        "[virtio-net-pci] MSI-X enabled: SPI {} doorbell={:#x} vectors={}",
        spi,
        doorbell,
        table_size
    );
    MSIX_DEVICE_CONFIG
}

/// Find the VirtIO network devices with the PCI legacy transport and set them up. An
/// error is why the first that failed did, when none is.
pub fn init() -> Result<(), &'static str> {
    crate::serial_println!("[virtio-net-pci] Searching for VirtIO network device on PCI bus...");

    let net_devices = pci::find_virtio_net_devices()?;
    let mut failed = None;
    for pci_dev in &net_devices {
        let unit = count();
        if unit == CARDS {
            break;
        }
        if let Err(error) = init_device(unit, pci_dev) {
            crate::serial_println!("[virtio-net-pci] Not set up: {}", error);
            failed = failed.or(Some(error));
        }
    }
    if count() != 0 { Ok(()) } else { Err(failed.unwrap_or("No VirtIO network PCI device found")) }
}

fn init_device(unit: usize, pci_dev: &pci::Device) -> Result<(), &'static str> {
    crate::serial_println!(
        "[virtio-net-pci] Found at {:02x}:{:02x}.{} [{:04x}:{:04x}]",
        pci_dev.bus,
        pci_dev.device,
        pci_dev.function,
        pci_dev.vendor_id,
        pci_dev.device_id
    );

    // Get BAR0 physical address
    let bar0 = &pci_dev.bars[0];
    if !bar0.is_valid() || bar0.is_io {
        return Err("BAR0 not valid or is I/O port (need MMIO)");
    }

    let bar0_phys = bar0.address;
    let bar0_virt = HHDM_BASE + bar0_phys;
    crate::serial_println!(
        "[virtio-net-pci] BAR0: phys={:#x} virt={:#x} size={}",
        bar0_phys,
        bar0_virt,
        bar0.size
    );

    // Enable PCI memory space and bus mastering
    pci_dev.enable_memory_space();
    pci_dev.enable_bus_master();

    // VirtIO legacy initialization sequence
    // Step 1: Reset
    reg_write_u8(bar0_virt, REG_DEVICE_STATUS, 0);
    for _ in 0..10_000 {
        if reg_read_u8(bar0_virt, REG_DEVICE_STATUS) == 0 {
            break;
        }
        core::hint::spin_loop();
    }

    // Step 2: ACKNOWLEDGE
    reg_write_u8(bar0_virt, REG_DEVICE_STATUS, STATUS_ACKNOWLEDGE);

    // Step 3: DRIVER
    reg_write_u8(
        bar0_virt,
        REG_DEVICE_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER,
    );

    // Step 4: Negotiate features
    let device_features = reg_read_u32(bar0_virt, REG_DEVICE_FEATURES);
    crate::serial_println!(
        "[virtio-net-pci] Device features: {:#010x}",
        device_features
    );
    let guest_features = device_features & (FEATURE_MAC | FEATURE_STATUS);
    reg_write_u32(bar0_virt, REG_GUEST_FEATURES, guest_features);

    // Step 5: FEATURES_OK (for transitional devices that support it)
    reg_write_u8(
        bar0_virt,
        REG_DEVICE_STATUS,
        STATUS_ACKNOWLEDGE | STATUS_DRIVER | STATUS_FEATURES_OK,
    );
    let status = reg_read_u8(bar0_virt, REG_DEVICE_STATUS);
    if (status & STATUS_FEATURES_OK) == 0 {
        // Legacy-only device doesn't support FEATURES_OK — proceed without it
        crate::serial_println!(
            "[virtio-net-pci] FEATURES_OK not supported (pure legacy), continuing"
        );
        reg_write_u8(
            bar0_virt,
            REG_DEVICE_STATUS,
            STATUS_ACKNOWLEDGE | STATUS_DRIVER,
        );
    }

    // Read MAC address from device config (offset 0x14)
    let mac = if guest_features & FEATURE_MAC != 0 {
        core::array::from_fn(|at| reg_read_u8(bar0_virt, REG_DEVICE_CONFIG + at))
    } else {
        // A locally administered address (5.1.4.2), another for each device.
        [0x02, 0x42, 0x52, 0x4e, 0x58, 0x11 + unit as u8]
    };
    crate::serial_println!(
        "[virtio-net-pci] MAC: {:02x}:{:02x}:{:02x}:{:02x}:{:02x}:{:02x}",
        mac[0],
        mac[1],
        mac[2],
        mac[3],
        mac[4],
        mac[5]
    );

    // Set up RX queue (queue 0)
    let (rx_queue_size, rx_queue_pfn) =
        setup_legacy_queue(unit, bar0_virt, 0, rx_queue(unit) as u64)?;
    log_rx_queue_activation_readback("after_rx_pfn", unit, bar0_virt);

    // Set up TX queue (queue 1)
    let (tx_queue_size, tx_queue_pfn) =
        setup_legacy_queue(unit, bar0_virt, 1, tx_queue(unit) as u64)?;

    let config = setup_net_pci_msi(unit, pci_dev, bar0_virt);

    // DRIVER_OK
    let cur_status = reg_read_u8(bar0_virt, REG_DEVICE_STATUS);
    log_rx_init_window("before_driver_ok", unit, bar0_virt);
    reg_write_u8(bar0_virt, REG_DEVICE_STATUS, cur_status | STATUS_DRIVER_OK);
    log_rx_init_window("after_driver_ok", unit, bar0_virt);
    log_rx_queue_activation_readback("after_driver_ok", unit, bar0_virt);

    // Post initial RX buffers
    post_rx_buffers(unit, bar0_virt);
    log_rx_queue_activation_readback("after_rx_notify", unit, bar0_virt);

    UNITS[unit].state.call_once(|| NetPciState {
        bar0_virt,
        mac,
        device_features,
        guest_features,
        rx_queue_pfn,
        tx_queue_pfn,
        rx_queue_size,
        tx_queue_size,
        config,
    });
    pci_dev.claim("virtio-net");
    crate::serial_println!("[virtio-net-pci] Network device initialized successfully");
    Ok(())
}

fn setup_legacy_queue(
    unit: usize,
    bar0_virt: u64,
    queue_idx: u16,
    queue_virt_addr: u64,
) -> Result<(u16, u32), &'static str> {
    // Select queue
    reg_write_u16(bar0_virt, REG_QUEUE_SELECT, queue_idx);

    // Read max queue size
    let queue_max = reg_read_u16(bar0_virt, REG_QUEUE_SIZE);
    crate::serial_println!(
        "[virtio-net-pci] Queue {} max size: {}",
        queue_idx,
        queue_max
    );

    if queue_max == 0 {
        return Err("Queue size is 0");
    }

    // Initialize descriptor chain
    unsafe {
        let q = queue_virt_addr as *mut QueueMemory;
        for i in 0..(VIRTQ_SIZE - 1) {
            (*q).desc[i].next = (i + 1) as u16;
        }
        (*q).desc[VIRTQ_SIZE - 1].next = 0;
        (*q).avail.flags.store(0, Ordering::Relaxed);
        (*q).avail.idx = 0;
        (*q).used.flags = 0;
        (*q).used.idx = 0;
    }
    if queue_idx == 0 {
        log_rx_init_window("after_rx_ring_zero", unit, bar0_virt);
    }

    // Legacy VirtIO: set queue PFN (physical page frame number)
    let queue_phys = crate::memory::dma::bus_of(queue_virt_addr);
    let queue_pfn = crate::memory::dma::queue_page_number(queue_phys)?;
    reg_write_u32(bar0_virt, REG_QUEUE_PFN, queue_pfn);

    crate::serial_println!(
        "[virtio-net-pci] Queue {} PFN={:#x} (phys={:#x})",
        queue_idx,
        queue_pfn,
        queue_phys
    );
    if queue_idx == 0 {
        log_rx_init_window("after_rx_pfn_window", unit, bar0_virt);
    }

    Ok((queue_max, queue_pfn))
}

fn claim_tx_slot(unit: &Unit) -> Option<usize> {
    unit.tx_in_flight.iter().position(|slot| {
        slot.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed).is_ok()
    })
}

/// One of a device's RX buffers.
fn rx_buffer(unit: usize, idx: usize) -> Option<*mut RxBuffer> {
    let buffers = of_unit(&raw mut PCI_RX_BUFFERS, unit).cast::<RxBuffer>();
    (idx < RX_BUFFERS).then(|| buffers.wrapping_add(idx))
}

/// Get the data portion of an RX buffer by index
fn rx_buffer_data(unit: usize, idx: usize) -> Option<&'static [u8]> {
    // SAFETY: a static buffer that the device gave back, and which only
    // `recycle_rx_buffers` gives it again.
    rx_buffer(unit, idx).map(|buffer| unsafe { &(&raw const (*buffer).data).as_ref().unwrap()[..] })
}

/// Post RX buffers to the device for receiving packets
fn post_rx_buffers(unit: usize, bar0_virt: u64) {
    unsafe {
        let q = rx_queue(unit);

        for i in 0..RX_BUFFERS {
            let buf_phys = rx_buffer(unit, i).map_or(0, |buffer| crate::memory::dma::bus_of(buffer as u64));
            let buf_len = (core::mem::size_of::<VirtioNetHdr>() + MAX_PACKET_SIZE) as u32;

            (*q).desc[i] = VirtqDesc {
                addr: buf_phys,
                len: buf_len,
                flags: DESC_F_WRITE,
                next: 0,
            };

            (*q).avail.ring[i] = i as u16;
            match i {
                0 => log_rx_init_window("after_rx_desc0", unit, bar0_virt),
                1 => log_rx_init_window("after_rx_desc1", unit, bar0_virt),
                2 => log_rx_init_window("after_rx_desc2", unit, bar0_virt),
                3 => log_rx_init_window("after_rx_desc3", unit, bar0_virt),
                _ => {}
            }
        }

        (*q).avail.flags.store(0, Ordering::Relaxed);
        fence(Ordering::SeqCst);
        log_rx_init_window("before_rx_avail_idx", unit, bar0_virt);
        (*q).avail.idx = RX_BUFFERS as u16;
        fence(Ordering::SeqCst);
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        log_rx_init_window("after_rx_avail_idx", unit, bar0_virt);
    }

    // Notify device about RX queue (queue 0)
    log_rx_init_window("before_rx_notify", unit, bar0_virt);
    reg_write_u16(bar0_virt, REG_QUEUE_NOTIFY, 0);
    log_rx_init_window("after_rx_notify_window", unit, bar0_virt);

    for _ in 0..10_000 {
        let used_idx = unsafe {
            let q = rx_queue(unit);
            read_volatile(&(*q).used.idx)
        };
        if used_idx != 0 {
            log_rx_init_window("first_used_advance", unit, bar0_virt);
            return;
        }
        core::hint::spin_loop();
    }
    log_rx_init_window("first_used_not_observed", unit, bar0_virt);
}

/// Transmit a packet
pub fn transmit(unit: usize, data: &[u8]) -> Result<(), &'static str> {
    if data.len() > MAX_PACKET_SIZE {
        return Err("Packet too large");
    }

    let bar0_virt = state(unit).ok_or("Network device not initialized")?.bar0_virt;

    let slot = claim_tx_slot(&UNITS[unit]).ok_or("TX queue full")?;
    let tx_ptr = of_unit(&raw mut PCI_TX_BUFFERS, unit).cast::<TxBuffer>().wrapping_add(slot);

    unsafe {
        (*tx_ptr).hdr = VirtioNetHdr::default();
        core::ptr::copy_nonoverlapping(data.as_ptr(), (*tx_ptr).data.as_mut_ptr(), data.len());
    }

    let tx_phys = crate::memory::dma::bus_of(tx_ptr as u64);
    let total_len = core::mem::size_of::<VirtioNetHdr>() + data.len();

    unsafe {
        let q = tx_queue(unit);
        (*q).desc[slot] = VirtqDesc {
            addr: tx_phys,
            len: total_len as u32,
            flags: 0,
            next: 0,
        };
    }

    UNITS[unit]
        .tx_hold
        .lock()
        .transmit(&mut PciRings { unit, bar0_virt }, slot as u16);

    Ok(())
}

/// One device's ring and doorbell writes, in the order its `tx_hold`
/// decides. Used only while holding that.
struct PciRings {
    unit: usize,
    bar0_virt: u64,
}

impl tx_hold::TxRings for PciRings {
    fn publish_tx(&mut self, slot: u16) {
        publish_tx_slot(self.unit, slot);
    }

    fn notify_tx(&mut self) {
        reg_write_u16(self.bar0_virt, REG_QUEUE_NOTIFY, 1);
    }

    fn repost_rx(&mut self) {
        unsafe {
            let q = of_unit(&raw mut PCI_RX_QUEUES, self.unit);
            let mut avail_idx = (*q).avail.idx;

            for i in 0..RX_BUFFERS as u16 {
                (*q).avail.ring[(avail_idx % VIRTQ_SIZE as u16) as usize] = i;
                avail_idx = avail_idx.wrapping_add(1);
            }

            fence(Ordering::SeqCst);
            (*q).avail.idx = avail_idx;
            fence(Ordering::SeqCst);
        }
    }

    fn notify_rx(&mut self) {
        reg_write_u16(self.bar0_virt, REG_QUEUE_NOTIFY, 0);
    }
}

/// Put a filled TX descriptor on the avail ring. The caller holds
/// the device's `tx_hold` and notifies the device afterwards.
fn publish_tx_slot(unit: usize, slot: u16) {
    let avail_idx = UNITS[unit].tx_avail_head.fetch_add(1, Ordering::AcqRel);
    unsafe {
        let q = tx_queue(unit);
        fence(Ordering::Release);
        (*q).avail.ring[(avail_idx % VIRTQ_SIZE as u16) as usize] = slot;
        fence(Ordering::Release);
        (*q).avail.idx = avail_idx.wrapping_add(1);
        fence(Ordering::Release);
    }
}

/// Reclaim completed TX descriptors and free their buffer slots.
pub fn reclaim_tx_completed(unit: usize) -> usize {
    let mut reclaimed = 0usize;

    if state(unit).is_none() {
        return 0;
    }
    let mut last_used = UNITS[unit].tx_last_used.load(Ordering::Relaxed);
    unsafe {
        let q = tx_queue(unit);
        let used_idx = read_volatile(&(*q).used.idx);
        fence(Ordering::Acquire);

        while last_used != used_idx {
            let used_slot = (last_used % VIRTQ_SIZE as u16) as usize;
            let elem = read_volatile(&(*q).used.ring[used_slot]);
            let slot = elem.id as usize;
            if slot < PCI_TX_POOL_SIZE {
                UNITS[unit].tx_in_flight[slot].store(false, Ordering::Release);
                reclaimed += 1;
            }
            last_used = last_used.wrapping_add(1);
        }
    }
    UNITS[unit].tx_last_used.store(last_used, Ordering::Relaxed);

    reclaimed
}

/// Check for received packets (non-blocking).
pub fn receive(unit: usize) -> Option<&'static [u8]> {
    let state = state(unit)?;

    // Check and clear ISR status (reading clears it on legacy)
    let isr = reg_read_u8(state.bar0_virt, REG_ISR_STATUS);
    let _ = isr;

    fence(Ordering::SeqCst);

    let used_idx = unsafe {
        let q = rx_queue(unit);
        read_volatile(&(*q).used.idx)
    };

    let last_used = UNITS[unit].rx_last_used.load(Ordering::Relaxed);
    if used_idx == last_used {
        return None;
    }
    // The entries below the index, and the frames they name, are read after it
    // (Virtio 1.2, 2.7.14).
    super::barrier::read();

    let (desc_idx, packet_len) = unsafe {
        let q = rx_queue(unit);
        let elem = read_volatile(&(*q).used.ring[(last_used % VIRTQ_SIZE as u16) as usize]);
        (elem.id as usize, elem.len as usize)
    };

    crate::tracing::providers::net_rx::count_ring_drain();
    UNITS[unit].rx_last_used.store(last_used.wrapping_add(1), Ordering::Relaxed);

    let hdr_size = core::mem::size_of::<VirtioNetHdr>();
    if packet_len <= hdr_size {
        return None;
    }

    let data_len = packet_len - hdr_size;
    let packet = rx_buffer_data(unit, desc_idx).map(|buf| &buf[..data_len]);
    if packet.is_some() {
        // A packet is handed up and the stack may answer it while the RX
        // ring is still being consumed: hold TX until `recycle_rx_buffers`.
        UNITS[unit].tx_hold.lock().begin_rx();
    }
    packet
}

/// Re-post all consumed RX buffers back to the device.
pub fn recycle_rx_buffers(unit: usize) {
    let Some(&NetPciState { bar0_virt, .. }) = state(unit) else { return };

    // RX consumption is over: the hold re-posts and notifies RX, then
    // publishes what it held, in order.
    UNITS[unit].tx_hold.lock().finish_rx(&mut PciRings { unit, bar0_virt });
}

/// Get the MAC address
pub fn mac_address(unit: usize) -> Option<[u8; 6]> {
    state(unit).map(|state| state.mac)
}

/// Whether the device has a link. One without the STATUS feature always has
/// (5.1.4.2).
pub fn link_up(unit: usize) -> bool {
    state(unit).is_some_and(|state| {
        state.guest_features & FEATURE_STATUS == 0
            || reg_read_u16(state.bar0_virt, state.config + CONFIG_STATUS) & STATUS_LINK_UP != 0
    })
}

/// How many frames the receive queue and the transmit queue hold.
pub fn rings(unit: usize) -> Option<(u32, u32)> {
    state(unit).map(|_| (RX_BUFFERS as u32, PCI_TX_POOL_SIZE as u32))
}

/// Whether nothing tells of a change of the link: the device has an interrupt for its
/// receive queue alone (`setup_net_pci_msi`).
pub fn link_is_silent(unit: usize) -> bool {
    state(unit).is_some_and(|state| state.guest_features & FEATURE_STATUS != 0)
}

/// Get the MSI interrupt count (for diagnostics).
pub fn msi_interrupt_count() -> u32 {
    NET_PCI_MSI_COUNT.load(Ordering::Relaxed)
}

/// Ask the device for receive interrupts, or for none. A request for none is only
/// advice (Virtio 1.2, 2.7.7.1), so nothing waits for the device to see it.
///
/// The interrupt handler can call this while another processor ends a drain. Either
/// write may be the last: interrupts are off only between a request for none and the
/// drain that its caller starts next, which asks for them again.
fn set_rx_interrupts(unit: usize, wanted: bool) {
    let flags = if wanted { 0 } else { AVAIL_F_NO_INTERRUPT };
    // SAFETY: the queue is static, and this refers to its atomic flags alone.
    unsafe { (*rx_queue(unit)).avail.flags.store(flags, Ordering::Relaxed) };
}

/// The interrupt `irq`, when it is of a device: hold off more for receive, and leave
/// the frames to NetRx. `reenable_and_check_race` asks for them again once the ring is
/// drained.
pub fn handle_interrupt(irq: u32) {
    let Some(unit) = UNITS.iter().position(|unit| unit.irq.load(Ordering::Relaxed) == irq) else { return };
    let Some(&NetPciState { bar0_virt, .. }) = state(unit) else { return };
    NET_PCI_MSI_COUNT.fetch_add(1, Ordering::Relaxed);
    crate::tracing::providers::net_rx::count_msi();
    // Reading the ISR status clears it and ends the interrupt (Virtio 1.1, 4.1.4.5).
    let _ = reg_read_u8(bar0_virt, REG_ISR_STATUS);
    set_rx_interrupts(unit, false);
    crate::tracing::providers::counters::NET_PCI_IRQ_RAISED_NETRX.increment();
    crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
}

fn rx_queue_sample(raced: bool) -> u64 {
    let unit = 0;
    unsafe {
        let q = rx_queue(unit);
        let used_idx = read_volatile(&(*q).used.idx) as u64;
        let avail_flags = (*q).avail.flags.load(Ordering::Relaxed) as u64;
        let last_used = UNITS[unit].rx_last_used.load(Ordering::Relaxed) as u64;

        used_idx | (last_used << 16) | (avail_flags << 32) | ((raced as u64) << 48)
    }
}

fn record_rearm_sample(raced: bool) {
    let sample = rx_queue_sample(raced);
    let seq = RX_REARM_SAMPLE_SEQ.fetch_add(1, Ordering::Relaxed);
    RX_REARM_SAMPLES[(seq as usize) & 3].store(sample, Ordering::Relaxed);
}

pub fn record_rx_softirq_entry_snapshot() {
    RX_SOFTIRQ_ENTRY_SAMPLE.store(rx_queue_sample(false), Ordering::Relaxed);
}

pub fn record_rx_softirq_exit_snapshot() {
    RX_SOFTIRQ_EXIT_SAMPLE.store(rx_queue_sample(false), Ordering::Relaxed);
}

/// Whether the device has returned a buffer that `receive` has not taken. Beside
/// another context's drain this can be true for one that is being taken, which
/// costs a run that finds nothing, but it is never false with one left behind.
pub fn rx_used_pending(unit: usize) -> bool {
    // SAFETY: the queue is static, and the device alone writes the index.
    let used_idx = unsafe { read_volatile(&raw const (*rx_queue(unit)).used.idx) };
    used_idx != UNITS[unit].rx_last_used.load(Ordering::Relaxed)
}

/// Ask for receive interrupts again after the ring was drained. A frame that came
/// before the device saw the request raises none, so the used index is read again
/// (Virtio 1.2, 2.7.14). True means that one did come: interrupts are held off once
/// more, and the caller must drain again.
pub fn reenable_and_check_race(unit: usize) -> bool {
    use crate::tracing::providers::net_rx;

    if get_irq(unit).is_none() {
        return false;
    }
    net_rx::count_rearm_check();
    set_rx_interrupts(unit, true);
    super::barrier::full();
    let raced = rx_used_pending(unit);
    if raced {
        set_rx_interrupts(unit, false);
        net_rx::count_rearm_race();
    } else {
        net_rx::count_rearm_armed();
    }
    if unit == 0 {
        record_rearm_sample(raced);
    }
    raced
}

/// Diagnostic: dump RX queue state for debugging MSI-X issues.
pub fn dump_rx_state(unit: usize) {
    let Some(state) = state(unit) else { return };

    let isr = reg_read_u8(state.bar0_virt, REG_ISR_STATUS);
    let (used_idx, avail_idx) = unsafe {
        let q = rx_queue(unit);
        (
            read_volatile(&(*q).used.idx),
            read_volatile(&(*q).avail.idx),
        )
    };
    let msi_count = NET_PCI_MSI_COUNT.load(Ordering::Relaxed);
    crate::serial_println!(
        "[virtio-net-pci] RX diag: used_idx={} last_used={} avail_idx={} isr={:#x} msi_count={}",
        used_idx,
        UNITS[unit].rx_last_used.load(Ordering::Relaxed),
        avail_idx,
        isr,
        msi_count
    );
}

/// Snapshot RX queue and legacy transport state for `/proc/trace/counters`.
///
/// Reading the legacy ISR register clears it; this is intentionally only used
/// from low-frequency diagnostics after traffic has been driven.
pub fn diag_snapshot(unit: usize) -> Option<NetPciDiagSnapshot> {
    let state = state(unit)?;

    let device_status = reg_read_u8(state.bar0_virt, REG_DEVICE_STATUS);
    let isr_status = reg_read_u8(state.bar0_virt, REG_ISR_STATUS);

    reg_write_u16(state.bar0_virt, REG_QUEUE_SELECT, 0);
    let rx_queue_vector = reg_read_u16(state.bar0_virt, MSIX_QUEUE_VECTOR);
    reg_write_u16(state.bar0_virt, REG_QUEUE_SELECT, 1);
    let tx_queue_vector = reg_read_u16(state.bar0_virt, MSIX_QUEUE_VECTOR);

    unsafe {
        let q = rx_queue(unit);
        let rx_avail_flags = (*q).avail.flags.load(Ordering::Relaxed);
        let rx_avail_idx = read_volatile(&(*q).avail.idx);
        let rx_used_flags = read_volatile(&(*q).used.flags);
        let rx_used_idx = read_volatile(&(*q).used.idx);
        let rx_last_used_idx = UNITS[unit].rx_last_used.load(Ordering::Relaxed);
        let rx_desc0 = read_volatile(&(*q).desc[0]);
        let rx_desc1 = read_volatile(&(*q).desc[1]);
        let rx_desc2 = read_volatile(&(*q).desc[2]);
        let rx_desc3 = read_volatile(&(*q).desc[3]);
        let rx_ring0 = read_volatile(&(*q).avail.ring[0]);
        let rx_ring1 = read_volatile(&(*q).avail.ring[1]);
        let rx_ring2 = read_volatile(&(*q).avail.ring[2]);
        let rx_ring3 = read_volatile(&(*q).avail.ring[3]);

        Some(NetPciDiagSnapshot {
            device_status,
            isr_status,
            device_features: state.device_features,
            guest_features: state.guest_features,
            rx_queue_pfn: state.rx_queue_pfn,
            tx_queue_pfn: state.tx_queue_pfn,
            rx_queue_size: state.rx_queue_size,
            tx_queue_size: state.tx_queue_size,
            rx_queue_align: 4096,
            rx_queue_vector,
            tx_queue_vector,
            rx_avail_flags,
            rx_avail_idx,
            rx_used_flags,
            rx_used_idx,
            rx_last_used_idx,
            rx_posted_gap: rx_avail_idx.wrapping_sub(rx_last_used_idx),
            rx_desc0_addr: rx_desc0.addr,
            rx_desc0_len: rx_desc0.len,
            rx_desc0_flags: rx_desc0.flags,
            rx_desc1_addr: rx_desc1.addr,
            rx_desc1_len: rx_desc1.len,
            rx_desc1_flags: rx_desc1.flags,
            rx_desc2_addr: rx_desc2.addr,
            rx_desc2_len: rx_desc2.len,
            rx_desc2_flags: rx_desc2.flags,
            rx_desc3_addr: rx_desc3.addr,
            rx_desc3_len: rx_desc3.len,
            rx_desc3_flags: rx_desc3.flags,
            rx_ring0,
            rx_ring1,
            rx_ring2,
            rx_ring3,
            rx_rearm_sample_seq: RX_REARM_SAMPLE_SEQ.load(Ordering::Relaxed),
            rx_rearm_samples: [
                RX_REARM_SAMPLES[0].load(Ordering::Relaxed),
                RX_REARM_SAMPLES[1].load(Ordering::Relaxed),
                RX_REARM_SAMPLES[2].load(Ordering::Relaxed),
                RX_REARM_SAMPLES[3].load(Ordering::Relaxed),
            ],
            rx_softirq_entry_sample: RX_SOFTIRQ_ENTRY_SAMPLE.load(Ordering::Relaxed),
            rx_softirq_exit_sample: RX_SOFTIRQ_EXIT_SAMPLE.load(Ordering::Relaxed),
        })
    }
}

pub fn manual_gicv2m_diag_snapshot() -> ManualGicv2mDiagSnapshot {
    ManualGicv2mDiagSnapshot {
        done: MANUAL_GICV2M_TEST_DONE.load(Ordering::Acquire),
        irq: MANUAL_GICV2M_TEST_IRQ.load(Ordering::Relaxed),
        doorbell_phys: MANUAL_GICV2M_TEST_DOORBELL.load(Ordering::Relaxed),
        before_pend: MANUAL_GICV2M_TEST_BEFORE_PEND.load(Ordering::Relaxed),
        after_write_pend: MANUAL_GICV2M_TEST_AFTER_WRITE_PEND.load(Ordering::Relaxed),
        after_wait_pend: MANUAL_GICV2M_TEST_AFTER_WAIT_PEND.load(Ordering::Relaxed),
        ack_before: MANUAL_GICV2M_TEST_ACK_BEFORE.load(Ordering::Relaxed),
        ack_after: MANUAL_GICV2M_TEST_ACK_AFTER.load(Ordering::Relaxed),
        msi_before: MANUAL_GICV2M_TEST_MSI_BEFORE.load(Ordering::Relaxed),
        msi_after: MANUAL_GICV2M_TEST_MSI_AFTER.load(Ordering::Relaxed),
    }
}

#[cfg(target_arch = "aarch64")]
fn spi55_pending_bit(irq: u32) -> u32 {
    crate::arch_impl::aarch64::gic::spi_diag_snapshot(irq)
        .map(|spi| spi.ispendr_bit)
        .unwrap_or(0)
}

#[cfg(target_arch = "aarch64")]
fn run_manual_gicv2m_doorbell_test(irq: u32) {
    use crate::arch_impl::aarch64::gic;
    use crate::tracing::providers::counters::GIC_SPI55_ACK_TOTAL;

    if MANUAL_GICV2M_TEST_DONE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        gic::enable_spi(irq);
        return;
    }

    MANUAL_GICV2M_TEST_IRQ.store(irq, Ordering::Relaxed);
    let doorbell = match resolve_gicv2m_doorbell() {
        Some(doorbell) => doorbell,
        None => {
            gic::enable_spi(irq);
            crate::serial_println!(
                "[virtio-net-pci] manual-gicv2m-test irq={} no-doorbell",
                irq
            );
            return;
        }
    };
    MANUAL_GICV2M_TEST_DOORBELL.store(doorbell, Ordering::Relaxed);

    let ack_before = GIC_SPI55_ACK_TOTAL.aggregate();
    let msi_before = NET_PCI_MSI_COUNT.load(Ordering::Relaxed);
    let before_pend = spi55_pending_bit(irq);

    unsafe {
        let doorbell_virt =
            (crate::arch_impl::aarch64::constants::HHDM_BASE + doorbell) as *mut u32;
        write_volatile(doorbell_virt, 0x37);
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        core::arch::asm!("isb", options(nostack, preserves_flags));
    }

    let after_write_pend = spi55_pending_bit(irq);
    gic::enable_spi(irq);
    for _ in 0..100_000 {
        core::hint::spin_loop();
    }
    let after_wait_pend = spi55_pending_bit(irq);
    let ack_after = GIC_SPI55_ACK_TOTAL.aggregate();
    let msi_after = NET_PCI_MSI_COUNT.load(Ordering::Relaxed);

    MANUAL_GICV2M_TEST_BEFORE_PEND.store(before_pend, Ordering::Relaxed);
    MANUAL_GICV2M_TEST_AFTER_WRITE_PEND.store(after_write_pend, Ordering::Relaxed);
    MANUAL_GICV2M_TEST_AFTER_WAIT_PEND.store(after_wait_pend, Ordering::Relaxed);
    MANUAL_GICV2M_TEST_ACK_BEFORE.store(ack_before, Ordering::Relaxed);
    MANUAL_GICV2M_TEST_ACK_AFTER.store(ack_after, Ordering::Relaxed);
    MANUAL_GICV2M_TEST_MSI_BEFORE.store(msi_before, Ordering::Relaxed);
    MANUAL_GICV2M_TEST_MSI_AFTER.store(msi_after, Ordering::Relaxed);

    crate::serial_println!(
        "[virtio-net-pci] manual-gicv2m-test irq={} doorbell={:#x} before_pend={:#x} after_write_pend={:#x} after_wait_pend={:#x} ack_before={} ack_after={} msi_before={} msi_after={}",
        irq,
        doorbell,
        before_pend,
        after_write_pend,
        after_wait_pend,
        ack_before,
        ack_after,
        msi_before,
        msi_after
    );
}

/// Enable the MSI-X SPI at the GIC after init polling is complete.
///
/// During init, the ARP/ICMP polling loop processes RX via timer-based softirq.
/// The SPI must NOT be enabled during init because the GICv2m level-triggered
/// storm would prevent the main thread from making progress. After init drains
/// all used ring entries, it's safe to enable the SPI for interrupt-driven RX.
pub fn enable_msi_spi(unit: usize) {
    use crate::arch_impl::aarch64::gic;

    let Some(irq) = get_irq(unit) else { return };

    // Read ISR to clear any pending device interrupt from init polling
    if let Some(state) = state(unit) {
        let _isr = reg_read_u8(state.bar0_virt, REG_ISR_STATUS);
    }

    gic::clear_spi_pending(irq);
    #[cfg(target_arch = "aarch64")]
    run_manual_gicv2m_doorbell_test(irq);
    #[cfg(not(target_arch = "aarch64"))]
    gic::enable_spi(irq);
    crate::serial_println!("[virtio-net-pci] MSI-X SPI {} enabled (post-init)", irq);
    crate::serial_println!(
        "[virtio-net-pci] MSI-X GIC enable diag: spi={} last_irq={} cpu={} gicv={} affinity={:#x} router_rb={:#x} isenabler_rb={:#x} retries={} outcome={}",
        irq,
        gic::LAST_ENABLE_SPI_IRQ.load(Ordering::Relaxed),
        gic::LAST_ENABLE_SPI_CPU.load(Ordering::Relaxed),
        gic::LAST_ENABLE_SPI_GIC_VERSION.load(Ordering::Relaxed),
        gic::LAST_ENABLE_SPI_AFFINITY_WRITTEN.load(Ordering::Relaxed),
        gic::LAST_ENABLE_SPI_IROUTER_READBACK.load(Ordering::Relaxed),
        gic::LAST_ENABLE_SPI_ISENABLER_READBACK.load(Ordering::Relaxed),
        gic::LAST_ENABLE_SPI_RETRY_COUNT.load(Ordering::Relaxed),
        gic::LAST_ENABLE_SPI_OUTCOME.load(Ordering::Relaxed)
    );
    if let Some((isenabler, ispendr, isactiver, icfgr, irouter)) = gic::spi_diag_registers(irq) {
        crate::serial_println!(
            "[virtio-net-pci] MSI-X GIC state: spi={} isenabler_bit={:#x} ispendr_bit={:#x} isactiver_bit={:#x} icfgr_reg={:#x} irouter={:#x}",
            irq,
            isenabler,
            ispendr,
            isactiver,
            icfgr,
            irouter
        );
    }
}

/// How many devices are set up.
pub fn count() -> usize {
    UNITS.iter().take_while(|unit| unit.state.get().is_some()).count()
}

/// Whether there is one.
pub fn is_initialized() -> bool {
    state(0).is_some()
}
