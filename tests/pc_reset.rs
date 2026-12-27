//! The ports a PC without an ACPI reset register is reset through, in order.
#[path = "../kernel/src/drivers/pc_reset.rs"]
mod pc_reset;

use pc_reset::Ports;

struct Machine {
    writes: Vec<(u16, u8)>,
    /// Status reads that still find the keyboard controller's buffer full.
    busy: usize,
    reads: usize,
}

impl Ports for Machine {
    fn read(&mut self, port: u16) -> u8 {
        assert_eq!(port, 0x64);
        self.reads += 1;
        if self.writes.len() == 2 && self.busy > 0 {
            self.busy -= 1;
            return 0xff;
        }
        0
    }

    fn write(&mut self, port: u16, value: u8) {
        if port == 0x64 {
            assert!(self.busy == 0 || self.reads >= 100_000, "the controller had not taken the last byte");
        }
        self.writes.push((port, value));
    }
}

#[test]
fn the_chipset_comes_first_and_then_the_keyboard_controller() {
    // Idle, slow, and absent (each read is 0xff).
    for busy in [0, 60_000, usize::MAX] {
        let mut machine = Machine { writes: vec![], busy, reads: 0 };
        pc_reset::reset(&mut machine);
        assert_eq!(machine.writes, [(0xcf9, 0x02), (0xcf9, 0x06), (0x64, 0xfe)]);
    }
}
