//! The mouse of a program that asked for it: which buttons went down for the program, and what it
//! hears of them. This file does not call breengel or libbreenix.
#[allow(unused_imports)]
use super::selection::newer::Emulator as _;

/// The buttons by xterm's numbers.
pub const LEFT: u8 = 0;
pub const MIDDLE: u8 = 1;
pub const RIGHT: u8 = 2;
/// A move without a button, and what a move adds to the number of a button.
const NONE: u8 = 3;
const MOVE: u8 = 32;

/// What one tab's program has of the mouse. Each button that went down for the program comes up for
/// it too, whatever the others do.
#[derive(Default)]
pub struct Mouse {
    /// One bit for each button that is down.
    held: u8,
    /// The cell where the program last heard of the pointer.
    at: (usize, usize),
}

impl Mouse {
    pub fn holds(&self, button: u8) -> bool {
        self.held >> button & 1 != 0
    }

    pub fn holds_any(&self) -> bool {
        self.held != 0
    }

    /// A button went down for the program in the cell `at`, or came up. `modifiers` are as in
    /// `libvt::TermEmu::mouse`.
    pub fn button(&mut self, vt: &mut libvt::TermEmu, button: u8, pressed: bool, modifiers: u8, at: (usize, usize)) {
        self.held = self.held & !(1 << button) | u8::from(pressed) << button;
        self.at = at;
        vt.mouse(button | modifiers, !pressed, at.0, at.1);
    }

    /// The pointer is in the cell `at`. Of several buttons, a report has the first.
    pub fn moved(&mut self, vt: &mut libvt::TermEmu, modifiers: u8, at: (usize, usize)) {
        let button = if self.holds_any() { self.held.trailing_zeros() as u8 } else { NONE };
        self.at = at;
        vt.mouse(MOVE | button | modifiers, false, at.0, at.1);
    }

    /// The pointer is no longer the program's, so its buttons come up where it last was. Whether
    /// there were any.
    pub fn let_go(&mut self, vt: &mut libvt::TermEmu) -> bool {
        let held = self.holds_any();
        for button in [LEFT, MIDDLE, RIGHT] {
            if self.holds(button) {
                self.button(vt, button, false, 0, self.at);
            }
        }
        held
    }
}
