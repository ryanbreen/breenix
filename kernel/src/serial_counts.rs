//! What the serial lines have sent and received, for /proc/tty/driver/serial.
use core::fmt::{Result, Write};
use core::sync::atomic::{AtomicU64, Ordering::Relaxed};

/// The bytes that one line has sent and received since the start.
pub struct Counts {
    sent: AtomicU64,
    received: AtomicU64,
}
impl Counts {
    const fn new() -> Self {
        Self { sent: AtomicU64::new(0), received: AtomicU64::new(0) }
    }
    pub fn sent(&self, bytes: usize) {
        self.sent.fetch_add(bytes as u64, Relaxed);
    }
    pub fn received(&self, bytes: usize) {
        self.received.fetch_add(bytes as u64, Relaxed);
    }
}

/// The console's line, and on a PC that of the kernel's log, when it has one of its own.
pub static CONSOLE: Counts = Counts::new();
#[cfg(target_arch = "x86_64")]
pub static LOG: Counts = Counts::new();

/// A serial line: its number, its chip, where its registers are, and its interrupt, which is
/// 0 for a line that the kernel uses without one.
pub struct Line {
    pub number: u8,
    pub chip: &'static str,
    pub registers: Registers,
    pub irq: u32,
    pub counts: &'static Counts,
}
pub enum Registers {
    Port(u16),
    Memory(u64),
}

/// The lines in the form that Linux gives them and that sar(1) reads. A line without a chip
/// that answers has no counts.
pub fn report(out: &mut impl Write, lines: &[Line]) -> Result {
    out.write_str("serinfo:1.0 driver revision:\n")?;
    for line in lines {
        write!(out, "{}: uart:{} ", line.number, line.chip)?;
        match line.registers {
            Registers::Port(port) => write!(out, "port:{port:08X}")?,
            Registers::Memory(base) => write!(out, "mmio:0x{base:08X}")?,
        }
        write!(out, " irq:{}", line.irq)?;
        if line.chip != "unknown" {
            write!(out, " tx:{} rx:{}", line.counts.sent.load(Relaxed), line.counts.received.load(Relaxed))?;
        }
        out.write_str("\n")?;
    }
    Ok(())
}
