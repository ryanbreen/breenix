//! What the firmware's fixed ACPI tables say about the platform, read once at
//! boot before the TSC is calibrated: the root table's census, and from the
//! FADT the power-management timer, the reset register and whether MSI may be
//! used. Each firmware takes this path, QEMU's included.
use core::fmt::Write;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use super::acpi::{self, GenericAddress};

/// The validated firmware reset register and value.
static RESET: spin::Once<(GenericAddress, u8)> = spin::Once::new();

/// How the firmware says that this machine is turned off.
static SOFT_OFF: spin::Once<acpi::SoftOff> = spin::Once::new();

/// The PM timer's system I/O port, or 0 when the FADT names no timer in I/O
/// space.
static PM_TIMER_PORT: AtomicU32 = AtomicU32::new(0);
static PM_TIMER_32BIT: AtomicBool = AtomicBool::new(false);
/// Cleared when the FADT's IA-PC boot flags say MSI is not supported.
static MSI_ALLOWED: AtomicBool = AtomicBool::new(true);

/// A fixed-capacity line: a census longer than this is cut at a signature
/// boundary and says so.
struct Line {
    bytes: [u8; 240],
    len: usize,
}

impl Line {
    const fn new() -> Self {
        Self { bytes: [0; 240], len: 0 }
    }

    fn as_str(&self) -> &str {
        core::str::from_utf8(&self.bytes[..self.len]).unwrap_or("[acpi] tables: <unprintable>")
    }
}

impl Write for Line {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let end = self.len + s.len();
        if end > self.bytes.len() {
            return Err(core::fmt::Error);
        }
        self.bytes[self.len..end].copy_from_slice(s.as_bytes());
        self.len = end;
        Ok(())
    }
}

/// A Generic Address as `io:0x...` or `mem:0x...`.
struct Gas(GenericAddress);

impl core::fmt::Display for Gas {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.0.space {
            0 => write!(f, "mem:{:#x}", self.0.address),
            1 => write!(f, "io:{:#x}", self.0.address),
            space => write!(f, "space{}:{:#x}", space, self.0.address),
        }
    }
}

/// Print the table census and the FADT line, and record what later code reads.
pub fn init(rsdp: Option<u64>, physical_memory_offset: u64) {
    acpi::keep_root(rsdp);
    let mut line = Line::new();
    let _ = line.write_str("[acpi] tables:");
    let mut cut = false;
    let visited = acpi::visit_table_signatures(rsdp, physical_memory_offset, |signature| {
        if cut {
            return;
        }
        let printable = signature.iter().all(|byte| byte.is_ascii_graphic());
        let text = if printable {
            core::str::from_utf8(&signature).unwrap_or("????")
        } else {
            "????"
        };
        let before = line.len;
        if write!(line, " {text}").is_err() {
            line.len = before;
            cut = true;
        }
    });
    match visited {
        Some(_) if cut => log::info!("{} (and more)", line.as_str()),
        Some(_) => log::info!("{}", line.as_str()),
        None => log::info!("[acpi] table census unavailable (no usable RSDP or root table)"),
    }

    let Some(fadt) = acpi::read_fadt(rsdp, physical_memory_offset) else {
        log::info!("[acpi] fadt absent or invalid");
        return;
    };
    if let Some((mut gas, value)) = fadt.reset.filter(|(g, _)| g.bit_width == 8 && g.bit_offset == 0 && g.access_size <= 1) {
        let supported = match gas.space {
            1 => gas.address <= 0xffff,
            0 => match crate::memory::map_mmio(gas.address, 1) {
                Ok(mapped) => { gas.address = mapped as u64; true }
                Err(_) => false,
            },
            _ => false,
        };
        if supported { RESET.call_once(|| (gas, value)); }
    }
    if let Some(soft_off) = acpi::read_soft_off(rsdp, physical_memory_offset) {
        SOFT_OFF.call_once(|| soft_off);
    }
    if let Some(tables) = acpi::read_power_tables(rsdp, physical_memory_offset) {
        log_power_tables(&tables);
    }
    if fadt.msi_not_supported() {
        MSI_ALLOWED.store(false, Ordering::Release);
    }
    let timer = fadt.pm_timer.filter(|_| !fadt.hardware_reduced());
    if let Some(port) = timer.filter(|gas| gas.space == 1 && gas.address <= 0xffff) {
        PM_TIMER_PORT.store(port.address as u32, Ordering::Release);
        PM_TIMER_32BIT.store(fadt.pm_timer_32bit, Ordering::Release);
    }
    let mut pm_timer = Line::new();
    let _ = match timer {
        Some(gas) => write!(pm_timer, "{} bits={}", Gas(gas), if fadt.pm_timer_32bit { 32 } else { 24 }),
        None => pm_timer.write_str("none"),
    };
    let mut reset = Line::new();
    let _ = match fadt.reset {
        Some((register, value)) => write!(reset, "{} value={:#x}", Gas(register), value),
        None => reset.write_str("none"),
    };
    log::info!(
        "[acpi] fadt rev={} sci={} pm_timer={} reset={} boot_arch={:#06x} msi={}",
        fadt.revision,
        fadt.sci_interrupt,
        pm_timer.as_str(),
        reset.as_str(),
        fadt.boot_arch,
        if fadt.msi_not_supported() { "not-supported" } else { "allowed" }
    );
}

/// One line with everything that decides whether this machine can turn itself off.
fn log_power_tables(tables: &acpi::PowerTables) {
    let mut line = Line::new();
    for (name, address) in ["pm1a", "pm1b"].into_iter().zip(tables.control) {
        let _ = match u16::try_from(address) {
            Ok(0) => write!(line, "{name}=none "),
            // SAFETY: the FADT names the port as this control register, whose reads change nothing.
            Ok(port) if tables.ports => write!(line, "{name}=io:{port:#x} reads {:#06x} ",
                unsafe { x86_64::instructions::port::Port::<u16>::new(port).read() }),
            _ => write!(line, "{name}={address:#x} not a port "),
        };
    }
    let _ = write!(line, "smi_cmd={:#x} acpi_enable={:#x} _S5_=", tables.smi_command, tables.acpi_enable);
    let signature = |table: [u8; 4]| table.map(char::from);
    if tables.soft_off.table == [0; 4] {
        let _ = line.write_str("none");
    } else {
        for letter in signature(tables.soft_off.table) {
            let _ = line.write_char(letter);
        }
        for byte in tables.soft_off.bytes {
            let _ = write!(line, " {byte:02x}");
        }
    }
    if let Some((table, at)) = tables.soft_off.unread {
        let [a, b, c, d] = signature(table);
        let _ = write!(line, " unread={a}{b}{c}{d}+{at:#x}");
    }
    log::info!("[acpi] power-off {}: {}", if SOFT_OFF.get().is_some() { "known" } else { "unknown" }, line.as_str());
}

/// The PM timer's I/O port and whether it counts 32 bits, when the FADT names
/// one in system I/O space.
pub fn pm_timer() -> Option<(u16, bool)> {
    let port = PM_TIMER_PORT.load(Ordering::Acquire);
    (port != 0).then(|| (port as u16, PM_TIMER_32BIT.load(Ordering::Acquire)))
}

/// Whether the FADT permits MSI (an absent FADT does not forbid it).
pub fn msi_allowed() -> bool {
    MSI_ALLOWED.load(Ordering::Acquire)
}

struct ResetPorts;

impl crate::drivers::pc_reset::Ports for ResetPorts {
    fn read(&mut self, port: u16) -> u8 {
        // SAFETY: only the keyboard controller's status, which has no effect.
        unsafe { x86_64::instructions::port::Port::new(port).read() }
    }

    fn write(&mut self, port: u16, value: u8) {
        // SAFETY: the machine is being reset, and nothing else runs here.
        unsafe { x86_64::instructions::port::Port::new(port).write(value) }
    }
}

/// ACPI 6.5 section 4.8.3.6: an 8-bit access at the FADT's reset address, if the
/// firmware names one; then the resets that PC hardware has without ACPI; and
/// last a triple fault, which shuts the processor down and so resets a PC.
/// No locks or allocation: panic uses the same way.
pub fn reset() -> ! {
    x86_64::instructions::interrupts::disable();
    if let Some((gas, value)) = RESET.get() {
        unsafe {
            match gas.space {
                1 => x86_64::instructions::port::Port::<u8>::new(gas.address as u16).write(*value),
                0 => core::ptr::write_volatile(gas.address as *mut u8, *value),
                _ => {}
            }
        }
        crate::drivers::pc_reset::settle(&mut ResetPorts);
    }
    crate::drivers::pc_reset::reset(&mut ResetPorts);
    let none = x86_64::structures::DescriptorTablePointer { limit: 0, base: x86_64::VirtAddr::zero() };
    // SAFETY: with no vectors, the breakpoint, the fault it causes, and the
    // double fault after it have no handler, and the processor stops.
    unsafe {
        x86_64::instructions::tables::lidt(&none);
        core::arch::asm!("int3");
    }
    loop { x86_64::instructions::hlt(); }
}

/// Whether `power_off` can turn this machine off: the firmware's tables say how, and it
/// has given the PM1 registers over. The caller asks while it can still go back.
pub fn prepare_power_off() -> bool {
    use x86_64::instructions::port::Port;
    SOFT_OFF.get().is_some_and(|off| off.take_over(
        // SAFETY: the FADT names these ports for these uses.
        |port| unsafe { Port::new(port).read() },
        |port, value| unsafe { Port::new(port).write(value) },
    ))
}

/// ACPI 6.5 section 16.1.7: write the sleep type of S5 with SLP_EN to the PM1 control
/// registers, which `prepare_power_off` has made the kernel's.
pub fn power_off() -> ! {
    use x86_64::instructions::port::Port;
    const SLP_EN: u16 = 1 << 13;
    x86_64::instructions::interrupts::disable();
    if let Some(off) = SOFT_OFF.get() {
        let ports = || off.control.iter().zip(off.sleep_type).filter_map(|(port, kind)| Some((Port::<u16>::new((*port)?), kind)));
        for enable in [0, SLP_EN] {
            for (mut port, kind) in ports() {
                unsafe {
                    let kept = port.read() & !(7 << 10 | SLP_EN);
                    port.write(kept | u16::from(kind) << 10 | enable);
                }
            }
        }
    }
    loop { x86_64::instructions::hlt(); }
}
