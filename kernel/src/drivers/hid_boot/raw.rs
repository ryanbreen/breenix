//! What a HID report descriptor says of its interface, for the interfaces that
//! programs read and write themselves (`drivers::hidraw`).
//!
//! Source authority: HID 1.11 6.2.2 (items, the global and local states, and
//! collections) and the HID Usage Tables' Generic Desktop page. Pure:
//! `tests/hidraw_shape.rs` runs it.

const MOUSE: u32 = 0x1_0002;
const KEYBOARD: u32 = 0x1_0006;
const KEYPAD: u32 = 0x1_0007;
/// The other keys of a keyboard: System Control, and the Consumer page's Consumer Control.
const SYSTEM: u32 = 0x1_0080;
const CONSUMER: u32 = 0xc_0001;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    /// Its reports start with their number.
    pub numbered: bool,
    /// The bytes of its longest input report, with the number.
    pub input: usize,
    keyboard: bool,
    mouse: bool,
}

impl Shape {
    /// Read `descriptor` as far as it is whole.
    pub fn of(descriptor: &[u8]) -> Self {
        let mut shape = Self::default();
        let mut bits = [0u32; 256];
        let (mut report, mut size, mut count) = (0usize, 0u32, 0u32);
        let (mut page, mut pushed, mut usage) = (0u32, 0u32, None);
        let mut at = 0;
        while let Some(&head) = descriptor.get(at) {
            if head == 0xfe {
                // A long item: its size, its tag, and that many bytes.
                at += 3 + usize::from(descriptor.get(at + 1).copied().unwrap_or(0));
                continue;
            }
            let length = [0, 1, 2, 4][usize::from(head & 3)];
            let Some(data) = descriptor.get(at + 1..at + 1 + length) else { break };
            at += 1 + length;
            let value = data.iter().rev().fold(0u32, |value, byte| value << 8 | u32::from(*byte));
            match head & 0xfc {
                0x04 => page = value,
                0x74 => size = value,
                0x94 => count = value,
                0x84 => {
                    shape.numbered = true;
                    report = usize::from(value as u8);
                }
                0xa4 => pushed = page,
                0xb4 => page = pushed,
                // The first usage names the collection. One of four bytes has its page.
                0x08 if usage.is_none() => usage = Some((value, length == 4)),
                0xa0 => {
                    let named = usage.take().map(|(value, whole)| if whole { value } else { page << 16 | value });
                    if value & 0xff == 1 {
                        shape.keyboard |= matches!(named, Some(KEYBOARD | KEYPAD | SYSTEM | CONSUMER));
                        shape.mouse |= named == Some(MOUSE);
                    }
                }
                main @ (0x80 | 0x90 | 0xb0 | 0xc0) => {
                    usage = None;
                    if main == 0x80 {
                        bits[report] = bits[report].saturating_add(size.saturating_mul(count));
                    }
                }
                _ => {}
            }
        }
        let longest = bits.iter().max().map_or(0, |bits| bits.div_ceil(8) as usize);
        shape.input = longest + usize::from(shape.numbered);
        shape
    }

    /// Whether programs may have the interface: not what is typed, and not a mouse.
    /// `axes` is the kind of a pointer's (`pointer::Layout::axes`), and None for an
    /// interface that is none. A tablet, which tells places, is one for both.
    pub fn is_for_programs(&self, axes: Option<&str>) -> bool {
        !self.keyboard
            && match axes {
                Some("absolute") => true,
                Some("none") | None => !self.mouse,
                Some(_) => false,
            }
    }
}
