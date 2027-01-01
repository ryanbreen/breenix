//! Text keyboard ABI. Request numbers from Debian buster ioctl_list(2),
//! modes and wire fields from ioctl_kd(2). Breenix choices in
//! docs/console/contract.md §9.3. Shared with the kernel.

pub const KDGKBMODE: u64 = 0x4b44;
pub const KDSKBMODE: u64 = 0x4b45;
pub const KDGKBENT: u64 = 0x4b46;
pub const KDSKBENT: u64 = 0x4b47;
pub const KDGKBSENT: u64 = 0x4b48;
pub const KDSKBSENT: u64 = 0x4b49;
pub const KDGKBDIACR: u64 = 0x4b4a;
pub const KDSKBDIACR: u64 = 0x4b4b;
pub const KDGETKEYCODE: u64 = 0x4b4c;
pub const KDSETKEYCODE: u64 = 0x4b4d;

pub const KDGKBMETA: u64 = 0x4b62;
pub const KDSKBMETA: u64 = 0x4b63;
pub const KDGKBLED: u64 = 0x4b64;
pub const KDSKBLED: u64 = 0x4b65;

/// What Alt does to a character: it sets the high bit, or puts an escape before it.
pub const K_METABIT: u8 = 3;
pub const K_ESCPREFIX: u8 = 4;

pub const K_RAW: u8 = 0;
pub const K_XLATE: u8 = 1;
pub const K_MEDIUMRAW: u8 = 2;
pub const K_UNICODE: u8 = 3;
pub const K_OFF: u8 = 4;

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct KbEntry {
    pub table: u8,
    pub index: u8,
    pub value: u16,
}

#[repr(C)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct KbString {
    pub function: u8,
    pub string: [u8; 512],
}

#[repr(C)]
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct Accents {
    pub count: u32,
    /// (diacritic, base, result), each a single Latin-1 byte.
    pub triples: [[u8; 3]; 256],
}

#[repr(C)]
#[derive(Clone, Copy, Default, Debug, Eq, PartialEq)]
pub struct Keycode {
    pub scancode: u32,
    pub keycode: u32,
}

// Breenix action values, contract §9.3. Names and modifier order from keymaps(5).
pub const HOLE: u16 = 0xd800;
pub const SHIFT: u16 = 0xd801;
// Consecutive actions in order of increasing modifier weight.
pub const ALTGR: u16 = SHIFT + 1;
pub const CONTROL: u16 = ALTGR + 1;
pub const ALT: u16 = CONTROL + 1;
pub const SHIFTL: u16 = ALT + 1;
pub const SHIFTR: u16 = SHIFTL + 1;
pub const CTRLL: u16 = SHIFTR + 1;
pub const CTRLR: u16 = CTRLL + 1;
pub const CAPS_LOCK: u16 = 0xd810;
pub const NUM_LOCK: u16 = 0xd811;
pub const SCROLL_LOCK: u16 = 0xd812;
pub const DECR_CONSOLE: u16 = 0xd820;
pub const INCR_CONSOLE: u16 = 0xd821;
pub const SCROLL_BACKWARD: u16 = 0xd822;
pub const SCROLL_FORWARD: u16 = 0xd823;
pub const CONSOLE_1: u16 = 0xd830;
pub const F1: u16 = 0xd900;
pub const DEAD: u16 = 0xda00;
pub const LETTER: u16 = 0xdb00;
pub const META: u16 = 0xdc00;
pub const SPECIAL: u16 = 0xdd00;
pub const META_F1: u16 = 0xde00;
