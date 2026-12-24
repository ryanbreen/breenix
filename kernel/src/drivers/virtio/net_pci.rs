//! VirtIO Network Device Driver for ARM64 (PCI Legacy Transport)
//!
//! Implements a network device driver using VirtIO legacy PCI transport.
//! On Parallels, the VirtIO network device (1af4:1000) is a legacy transitional
//! device that exposes registers via BAR0 memory-mapped I/O.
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
//!   0x14+: Device config (MAC at 0x14-0x19)

use crate::drivers::pci;
use core::ptr::{read_volatile, write_volatile};

#[path = "tx_hold.rs"]
mod tx_hold;
use core::sync::atomic::{fence, AtomicBool, AtomicU16, AtomicU32, AtomicU64, Ordering};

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

/// VirtIO network features
const FEATURE_MAC: u32 = 1 << 5;
const FEATURE_STATUS: u32 = 1 << 16;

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

/// When set in avail.flags, tells the device NOT to send interrupts (MSIs)
/// when it adds entries to the used ring. Used for NAPI-style interrupt
/// coalescing: handler sets this to suppress MSI storm, softirq clears it
/// after draining the used ring.
const VRING_AVAIL_F_NO_INTERRUPT: u16 = 1;

/// Legacy VirtIO queue size — must match what the device reports.
/// Parallels reports 256; the driver can't change it on legacy transport.
const VIRTQ_SIZE: usize = 256;

/// Available ring
#[repr(C)]
struct VirtqAvail {
    flags: u16,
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

// Static buffers
static mut PCI_RX_QUEUE: QueueMemory = QueueMemory {
    desc: [VirtqDesc {
        addr: 0,
        len: 0,
        flags: 0,
        next: 0,
    }; VIRTQ_SIZE],
    avail: VirtqAvail {
        flags: 0,
        idx: 0,
        ring: [0; VIRTQ_SIZE],
    },
    _padding: [0; 8192 - 4096 - (4 + 2 * VIRTQ_SIZE)],
    used: VirtqUsed {
        flags: 0,
        idx: 0,
        ring: [VirtqUsedElem { id: 0, len: 0 }; VIRTQ_SIZE],
    },
};

static mut PCI_TX_QUEUE: QueueMemory = QueueMemory {
    desc: [VirtqDesc {
        addr: 0,
        len: 0,
        flags: 0,
        next: 0,
    }; VIRTQ_SIZE],
    avail: VirtqAvail {
        flags: 0,
        idx: 0,
        ring: [0; VIRTQ_SIZE],
    },
    _padding: [0; 8192 - 4096 - (4 + 2 * VIRTQ_SIZE)],
    used: VirtqUsed {
        flags: 0,
        idx: 0,
        ring: [VirtqUsedElem { id: 0, len: 0 }; VIRTQ_SIZE],
    },
};

static mut PCI_RX_BUFFER_0: RxBuffer = RxBuffer {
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
static mut PCI_RX_BUFFER_1: RxBuffer = RxBuffer {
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
static mut PCI_RX_BUFFER_2: RxBuffer = RxBuffer {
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
static mut PCI_RX_BUFFER_3: RxBuffer = RxBuffer {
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

static mut PCI_TX_BUFFERS: [TxBuffer; PCI_TX_POOL_SIZE] = [EMPTY_PCI_TX_BUFFER; PCI_TX_POOL_SIZE];
static PCI_TX_SLOT_IN_FLIGHT: [AtomicBool; PCI_TX_POOL_SIZE] =
    [const { AtomicBool::new(false) }; PCI_TX_POOL_SIZE];
static PCI_TX_AVAIL_HEAD: AtomicU16 = AtomicU16::new(0);

/// TX slots filled while the RX ring is being consumed, which this device
/// drops if they are published then (`tx_hold`). The same lock orders each
/// publish to the TX avail ring.
static PCI_TX_HOLD: crate::irq_safe_mutex::IrqSafeMutex<tx_hold::TxHold<PCI_TX_POOL_SIZE>> =
    crate::irq_safe_mutex::IrqSafeMutex::new(tx_hold::TxHold::new());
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
    rx_last_used_idx: u16,
    tx_last_used_idx: u16,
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

static mut NET_PCI_STATE: Option<NetPciState> = None;
static DEVICE_INITIALIZED: AtomicBool = AtomicBool::new(false);
static NET_PCI_IRQ: AtomicU32 = AtomicU32::new(0);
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

/// Get the GIC INTID for the VirtIO PCI net interrupt, if MSI is enabled.
pub fn get_irq() -> Option<u32> {
    let irq = NET_PCI_IRQ.load(Ordering::Relaxed);
    if irq != 0 {
        Some(irq)
    } else {
        None
    }
}

/// VirtIO legacy MSI-X register offsets (present when MSI-X is enabled at PCI level).
/// These replace the device config at BAR0+0x14; device config shifts to 0x18.
const MSIX_CONFIG_VECTOR: usize = 0x14;
const MSIX_QUEUE_VECTOR: usize = 0x16;

fn log_rx_queue_activation_readback(stage: &str, bar0_virt: u64) {
    reg_write_u16(bar0_virt, REG_QUEUE_SELECT, 0);
    let pfn = reg_read_u32(bar0_virt, REG_QUEUE_PFN);
    let size = reg_read_u16(bar0_virt, REG_QUEUE_SIZE);
    let vector = reg_read_u16(bar0_virt, MSIX_QUEUE_VECTOR);
    let status = reg_read_u8(bar0_virt, REG_DEVICE_STATUS);
    let isr = reg_read_u8(bar0_virt, REG_ISR_STATUS);
    let (avail_flags, avail_idx, used_idx) = unsafe {
        let q = &raw const PCI_RX_QUEUE;
        (
            read_volatile(&(*q).avail.flags),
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

fn log_rx_init_window(stage: &str, bar0_virt: u64) {
    reg_write_u16(bar0_virt, REG_QUEUE_SELECT, 0);
    let pfn = reg_read_u32(bar0_virt, REG_QUEUE_PFN);
    let vector = reg_read_u16(bar0_virt, MSIX_QUEUE_VECTOR);
    let status = reg_read_u8(bar0_virt, REG_DEVICE_STATUS);
    let (avail_flags, avail_idx, used_flags, used_idx) = unsafe {
        let q = &raw const PCI_RX_QUEUE;
        (
            read_volatile(&(*q).avail.flags),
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
fn setup_net_pci_msi(pci_dev: &crate::drivers::pci::Device, bar0_virt: u64) {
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
                NET_PCI_IRQ.store(spi, Ordering::Relaxed);
                gic::enable_spi(spi);
                crate::serial_println!(
                    "[virtio-net-pci] MSI enabled: SPI {} doorbell={:#x}",
                    spi,
                    doorbell
                );
                return;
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
            return;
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
            return;
        }
    };

    let spi = crate::platform_config::allocate_msi_spi();
    if spi == 0 {
        crate::serial_println!("[virtio-net-pci] Failed to allocate MSI SPI — polling fallback");
        return;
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
    NET_PCI_IRQ.store(spi, Ordering::Release);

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
    log_rx_queue_activation_readback("after_msix_vector", bar0_virt);
    #[cfg(target_arch = "aarch64")]
    trace_msix_programming(pci_dev, msix_cap, doorbell, spi, table_size, cfg_rb, rx_rb);

    // Only RX vector must succeed; config vector is intentionally 0xFFFF
    if rx_rb == 0xFFFF {
        crate::serial_println!(
            "[virtio-net-pci] MSI-X: device rejected RX vector — polling fallback"
        );
        pci_dev.disable_msix(msix_cap);
        pci_dev.enable_intx();
        NET_PCI_IRQ.store(0, Ordering::Relaxed);
        return;
    }

    crate::serial_println!(
        "[virtio-net-pci] MSI-X enabled: SPI {} doorbell={:#x} vectors={}",
        spi,
        doorbell,
        table_size
    );
}

/// Initialize the VirtIO network device via PCI legacy transport.
pub fn init() -> Result<(), &'static str> {
    crate::serial_println!("[virtio-net-pci] Searching for VirtIO network device on PCI bus...");

    let net_devices = pci::find_virtio_net_devices()?;
    if net_devices.is_empty() {
        return Err("No VirtIO network PCI device found");
    }

    let pci_dev = &net_devices[0];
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
    let mac = [
        reg_read_u8(bar0_virt, REG_DEVICE_CONFIG + 0),
        reg_read_u8(bar0_virt, REG_DEVICE_CONFIG + 1),
        reg_read_u8(bar0_virt, REG_DEVICE_CONFIG + 2),
        reg_read_u8(bar0_virt, REG_DEVICE_CONFIG + 3),
        reg_read_u8(bar0_virt, REG_DEVICE_CONFIG + 4),
        reg_read_u8(bar0_virt, REG_DEVICE_CONFIG + 5),
    ];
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
        setup_legacy_queue(bar0_virt, 0, &raw const PCI_RX_QUEUE as u64)?;
    log_rx_queue_activation_readback("after_rx_pfn", bar0_virt);

    // Set up TX queue (queue 1)
    let (tx_queue_size, tx_queue_pfn) =
        setup_legacy_queue(bar0_virt, 1, &raw const PCI_TX_QUEUE as u64)?;
    reset_tx_slots();

    unsafe {
        let ptr = &raw mut NET_PCI_STATE;
        *ptr = Some(NetPciState {
            bar0_virt,
            mac,
            device_features,
            guest_features,
            rx_queue_pfn,
            tx_queue_pfn,
            rx_queue_size,
            tx_queue_size,
            rx_last_used_idx: 0,
            tx_last_used_idx: 0,
        });
    }

    setup_net_pci_msi(pci_dev, bar0_virt);

    // DRIVER_OK
    let cur_status = reg_read_u8(bar0_virt, REG_DEVICE_STATUS);
    log_rx_init_window("before_driver_ok", bar0_virt);
    reg_write_u8(bar0_virt, REG_DEVICE_STATUS, cur_status | STATUS_DRIVER_OK);
    log_rx_init_window("after_driver_ok", bar0_virt);
    log_rx_queue_activation_readback("after_driver_ok", bar0_virt);

    // Post initial RX buffers
    post_rx_buffers()?;
    log_rx_queue_activation_readback("after_rx_notify", bar0_virt);

    DEVICE_INITIALIZED.store(true, Ordering::Release);
    pci_dev.claim("virtio-net");
    crate::serial_println!("[virtio-net-pci] Network device initialized successfully");
    Ok(())
}

fn setup_legacy_queue(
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
        (*q).avail.flags = 0;
        (*q).avail.idx = 0;
        (*q).used.flags = 0;
        (*q).used.idx = 0;
    }
    if queue_idx == 0 {
        log_rx_init_window("after_rx_ring_zero", bar0_virt);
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
        log_rx_init_window("after_rx_pfn_window", bar0_virt);
    }

    Ok((queue_max, queue_pfn))
}

fn reset_tx_slots() {
    for slot in PCI_TX_SLOT_IN_FLIGHT.iter() {
        slot.store(false, Ordering::Release);
    }
    PCI_TX_AVAIL_HEAD.store(0, Ordering::Release);
}

fn claim_tx_slot() -> Option<usize> {
    for (idx, slot) in PCI_TX_SLOT_IN_FLIGHT.iter().enumerate() {
        if slot
            .compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_ok()
        {
            return Some(idx);
        }
    }
    None
}

fn release_tx_slot(idx: usize) {
    if idx < PCI_TX_POOL_SIZE {
        PCI_TX_SLOT_IN_FLIGHT[idx].store(false, Ordering::Release);
    }
}

/// Get the physical address of an RX buffer by index
fn rx_buffer_phys(idx: usize) -> u64 {
    match idx {
        0 => crate::memory::dma::bus_of(&raw const PCI_RX_BUFFER_0 as u64),
        1 => crate::memory::dma::bus_of(&raw const PCI_RX_BUFFER_1 as u64),
        2 => crate::memory::dma::bus_of(&raw const PCI_RX_BUFFER_2 as u64),
        3 => crate::memory::dma::bus_of(&raw const PCI_RX_BUFFER_3 as u64),
        _ => 0,
    }
}

/// Get the data portion of an RX buffer by index
fn rx_buffer_data(idx: usize) -> Option<&'static [u8]> {
    unsafe {
        match idx {
            0 => Some(&(&raw const PCI_RX_BUFFER_0).as_ref().unwrap().data[..]),
            1 => Some(&(&raw const PCI_RX_BUFFER_1).as_ref().unwrap().data[..]),
            2 => Some(&(&raw const PCI_RX_BUFFER_2).as_ref().unwrap().data[..]),
            3 => Some(&(&raw const PCI_RX_BUFFER_3).as_ref().unwrap().data[..]),
            _ => None,
        }
    }
}

/// Post RX buffers to the device for receiving packets
fn post_rx_buffers() -> Result<(), &'static str> {
    let state = unsafe {
        let ptr = &raw mut NET_PCI_STATE;
        (*ptr).as_ref().ok_or("Network device not initialized")?
    };

    unsafe {
        let q = &raw mut PCI_RX_QUEUE;

        for i in 0..4 {
            let buf_phys = rx_buffer_phys(i);
            let buf_len = (core::mem::size_of::<VirtioNetHdr>() + MAX_PACKET_SIZE) as u32;

            (*q).desc[i] = VirtqDesc {
                addr: buf_phys,
                len: buf_len,
                flags: DESC_F_WRITE,
                next: 0,
            };

            (*q).avail.ring[i] = i as u16;
            match i {
                0 => log_rx_init_window("after_rx_desc0", state.bar0_virt),
                1 => log_rx_init_window("after_rx_desc1", state.bar0_virt),
                2 => log_rx_init_window("after_rx_desc2", state.bar0_virt),
                3 => log_rx_init_window("after_rx_desc3", state.bar0_virt),
                _ => {}
            }
        }

        write_volatile(&mut (*q).avail.flags, 0);
        fence(Ordering::SeqCst);
        log_rx_init_window("before_rx_avail_idx", state.bar0_virt);
        (*q).avail.idx = 4;
        fence(Ordering::SeqCst);
        #[cfg(target_arch = "aarch64")]
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
        log_rx_init_window("after_rx_avail_idx", state.bar0_virt);
    }

    // Notify device about RX queue (queue 0)
    log_rx_init_window("before_rx_notify", state.bar0_virt);
    reg_write_u16(state.bar0_virt, REG_QUEUE_NOTIFY, 0);
    log_rx_init_window("after_rx_notify_window", state.bar0_virt);

    for _ in 0..10_000 {
        let used_idx = unsafe {
            let q = &raw const PCI_RX_QUEUE;
            read_volatile(&(*q).used.idx)
        };
        if used_idx != 0 {
            log_rx_init_window("first_used_advance", state.bar0_virt);
            return Ok(());
        }
        core::hint::spin_loop();
    }
    log_rx_init_window("first_used_not_observed", state.bar0_virt);

    Ok(())
}

/// Transmit a packet
pub fn transmit(data: &[u8]) -> Result<(), &'static str> {
    if data.len() > MAX_PACKET_SIZE {
        return Err("Packet too large");
    }

    let bar0_virt = unsafe {
        let ptr = &raw const NET_PCI_STATE;
        (*ptr)
            .as_ref()
            .ok_or("Network device not initialized")?
            .bar0_virt
    };

    let slot = claim_tx_slot().ok_or("TX queue full")?;
    let tx_ptr = unsafe { (&raw mut PCI_TX_BUFFERS).cast::<TxBuffer>().add(slot) };

    unsafe {
        (*tx_ptr).hdr = VirtioNetHdr::default();
        core::ptr::copy_nonoverlapping(data.as_ptr(), (*tx_ptr).data.as_mut_ptr(), data.len());
    }

    let tx_phys = crate::memory::dma::bus_of(tx_ptr as u64);
    let total_len = core::mem::size_of::<VirtioNetHdr>() + data.len();

    unsafe {
        let q = &raw mut PCI_TX_QUEUE;
        (*q).desc[slot] = VirtqDesc {
            addr: tx_phys,
            len: total_len as u32,
            flags: 0,
            next: 0,
        };
    }

    PCI_TX_HOLD
        .lock()
        .transmit(&mut PciRings { bar0_virt }, slot as u16);

    Ok(())
}

/// This device's ring and doorbell writes, in the order `PCI_TX_HOLD`
/// decides. Used only while holding `PCI_TX_HOLD`.
struct PciRings {
    bar0_virt: u64,
}

impl tx_hold::TxRings for PciRings {
    fn publish_tx(&mut self, slot: u16) {
        publish_tx_slot(slot);
    }

    fn notify_tx(&mut self) {
        reg_write_u16(self.bar0_virt, REG_QUEUE_NOTIFY, 1);
    }

    fn repost_rx(&mut self) {
        unsafe {
            let q = &raw mut PCI_RX_QUEUE;
            let mut avail_idx = (*q).avail.idx;

            for i in 0..4u16 {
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
/// `PCI_TX_HOLD` and notifies the device afterwards.
fn publish_tx_slot(slot: u16) {
    let avail_idx = PCI_TX_AVAIL_HEAD.fetch_add(1, Ordering::AcqRel);
    unsafe {
        let q = &raw mut PCI_TX_QUEUE;
        fence(Ordering::Release);
        (*q).avail.ring[(avail_idx % VIRTQ_SIZE as u16) as usize] = slot;
        fence(Ordering::Release);
        (*q).avail.idx = avail_idx.wrapping_add(1);
        fence(Ordering::Release);
    }
}

/// Reclaim completed TX descriptors and free their buffer slots.
pub fn reclaim_tx_completed() -> usize {
    let mut reclaimed = 0usize;

    unsafe {
        let state_ptr = &raw mut NET_PCI_STATE;
        let Some(state) = (*state_ptr).as_mut() else {
            return 0;
        };

        let q = &raw const PCI_TX_QUEUE;
        let used_idx = read_volatile(&(*q).used.idx);
        fence(Ordering::Acquire);

        while state.tx_last_used_idx != used_idx {
            let used_slot = (state.tx_last_used_idx % VIRTQ_SIZE as u16) as usize;
            let elem = read_volatile(&(*q).used.ring[used_slot]);
            let slot = elem.id as usize;
            if slot < PCI_TX_POOL_SIZE {
                release_tx_slot(slot);
                reclaimed += 1;
            }
            state.tx_last_used_idx = state.tx_last_used_idx.wrapping_add(1);
        }
    }

    reclaimed
}

/// Check for received packets (non-blocking).
pub fn receive() -> Option<&'static [u8]> {
    let state = unsafe {
        let ptr = &raw mut NET_PCI_STATE;
        (*ptr).as_mut()?
    };

    // Check and clear ISR status (reading clears it on legacy)
    let isr = reg_read_u8(state.bar0_virt, REG_ISR_STATUS);
    let _ = isr;

    fence(Ordering::SeqCst);

    let used_idx = unsafe {
        let q = &raw const PCI_RX_QUEUE;
        read_volatile(&(*q).used.idx)
    };

    if used_idx == state.rx_last_used_idx {
        return None;
    }

    let (desc_idx, packet_len) = unsafe {
        let q = &raw const PCI_RX_QUEUE;
        let elem = &(*q).used.ring[(state.rx_last_used_idx % VIRTQ_SIZE as u16) as usize];
        (elem.id as usize, elem.len as usize)
    };

    crate::tracing::providers::net_rx::count_ring_drain();
    state.rx_last_used_idx = state.rx_last_used_idx.wrapping_add(1);

    let hdr_size = core::mem::size_of::<VirtioNetHdr>();
    if packet_len <= hdr_size {
        return None;
    }

    let data_len = packet_len - hdr_size;
    let packet = rx_buffer_data(desc_idx).map(|buf| &buf[..data_len]);
    if packet.is_some() {
        // A packet is handed up and the stack may answer it while the RX
        // ring is still being consumed: hold TX until `recycle_rx_buffers`.
        PCI_TX_HOLD.lock().begin_rx();
    }
    packet
}

/// Re-post all consumed RX buffers back to the device.
pub fn recycle_rx_buffers() {
    let bar0_virt = unsafe {
        let ptr = &raw const NET_PCI_STATE;
        match (*ptr).as_ref() {
            Some(s) => s.bar0_virt,
            None => return,
        }
    };

    // RX consumption is over: the hold re-posts and notifies RX, then
    // publishes what it held, in order.
    PCI_TX_HOLD.lock().finish_rx(&mut PciRings { bar0_virt });
}

/// Get the MAC address
pub fn mac_address() -> Option<[u8; 6]> {
    unsafe {
        let ptr = &raw const NET_PCI_STATE;
        (*ptr).as_ref().map(|s| s.mac)
    }
}

/// Get the MSI interrupt count (for diagnostics).
pub fn msi_interrupt_count() -> u32 {
    NET_PCI_MSI_COUNT.load(Ordering::Relaxed)
}

/// Interrupt handler for VirtIO network PCI device (MSI-X).
///
/// Uses NAPI-style device callback suppression to prevent MSI storms:
/// sets VRING_AVAIL_F_NO_INTERRUPT so the device stops writing MSIs to
/// GICv2m while NetRx is scheduled.
///
/// Does NOT process packets directly (locks in the packet processing path
/// could deadlock with the interrupted thread). NetRx softirq handles packet
/// processing and completion.
pub fn handle_interrupt() {
    crate::tracing::providers::net_rx::count_msi();
    NET_PCI_MSI_COUNT.fetch_add(1, Ordering::Relaxed);

    // Read ISR to clear the VirtIO device's internal interrupt condition.
    let state = &raw const NET_PCI_STATE;
    unsafe {
        if let Some(ref s) = *state {
            let _isr = reg_read_u8(s.bar0_virt, REG_ISR_STATUS);
        }
    }

    // Suppress device callbacks while NetRx is scheduled. The GIC SPI remains
    // enabled; completion re-enables callbacks after the budgeted poll drains.
    unsafe {
        let q = &raw mut PCI_RX_QUEUE;
        write_volatile(&mut (*q).avail.flags, VRING_AVAIL_F_NO_INTERRUPT);
        fence(Ordering::SeqCst);
    }

    crate::task::deferred_work::post_deferred(crate::task::deferred_work::DeferredKind::NetRx);
    crate::tracing::providers::counters::NET_PCI_IRQ_RAISED_NETRX.increment();
}

fn publish_rx_callback_flag() {
    fence(Ordering::SeqCst);
    #[cfg(target_arch = "aarch64")]
    unsafe {
        core::arch::asm!("dsb sy", options(nostack, preserves_flags));
    }
}

fn rx_queue_sample(raced: bool) -> u64 {
    unsafe {
        let q = &raw const PCI_RX_QUEUE;
        let state_ptr = &raw const NET_PCI_STATE;
        let used_idx = read_volatile(&(*q).used.idx) as u64;
        let avail_flags = read_volatile(&(*q).avail.flags) as u64;
        let last_used = (*state_ptr)
            .as_ref()
            .map(|s| s.rx_last_used_idx)
            .unwrap_or(0xffff) as u64;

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

pub fn rx_used_pending() -> bool {
    unsafe {
        let q = &raw const PCI_RX_QUEUE;
        let state_ptr = &raw const NET_PCI_STATE;
        match (*state_ptr).as_ref() {
            Some(s) => read_volatile(&(*q).used.idx) != s.rx_last_used_idx,
            None => false,
        }
    }
}

/// Re-enable RX callbacks and report whether work arrived during completion.
///
/// Called by the NetRx softirq after a budgeted poll returns Drained.
/// Follows Linux's virtqueue_enable_cb_prepare/virtqueue_poll shape:
/// 1. Clear VRING_AVAIL_F_NO_INTERRUPT to re-enable callbacks.
/// 2. Publish that clear before reading used.idx.
/// 3. If used.idx advanced beyond rx_last_used_idx, suppress callbacks again
///    before the caller immediately drains the raced entries.
pub fn reenable_and_check_race() -> bool {
    if NET_PCI_IRQ.load(Ordering::Relaxed) == 0 {
        return false;
    }
    crate::tracing::providers::net_rx::count_rearm_check();

    unsafe {
        let q = &raw mut PCI_RX_QUEUE;
        write_volatile(&mut (*q).avail.flags, 0);
        publish_rx_callback_flag();
    }

    let raced = unsafe {
        let q = &raw const PCI_RX_QUEUE;
        let state_ptr = &raw const NET_PCI_STATE;
        let used_idx = read_volatile(&(*q).used.idx);
        match (*state_ptr).as_ref() {
            Some(s) => used_idx != s.rx_last_used_idx,
            None => false,
        }
    };

    if raced {
        crate::tracing::providers::net_rx::count_rearm_race();
        unsafe {
            let q = &raw mut PCI_RX_QUEUE;
            write_volatile(&mut (*q).avail.flags, VRING_AVAIL_F_NO_INTERRUPT);
            publish_rx_callback_flag();
        }
    } else {
        crate::tracing::providers::net_rx::count_rearm_armed();
    }
    record_rearm_sample(raced);

    raced
}

/// Diagnostic: dump RX queue state for debugging MSI-X issues.
pub fn dump_rx_state() {
    let state = unsafe {
        let ptr = &raw const NET_PCI_STATE;
        match (*ptr).as_ref() {
            Some(s) => s,
            None => return,
        }
    };

    let isr = reg_read_u8(state.bar0_virt, REG_ISR_STATUS);
    let (used_idx, avail_idx) = unsafe {
        let q = &raw const PCI_RX_QUEUE;
        (
            read_volatile(&(*q).used.idx),
            read_volatile(&(*q).avail.idx),
        )
    };
    let msi_count = NET_PCI_MSI_COUNT.load(Ordering::Relaxed);
    crate::serial_println!(
        "[virtio-net-pci] RX diag: used_idx={} last_used={} avail_idx={} isr={:#x} msi_count={}",
        used_idx,
        state.rx_last_used_idx,
        avail_idx,
        isr,
        msi_count
    );
}

/// Snapshot RX queue and legacy transport state for `/proc/trace/counters`.
///
/// Reading the legacy ISR register clears it; this is intentionally only used
/// from low-frequency diagnostics after traffic has been driven.
pub fn diag_snapshot() -> Option<NetPciDiagSnapshot> {
    let state = unsafe {
        let ptr = &raw const NET_PCI_STATE;
        (*ptr).as_ref()?
    };

    let device_status = reg_read_u8(state.bar0_virt, REG_DEVICE_STATUS);
    let isr_status = reg_read_u8(state.bar0_virt, REG_ISR_STATUS);

    reg_write_u16(state.bar0_virt, REG_QUEUE_SELECT, 0);
    let rx_queue_vector = reg_read_u16(state.bar0_virt, MSIX_QUEUE_VECTOR);
    reg_write_u16(state.bar0_virt, REG_QUEUE_SELECT, 1);
    let tx_queue_vector = reg_read_u16(state.bar0_virt, MSIX_QUEUE_VECTOR);

    unsafe {
        let q = &raw const PCI_RX_QUEUE;
        let rx_avail_flags = read_volatile(&(*q).avail.flags);
        let rx_avail_idx = read_volatile(&(*q).avail.idx);
        let rx_used_flags = read_volatile(&(*q).used.flags);
        let rx_used_idx = read_volatile(&(*q).used.idx);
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
            rx_last_used_idx: state.rx_last_used_idx,
            rx_posted_gap: rx_avail_idx.wrapping_sub(state.rx_last_used_idx),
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
pub fn enable_msi_spi() {
    use crate::arch_impl::aarch64::gic;

    let irq = NET_PCI_IRQ.load(Ordering::Relaxed);
    if irq == 0 {
        return;
    }

    // Read ISR to clear any pending device interrupt from init polling
    let state_ptr = &raw const NET_PCI_STATE;
    unsafe {
        if let Some(ref s) = *state_ptr {
            let _isr = reg_read_u8(s.bar0_virt, REG_ISR_STATUS);
        }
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

/// Whether the PCI net device is initialized
pub fn is_initialized() -> bool {
    DEVICE_INITIALIZED.load(Ordering::Acquire)
}
