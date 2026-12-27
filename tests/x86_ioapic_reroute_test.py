#!/usr/bin/env python3
"""Move the I/O APIC's live routes to another processor while interrupts arrive.

`set_destination` is taken from kernel/src/arch_impl/x86_64/ioapic.rs and compiled as it
is, over a model of the redirection table. An edge arrives after each access to a
register. The 82093AA data sheet (3.2.4, Interrupt Mask) says that an edge on a masked
pin is ignored, and not held pending, so each one has to find its entry unmasked.
"""

from pathlib import Path
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[1]
SOURCE = (ROOT / "kernel/src/arch_impl/x86_64/ioapic.rs").read_text(encoding="utf-8")
START = SOURCE.index("pub fn set_destination(")

HARNESS = r"""
#![allow(dead_code)]
use std::cell::RefCell;
use std::sync::Mutex as Lock;

const MASKED: u32 = 1 << 16;
mod x86_64 { pub mod instructions { pub mod interrupts {
    pub fn without_interrupts<R>(f: impl FnOnce() -> R) -> R { f() }
} } }

struct Mutex<T>(Lock<T>);
impl<T> Mutex<T> {
    const fn new(value: T) -> Self { Self(Lock::new(value)) }
    fn lock(&self) -> std::sync::MutexGuard<'_, T> { self.0.lock().unwrap() }
}
#[derive(Clone, Copy)]
struct Controller;
#[derive(Clone, Copy)]
struct Route { controller: usize, pin: u32, low: u32 }
struct State { controllers: [Controller; 1], routes: [Option<Route>; 2] }
static STATE: Mutex<State> = Mutex::new(State {
    controllers: [Controller],
    routes: [Some(Route { controller: 0, pin: 1, low: 0x31 }), Some(Route { controller: 0, pin: 4, low: 0x34 })],
});

const LIVE: u32 = 1;
const OFF: u32 = 4;
thread_local! {
    static TABLE: RefCell<[u32; 0x40]> = const { RefCell::new([0; 0x40]) };
    /// The entry that each edge on the live pin found.
    static EDGES: RefCell<Vec<(u32, u32)>> = const { RefCell::new(Vec::new()) };
}
fn entry(pin: u32) -> (u32, u32) {
    TABLE.with_borrow(|table| (table[0x10 + 2 * pin as usize], table[0x11 + 2 * pin as usize]))
}
impl Controller {
    unsafe fn read(self, register: u32) -> u32 {
        let value = TABLE.with_borrow(|table| table[register as usize]);
        EDGES.with_borrow_mut(|edges| edges.push(entry(LIVE)));
        value
    }
    unsafe fn write(self, register: u32, value: u32) {
        TABLE.with_borrow_mut(|table| table[register as usize] = value);
        EDGES.with_borrow_mut(|edges| edges.push(entry(LIVE)));
    }
}

__SET_DESTINATION__

#[test]
fn a_live_route_takes_each_edge_while_it_moves() {
    TABLE.with_borrow_mut(|table| {
        table[0x10 + 2 * LIVE as usize] = 0x31;
        table[0x10 + 2 * OFF as usize] = 0x34 | MASKED;
    });
    set_destination(5);
    assert_eq!(entry(LIVE), (0x31, 5 << 24));
    assert_eq!(entry(OFF), (0x34 | MASKED, 5 << 24));
    EDGES.with_borrow(|edges| for edge in edges {
        assert!(matches!(edge, (0x31, 0 | 0x0500_0000)), "an edge found {edge:x?}");
    });
}
"""


def main():
    # The function ends at the first closing brace in the first column.
    function = SOURCE[START:SOURCE.index("\n}\n", START) + 3]
    with tempfile.TemporaryDirectory(prefix="ioapic-reroute-") as directory:
        source, binary = Path(directory) / "check.rs", Path(directory) / "check"
        source.write_text(HARNESS.replace("__SET_DESTINATION__", function), encoding="utf-8")
        subprocess.run(["rustc", "--edition=2021", "--test", str(source), "-o", str(binary)], check=True)
        subprocess.run([str(binary)], check=True)
    print("I/O APIC reroute passed")


if __name__ == "__main__":
    main()
