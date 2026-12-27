//! The resets that PC hardware documents apart from ACPI's register: the
//! chipset's Reset Control Register, then the keyboard controller's pulse.
//! Free of the kernel, so that `tests/pc_reset.rs` can follow the ports.

/// Intel 82371SB (PIIX3) 2.6.2 and ICH9 13.7.5: bit 1 chooses a hard reset,
/// and bit 2 going from 0 to 1 starts it.
const RESET_CONTROL: u16 = 0xcf9;
const HARD: u8 = 1 << 1;
const START: u8 = 1 << 2;

/// Intel 8042: status bit 1 says that the last byte written has not been taken
/// yet, and command 0xFE pulses output line 0, which a PC wires to RESET.
const KEYBOARD: u16 = 0x64;
const INPUT_FULL: u8 = 1 << 1;
const PULSE_RESET: u8 = 0xfe;

pub trait Ports {
    fn read(&mut self, port: u16) -> u8;
    fn write(&mut self, port: u16, value: u8);
}

/// Reads of the status port to wait for, of about a microsecond each: the
/// controller's own limit is 15 ms a byte, and a reset takes less.
const PATIENCE: usize = 50_000;

/// Give the machine time to act on a reset it was asked for.
pub fn settle(ports: &mut impl Ports) {
    for _ in 0..PATIENCE {
        ports.read(KEYBOARD);
    }
}

/// Ask each in turn. Returns only when neither reset the machine.
pub fn reset(ports: &mut impl Ports) {
    ports.write(RESET_CONTROL, HARD);
    ports.write(RESET_CONTROL, HARD | START);
    settle(ports);
    // A machine without the controller answers with all bits set, always full.
    for _ in 0..PATIENCE {
        if ports.read(KEYBOARD) & INPUT_FULL == 0 {
            break;
        }
    }
    ports.write(KEYBOARD, PULSE_RESET);
    settle(ports);
}
