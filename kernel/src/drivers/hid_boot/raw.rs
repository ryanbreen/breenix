//! What a HID report descriptor says of its interface, for the interfaces that
//! programs read and write themselves (`drivers::hidraw`).
//!
//! Source authority: HID 1.11 6.2.2 (items, the global and local states, and
//! collections) and the HID Usage Tables' Generic Desktop page. Pure:
//! `tests/hidraw_shape.rs` runs it.

use super::pointer::{Item, Items};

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
    /// It cannot be read to its end, so nobody knows what else is in it.
    broken: bool,
}

impl Shape {
    /// Read `descriptor` as far as it can be read.
    pub fn of(descriptor: &[u8]) -> Self {
        let mut shape = Self::default();
        let mut bits = [0u32; 256];
        let mut usage = None;
        let mut items = Items::new(descriptor);
        loop {
            let item = match items.next() {
                Ok(Some(item)) => item,
                Ok(None) => break,
                Err(_) => {
                    shape.broken = true;
                    break;
                }
            };
            let globals = items.globals;
            match item {
                Item::Global(8) => shape.numbered = true,
                // The first usage names the collection. One of four bytes has its page. The others
                // have the page at the collection, but some readers take the one at the usage.
                Item::Local(0, value, whole) if usage.is_none() => usage = Some((value, whole, globals.page)),
                Item::Main(10, value) => {
                    let named = usage.take().filter(|_| value & 0xff == 1);
                    let pages = named.map(|(value, whole, page)| match whole {
                        true => [value; 2],
                        false => [page, globals.page].map(|page| page << 16 | value),
                    });
                    for named in pages.into_iter().flatten() {
                        shape.keyboard |= matches!(named, KEYBOARD | KEYPAD | SYSTEM | CONSUMER);
                        shape.mouse |= named == MOUSE;
                    }
                }
                Item::Main(tag, _) => {
                    usage = None;
                    if tag == 8 {
                        let bits = &mut bits[usize::from(globals.id as u8)];
                        *bits = bits.saturating_add(globals.size.saturating_mul(globals.count));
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
            && !self.broken
            && match axes {
                Some("absolute") => true,
                Some("none") | None => !self.mouse,
                Some(_) => false,
            }
    }
}
