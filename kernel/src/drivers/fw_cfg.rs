//! QEMU fw_cfg device driver
//!
//! Reads configuration data passed from the host via QEMU's `-fw_cfg` option.
//! On the ARM64 virt machine, fw_cfg is at MMIO base 0x09020000; on x86-64 it is
//! the I/O ports 0x510 (selector) and 0x511 (data), present only when the
//! signature reads "QEMU".
//!
//! Usage from run.sh:
//!   -fw_cfg name=opt/breenix/resolution,string=1728x1080   (or 3456x2160@2, with its scale)

#[cfg(target_arch = "aarch64")]
use crate::arch_impl::aarch64::mmio::{read8, write16};

/// MMIO base address for fw_cfg on QEMU ARM64 virt machine
#[cfg(target_arch = "aarch64")]
const FW_CFG_BASE: u64 = 0x0902_0000;

/// fw_cfg register offsets
#[cfg(target_arch = "aarch64")]
const FW_CFG_DATA: u64 = 0x000;
#[cfg(target_arch = "aarch64")]
const FW_CFG_SELECTOR: u64 = 0x008;

/// fw_cfg I/O ports on x86-64
#[cfg(target_arch = "x86_64")]
const FW_CFG_PORT_SELECTOR: u16 = 0x510;
#[cfg(target_arch = "x86_64")]
const FW_CFG_PORT_DATA: u16 = 0x511;

/// Well-known selectors
#[cfg(target_arch = "x86_64")]
const FW_CFG_SIGNATURE: u16 = 0x0000;
const FW_CFG_FILE_DIR: u16 = 0x0019;

/// Convert physical address to virtual (kernel high-half mapping)
#[cfg(target_arch = "aarch64")]
#[inline]
fn fw_cfg_virt(offset: u64) -> *mut u8 {
    let phys = FW_CFG_BASE + offset;
    (phys + crate::memory::physical_memory_offset().as_u64()) as *mut u8
}

/// Write the selector register (16-bit big-endian)
#[cfg(target_arch = "aarch64")]
#[inline]
fn select(sel: u16) {
    unsafe {
        let addr = fw_cfg_virt(FW_CFG_SELECTOR) as *mut u16;
        write16(addr, sel.to_be());
    }
}

/// Write the selector port (16-bit, host order)
#[cfg(target_arch = "x86_64")]
#[inline]
fn select(sel: u16) {
    use x86_64::instructions::port::Port;
    unsafe { Port::<u16>::new(FW_CFG_PORT_SELECTOR).write(sel) }
}

/// Read one byte from the data register
#[cfg(target_arch = "aarch64")]
#[inline]
fn read_byte() -> u8 {
    unsafe { read8(fw_cfg_virt(FW_CFG_DATA)) }
}

/// Read one byte from the data port
#[cfg(target_arch = "x86_64")]
#[inline]
fn read_byte() -> u8 {
    use x86_64::instructions::port::Port;
    unsafe { Port::<u8>::new(FW_CFG_PORT_DATA).read() }
}

/// Whether the fw_cfg device is there to read. ARM64 callers check
/// `platform_config::is_qemu()` first; on x86-64 the signature says.
#[cfg(target_arch = "aarch64")]
fn answers() -> bool {
    true
}

/// Whether a launcher of Breenix's started this machine (`fw_cfg_names`). On any
/// other, and on one that stands in for another (`opt/breenix/stand-in`), the kernel
/// does all that it does on a machine of its own: the log's port, DHCP, the write
/// fence, and the timers. So a disk made for such a machine is tried as it will run.
#[cfg(target_arch = "x86_64")]
pub fn present() -> bool {
    use core::sync::atomic::{AtomicU8, Ordering};
    const UNKNOWN: u8 = 0;
    const NO: u8 = 1;
    const YES: u8 = 2;
    static OURS: AtomicU8 = AtomicU8::new(UNKNOWN);
    match OURS.load(Ordering::Relaxed) {
        UNKNOWN => {
            let ours = {
                let _transaction = TRANSACTION.lock();
                super::fw_cfg_names::launched_by_us(directory())
            };
            OURS.store(if ours { YES } else { NO }, Ordering::Relaxed);
            ours
        }
        known => known == YES,
    }
}

/// Whether the fw_cfg device answers with the "QEMU" signature.
#[cfg(target_arch = "x86_64")]
fn answers() -> bool {
    select(FW_CFG_SIGNATURE);
    let mut signature = [0u8; 4];
    read_bytes(&mut signature);
    &signature == b"QEMU"
}

/// Read n bytes sequentially from the data register
fn read_bytes(buf: &mut [u8]) {
    for b in buf.iter_mut() {
        *b = read_byte();
    }
}

/// Read a big-endian u32 from data register (4 sequential byte reads)
fn read_be32() -> u32 {
    let mut buf = [0u8; 4];
    read_bytes(&mut buf);
    u32::from_be_bytes(buf)
}

/// Read a big-endian u16 from data register
fn read_be16() -> u16 {
    let mut buf = [0u8; 2];
    read_bytes(&mut buf);
    u16::from_be_bytes(buf)
}

/// Selector and byte cursor are shared by all CPUs for the whole transaction.
static TRANSACTION: spin::Mutex<()> = spin::Mutex::new(());

/// An entry of the file directory: { be32 size, be16 select, u16 reserved, char[56] name }
struct Entry {
    size: u32,
    selector: u16,
    name: [u8; 56],
}

impl AsRef<str> for Entry {
    /// The name, which ends at its first zero byte.
    fn as_ref(&self) -> &str {
        let len = self.name.iter().position(|&b| b == 0).unwrap_or(self.name.len());
        core::str::from_utf8(&self.name[..len]).unwrap_or("")
    }
}

/// More entries than any QEMU's directory has.
const MOST_ENTRIES: u32 = 1024;

/// The file directory, read as the iterator goes. The caller holds `TRANSACTION`.
fn directory() -> impl Iterator<Item = Entry> {
    let count = if answers() {
        select(FW_CFG_FILE_DIR);
        // A machine that only copies the device may answer with all ones here.
        read_be32().min(MOST_ENTRIES)
    } else {
        0
    };
    (0..count).map(|_| {
        let size = read_be32();
        let selector = read_be16();
        let _reserved = read_be16();
        let mut name = [0u8; 56];
        read_bytes(&mut name);
        Entry { size, selector, name }
    })
}

/// Look up a named file in fw_cfg and read its contents into buf (as much as
/// fits). Returns the file's full size, or 0 if it is not found.
pub fn read_file(name: &str, buf: &mut [u8]) -> usize {
    let _transaction = TRANSACTION.lock();
    let Some(entry) = directory().find(|entry| entry.as_ref() == name) else {
        return 0;
    };
    let to_read = core::cmp::min(entry.size as usize, buf.len());
    select(entry.selector);
    read_bytes(&mut buf[..to_read]);
    entry.size as usize
}

/// Read a string value from fw_cfg. Returns None if not found. A value too long
/// to read whole comes back cut short and ending in "...", so no caller mistakes
/// it for the value that was given.
pub fn read_string(name: &str) -> Option<alloc::string::String> {
    let mut buf = [0u8; 256];
    let size = read_file(name, &mut buf);
    if size == 0 {
        return None;
    }
    let n = size.min(buf.len());
    // Trim any trailing null/whitespace
    let s = core::str::from_utf8(&buf[..n]).ok()?;
    let s = s.trim_end_matches('\0').trim();
    let mut value = alloc::string::String::new();
    value.try_reserve_exact(s.len() + 3 * usize::from(size > buf.len())).ok()?;
    value.push_str(s);
    if size > buf.len() {
        value.push_str("...");
    }
    Some(value)
}
