//! PCI Local Bus 3.0 §§6.1–6.3 (64-byte header, command, status,
//! BARs and capability list). Offsets are measured in bytes.
//! Output for an empty pci.ids comes from the suite's Linux captures.
use std::io::{self, Write};

fn word(d: &[u8], i: usize) -> u16 {
    u16::from_le_bytes([d[i], d[i + 1]])
}
fn long(d: &[u8], i: usize) -> u64 {
    u64::from(word(d, i)) | (u64::from(word(d, i + 2)) << 16)
}

fn id(mode: usize, kind: &str, value: &str) -> String {
    match mode {
        0 => format!("{kind} {value}"),
        1 => value.into(),
        _ => format!("{kind} [{value}]"),
    }
}
pub(super) fn show(
    out: &mut dyn Write,
    d: &[u8],
    mode: usize,
    verbose: bool,
    kernel: bool,
) -> io::Result<()> {
    let device = |at| {
        id(
            mode,
            "Device",
            &format!("{:04x}:{:04x}", word(d, at), word(d, at + 2)),
        )
    };
    let class = id(mode, "Class", &format!("{:04x}", word(d, 10)));
    write!(out, " {class}: {}", device(0))?;
    if d[8] != 0 {
        write!(out, " (rev {:02x})", d[8])?
    }
    if verbose && d[9] != 0 {
        write!(out, " (prog-if {:02x})", d[9])?
    }
    writeln!(out)?;
    let header = d[14] & 0x7f;
    if kernel && header == 0 && !matches!(word(d, 44), 0 | 0xffff) {
        writeln!(out, "\tSubsystem: {}", device(44))?;
    }
    if !verbose {
        return Ok(());
    }
    let command = word(d, 4);
    let status = word(d, 6);
    write!(out, "\tFlags: ")?;
    for (set, flag) in [
        (command & 4 != 0, "bus master"),
        (command & 32 != 0, "VGA palette snoop"),
        (command & (1 << 7) != 0, "stepping"),
        (status & 32 != 0, "66MHz"),
        (status & 64 != 0, "user-definable features"),
        (command & (1 << 9) != 0, "fast Back2Back"),
    ] {
        if set {
            write!(out, "{flag}, ")?
        }
    }
    let speed = ["fast", "medium", "slow", "??"][usize::from((status >> 9) & 3)];
    write!(out, "{speed} devsel")?;
    if command & 4 != 0 {
        write!(out, ", latency {}", d[13])?
    }
    if d[60] != 0 {
        write!(out, ", IRQ {}", d[60])?
    }
    writeln!(out)?;
    let end = match header {
        0 => 40,
        1 => 24,
        _ => 20,
    };
    let mut i = 16;
    while i < end {
        let low = long(d, i);
        i += 4;
        if low == 0 || low == 0xffff_ffff {
            continue;
        }
        let port = low & 1 != 0;
        if port {
            write!(out, "\tI/O ports at {:04x}", low & !3)?;
        } else {
            let mut base = low & !15;
            let kind = match low & 6 {
                0 => "32-bit",
                2 => "low-1M",
                4 if i < end => {
                    base |= long(d, i) << 32;
                    i += 4;
                    "64-bit"
                }
                _ => "unknown",
            };
            let prefix = if low & 8 != 0 { "" } else { "non-" };
            write!(out, "\tMemory at {base:08x} ({kind}, {prefix}prefetchable)")?;
        }
        if command & (if port { 1 } else { 2 }) == 0 {
            write!(out, " [disabled]")?
        }
        writeln!(out)?;
    }
    if header == 1 {
        bridge(out, d)?
    }
    if header <= 1 {
        let rom = long(d, if header == 1 { 56 } else { 48 });
        if rom & !0x7ff != 0 && rom != 0xffff_ffff {
            let state = if rom & 1 == 0 { " [disabled]" } else { "" };
            writeln!(out, "\tExpansion ROM at {:08x}{state}", rom & !0x7ff)?;
        }
    }
    if status & 16 != 0 {
        capabilities(out, d, if header == 2 { 20 } else { 52 })?
    }
    Ok(())
}

// PCI-to-PCI Bridge Architecture 1.2 §3.2, Type 1 bus and window registers.
// Window limits include the last granule. BARs expose a base address.
// Probing BAR sizes would require writing to the device.
fn bridge(out: &mut dyn Write, d: &[u8]) -> io::Result<()> {
    writeln!(
        out,
        "\tBus: primary={:02x}, secondary={:02x}, subordinate={:02x}, sec-latency={}",
        d[24], d[25], d[26], d[27]
    )?;
    let mut window = |name: &str, base: u64, limit: u64, bits: usize| -> io::Result<()> {
        if base > limit {
            return Ok(());
        }
        let width = bits / 4;
        let mut size = u128::from(limit) - u128::from(base) + 1;
        let mut suffix = "";
        for unit in ["K", "M", "G", "T"] {
            if size % 1024 != 0 {
                break;
            }
            suffix = unit;
            size /= 1024;
        }
        writeln!(out,"\t{name} behind bridge: {base:0width$x}-{limit:0width$x} [size={size}{suffix}] [{bits}-bit]")
    };
    let wide = d[28] & 1 != 0;
    let port = |i: usize| {
        (u64::from(d[28 + i] & 0xf0) << 8)
            | if wide {
                u64::from(word(d, 48 + 2 * i)) << 16
            } else {
                0
            }
    };
    window("I/O", port(0), port(1) | 0xfff, if wide { 32 } else { 16 })?;
    for (name, at) in [("Memory", 32), ("Prefetchable memory", 36)] {
        let wide = at == 36 && d[at] & 1 != 0;
        let mem = |i: usize| {
            (u64::from(word(d, at + 2 * i) & 0xfff0) << 16)
                | if wide { long(d, 40 + 4 * i) << 32 } else { 0 }
        };
        window(name, mem(0), mem(1) | 0xfffff, if wide { 64 } else { 32 })?;
    }
    Ok(())
}

// Capability IDs from the PCI-SIG capability ID assignment table.
// PCI PM 1.2 §3.2, PCI Local Bus 3.0 §6.8 (MSI and MSI-X) and
// PCI Express Base 3.0 §7.8. Stop at a repeated or unreadable pointer.
fn capabilities(out: &mut dyn Write, d: &[u8], start: usize) -> io::Result<()> {
    let mut seen = [false; 256];
    let mut next = d[start];
    while next != 0 {
        let at = usize::from(next & !3);
        if at < 64 || seen[at] {
            return writeln!(out, "\tCapabilities: <invalid>");
        }
        seen[at] = true;
        let Some(cap) = d.get(at..at + 4) else {
            return writeln!(out, "\tCapabilities: <access denied>");
        };
        let control = word(cap, 2);
        let sign = |bit: u16| if control & bit == 0 { '-' } else { '+' };
        write!(out, "\tCapabilities: [{at:02x}] ")?;
        match cap[0] {
            1 => writeln!(out, "Power Management version {}", control & 7)?,
            5 => writeln!(
                out,
                "MSI: Enable{} Count={}/{} Maskable{} 64bit{}",
                sign(1),
                1u16 << ((control >> 4) & 7),
                1u16 << ((control >> 1) & 7),
                sign(256),
                sign(128)
            )?,
            9 => writeln!(out, "Vendor Specific Information: Len={:02x} <?>", cap[2])?,
            0x10 => {
                let kind = match (control >> 4) & 15 {
                    0 => "Endpoint",
                    1 => "Legacy Endpoint",
                    4 => "Root Port",
                    5 => "Upstream Port",
                    6 => "Downstream Port",
                    7 => "PCI-Express to PCI/PCI-X Bridge",
                    8 => "PCI/PCI-X to PCI-Express Bridge",
                    9 => "Root Complex Integrated Endpoint",
                    10 => "Root Complex Event Collector",
                    _ => "Unknown",
                };
                writeln!(out, "Express {kind}, IntMsgNum {}", control >> 9)?;
            }
            0x11 => writeln!(
                out,
                "MSI-X: Enable{} Count={} Masked{}",
                sign(0x8000),
                (control & 0x7ff) + 1,
                sign(0x4000)
            )?,
            n => writeln!(out, "#{n:02x} [{control:04x}]")?,
        }
        next = cap[1];
    }
    Ok(())
}

#[test]
fn verbose_flags_distinguish_command_enables_from_status() {
    // Single-bit headers from the pciutils 3.13.0 comparison in #3900.
    let flags = |command: u16, status: u16| {
        let mut header = [0; 64];
        header[4..6].copy_from_slice(&command.to_le_bytes());
        header[6..8].copy_from_slice(&status.to_le_bytes());
        let mut out = Vec::new();
        show(&mut out, &header, 0, true, true).unwrap();
        let text = String::from_utf8(out).unwrap();
        text.lines()
            .find_map(|s| s.strip_prefix("\tFlags: "))
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        [
            flags(0, 1 << 7),
            flags(1 << 9, 0),
            flags(1 << 7, 0),
            flags(1 << 3, 0),
            flags(1 << 4, 0)
        ],
        [
            "fast devsel",
            "fast Back2Back, fast devsel",
            "stepping, fast devsel",
            "fast devsel",
            "fast devsel"
        ]
    );
}
