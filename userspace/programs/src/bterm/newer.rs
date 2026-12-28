//! What the terminal library can do since it follows `xterm-256color`. An older libvt lacks these
//! functions, and then the ones here say that nothing of it is there. A newer one has functions of
//! the same names, which Rust takes before a trait's. When no older one is built any more, this
//! file can go.
#![allow(dead_code)]

pub trait Cell {
    fn italic(&self) -> bool { false }
    fn struck(&self) -> bool { false }
    fn blinks(&self) -> bool { false }
}
impl Cell for libvt::Cell {}

pub trait Emulator {
    /// The marks over a cell's character that no character has together with it.
    fn marks(&self, _: &libvt::Cell) -> &[char] { &[] }
    /// 1 is a block, 2 a line below, 3 a line before, and 0 what we like.
    fn cursor_shape(&self) -> u8 { 0 }
    fn cursor_blinks(&self) -> bool { false }
    fn cursor_color(&self) -> Option<libvt::Color> { None }
    fn reversed(&self) -> bool { false }
    fn takes_mouse(&self) -> bool { false }
    fn mouse(&mut self, _event: u8, _released: bool, _x: usize, _y: usize) {}
    fn wheel(&mut self, _up: i32, _right: i32, _modifiers: u8, _x: usize, _y: usize) -> bool { false }
    fn focus(&mut self, _gained: bool) {}
    /// Whether the number pad's keys send codes where they would type.
    fn keypad_codes(&self, _num_lock: bool) -> bool { false }
    /// Whether the text of a row of the view goes on in the next one.
    fn view_wraps(&self, _y: usize) -> bool { false }
}
impl Emulator for libvt::TermEmu {}
