//! Loadable text keyboard, docs/console/contract.md §9.3.
//! Only ioctl writers take the writer lock. A reader pins one complete
//! generation, copies its result, then unpins before any terminal operation.
use super::{
    keymap::{self, Action, Bytes, Lock, State, Target},
    vt::VT_COUNT,
};
use crate::input::event::*;
use core::{
    cell::UnsafeCell,
    sync::atomic::{AtomicU16, AtomicU8, AtomicUsize, Ordering::SeqCst},
};

#[path = "../../../libs/libbreenix/src/kd.rs"]
pub(crate) mod abi;
use abi::*;

#[path = "kbd_ioctl.rs"]
pub(crate) mod ioctl;

const DEFAULT: u16 = 0xdfff; // internal, never an ioctl value
const COLUMNS: usize = 256;
const KEYS: usize = 256;
const FUNCTIONS: usize = 256;
pub(super) const OUTPUT: usize = 512; // longest string and optional ESC

struct Tables {
    entries: [[u16; KEYS]; COLUMNS],
    strings: [[u8; 512]; FUNCTIONS],
    loaded: [bool; FUNCTIONS],
    accents: Accents,
    codes: [u16; KEYS],
}

struct Bank {
    readers: AtomicUsize,
    tables: UnsafeCell<Tables>,
}

// SAFETY: read() pins before borrowing, update() only writes an unpublished,
// unpinned bank. No borrow escapes either closure.
unsafe impl Sync for Bank {}
static BANKS: [Bank; 2] = [const {
    Bank {
        readers: AtomicUsize::new(0),
        tables: UnsafeCell::new(Tables {
            entries: [[DEFAULT; KEYS]; COLUMNS],
            strings: [[0; 512]; FUNCTIONS],
            loaded: [false; FUNCTIONS],
            accents: Accents {
                count: 0,
                triples: [[0; 3]; 256],
            },
            codes: [DEFAULT; KEYS],
        }),
    }
}; 2];
static ACTIVE: AtomicUsize = AtomicUsize::new(0);
static WRITER: crate::sync::SpinLock<()> = crate::sync::SpinLock::new(());

fn read<R>(use_table: impl FnOnce(&Tables) -> R) -> R {
    // Prevent preemption while pinned, including on process-context reads.
    // With SeqCst a racing pin either precedes the writer's reader count check or
    // sees the intervening publication when it validates its slot.
    crate::arch_without_interrupts(|| loop {
        let i = ACTIVE.load(SeqCst);
        let bank = &BANKS[i];
        bank.readers.fetch_add(1, SeqCst);
        if ACTIVE.load(SeqCst) == i {
            // SAFETY: the verified pin excludes reuse until the decrement.
            let out = use_table(unsafe { &*bank.tables.get() });
            bank.readers.fetch_sub(1, SeqCst);
            return out;
        }
        bank.readers.fetch_sub(1, SeqCst);
    })
}

fn update(change: impl FnOnce(&mut Tables)) {
    let _writer = WRITER.lock();
    let old = ACTIVE.load(SeqCst);
    let next = &BANKS[old ^ 1];
    while next.readers.load(SeqCst) != 0 {
        core::hint::spin_loop();
    }
    // SAFETY: distinct static banks of plain data. No active reader can
    // access next until the store below. Copy directly between the two banks.
    unsafe {
        BANKS[old]
            .tables
            .get()
            .copy_to_nonoverlapping(next.tables.get(), 1);
        change(&mut *next.tables.get());
    }
    ACTIVE.store(old ^ 1, SeqCst);
}

// Contract §9.3. The low byte is the mode, with METABIT where Alt sets the high bit
// of a character. The remaining bits identify the VT lifetime so a revoked setter
// cannot overwrite the login default.
const LIFETIME: usize = !0xff;
const METABIT: usize = 0x80;
static MODE: [AtomicUsize; VT_COUNT] = [const { AtomicUsize::new(K_XLATE as usize) }; VT_COUNT];
// 0 means no pending accent. Store the Latin-1 byte plus one.
static ACCENT: [AtomicU16; VT_COUNT] = [const { AtomicU16::new(0) }; VT_COUNT];

pub(crate) fn reset(vt: usize) {
    let _ = MODE[vt - 1].fetch_update(SeqCst, SeqCst, |old| {
        Some((old & LIFETIME).wrapping_add(256) | usize::from(K_XLATE))
    });
    ACCENT[vt - 1].store(0, SeqCst);
}

// PC set 1, Phoenix System BIOS for IBM PC/XT/AT Computers and Compatibles,
// INT 09h character code tables. Contract §9.3 encodes E0 as bit 7.
const EXTENDED: &[(u16, u8)] = &[
    (KEY_KPENTER, 0x1c),
    (KEY_RIGHTCTRL, 0x1d),
    (KEY_KPSLASH, 0x35),
    (KEY_RIGHTALT, 0x38),
    (KEY_HOME, 0x47),
    (KEY_UP, 0x48),
    (KEY_PAGEUP, 0x49),
    (KEY_LEFT, 0x4b),
    (KEY_RIGHT, 0x4d),
    (KEY_END, 0x4f),
    (KEY_DOWN, 0x50),
    (KEY_PAGEDOWN, 0x51),
    (KEY_INSERT, 0x52),
    (KEY_DELETE, 0x53),
    (KEY_LEFTMETA, 0x5b),
    (KEY_RIGHTMETA, 0x5c),
];

fn scan(code: u16) -> Option<u8> {
    match code {
        1..=88 => Some(code as u8),
        _ => EXTENDED
            .iter()
            .find(|&&(k, _)| k == code)
            .map(|&(_, s)| s | 0x80),
    }
}

fn function_code(index: u8) -> Option<u16> {
    match index {
        0..=9 => Some(KEY_F1 + u16::from(index)),
        10..=11 => Some(KEY_F11 + u16::from(index - 10)),
        _ => None,
    }
}

// Weights from keymaps(5). The default right Alt retains the console's
// Alt bindings until a map assigns AltGr to it.
fn modifiers(table: u8) -> Modifiers {
    let mut held = 0;
    for (mask, key) in [
        (1 | 16 | 32, KEY_LEFTSHIFT),
        (4 | 64 | 128, KEY_LEFTCTRL),
        (8, KEY_LEFTALT),
    ] {
        if table & mask != 0 {
            held = update_modifiers(held, key, PRESS);
        }
    }
    Modifiers(held)
}

fn default_entry(table: u8, key: u16) -> u16 {
    match key {
        KEY_LEFTSHIFT | KEY_RIGHTSHIFT => return SHIFT,
        KEY_LEFTCTRL | KEY_RIGHTCTRL => return CONTROL,
        KEY_LEFTALT | KEY_RIGHTALT => return ALT,
        _ => {}
    }
    let m = modifiers(table);
    let state = State {
        text: true,
        caps: false,
        num: false,
    };
    if m.alt() && !m.ctrl() && (KEY_F1 + 6..=KEY_F1 + 7).contains(&key) {
        return CONSOLE_1 + key - KEY_F1;
    }
    if matches!(key, KEY_KP7..=KEY_KPDOT) {
        return SPECIAL + key;
    }
    match keymap::action(key, PRESS, m, false, state) {
        Action::Lock(Lock::Caps) => CAPS_LOCK,
        Action::Lock(Lock::Num) => NUM_LOCK,
        Action::Lock(Lock::Scroll) => SCROLL_LOCK,
        Action::Switch(Target::Previous, _) => DECR_CONSOLE,
        Action::Switch(Target::Next, _) => INCR_CONSOLE,
        Action::Switch(Target::Vt(n), _) => CONSOLE_1 + n as u16 - 1,
        Action::Scroll(true) => SCROLL_BACKWARD,
        Action::Scroll(false) => SCROLL_FORWARD,
        // Resolved again through the keymap when the key is translated.
        Action::CtrlAltDel => SPECIAL + key,
        Action::None => HOLE,
        Action::Bytes(bytes) => {
            if let Some(n) = function_key(key) {
                return (if m.alt() { META_F1 } else { F1 }) + u16::from(n - 1);
            }
            match bytes.as_slice() {
                &[b] if b.is_ascii_alphabetic() => LETTER + u16::from(b),
                &[b] => u16::from(b),
                &[0x1b, b] if b.is_ascii_alphabetic() => SPECIAL + key,
                &[0x1b, b] => META + u16::from(b),
                _ => SPECIAL + key,
            }
        }
    }
}

impl Tables {
    fn code(&self, s: u8) -> u16 {
        match self.codes[s as usize] {
            DEFAULT if s <= 88 => u16::from(s),
            DEFAULT => EXTENDED
                .iter()
                .find(|&&(_, b)| b | 0x80 == s)
                .map_or(0, |&(k, _)| k),
            k => k,
        }
    }

    fn entry(&self, table: u8, index: u8) -> u16 {
        match self.entries[table as usize][index as usize] {
            DEFAULT => default_entry(table, u16::from(index)),
            value => value,
        }
    }

    fn string(&self, index: u8) -> &[u8] {
        if !self.loaded[index as usize] {
            return function_code(index)
                .and_then(keymap::sequence)
                .unwrap_or_default();
        }
        let s = &self.strings[index as usize];
        &s[..s.iter().position(|&b| b == 0).unwrap_or(s.len())]
    }

    fn character(&self, vt: usize, ch: u16, unicode: bool) -> Action {
        let mut data = [0; 8];
        let mut n = 0;
        let mut emit = |value: u16| {
            if unicode {
                if let Some(c) = char::from_u32(value.into()) {
                    n += c.encode_utf8(&mut data[n..]).len();
                }
            } else if let Ok(byte) = u8::try_from(value) {
                data[n] = byte;
                n += 1;
            }
        };
        let pending = ACCENT[vt - 1].swap(0, SeqCst);
        if pending == 0 {
            emit(ch);
        } else {
            let dead = pending - 1;
            let triples = &self.accents.triples[..self.accents.count as usize];
            if let Some(&[_, _, result]) = triples
                .iter()
                .find(|&&[a, b, _]| u16::from(a) == dead && u16::from(b) == ch)
            {
                emit(result.into());
            } else {
                emit(dead);
                if ch != dead && ch != 32 {
                    emit(ch);
                }
            }
        }
        Action::Bytes(Bytes::of(&data[..n]))
    }
}

// Retain extra modifiers on ordinary keys across table replacement. The
// extra slot is the input stream's synthetic console keyboard (§9.3).
const DEVICES: usize = crate::input::DEVICES + 1;
static HELD: [[AtomicU8; KEYS]; DEVICES] = [const { [const { AtomicU8::new(0) }; KEYS] }; DEVICES];
static COUNTS: [AtomicUsize; 8] = [const { AtomicUsize::new(0) }; 8];

fn release(slot: &AtomicU8) {
    let previous = slot.swap(0, SeqCst);
    if previous != 0 {
        COUNTS[usize::from(previous - 1)].fetch_sub(1, SeqCst);
    }
}

pub(crate) fn detach(device: usize) {
    for slot in &HELD[device.min(DEVICES - 1)] {
        release(slot);
    }
}

// Physical modifiers already have a per-device union, including grab resets
// and lost-event recovery. Resolve their plain symbols from this generation.
fn column(map: &Tables, held: Modifiers, current: u16) -> u8 {
    let mut mask = 0;
    if held.0 != 0 {
        for key in [
            KEY_LEFTSHIFT,
            KEY_RIGHTSHIFT,
            KEY_LEFTCTRL,
            KEY_RIGHTCTRL,
            KEY_LEFTALT,
            KEY_RIGHTALT,
            KEY_LEFTMETA,
            KEY_RIGHTMETA,
        ] {
            if key == current || modifier_bit(key).unwrap_or(0) & held.0 == 0 {
                continue;
            }
            let code = scan(key).map_or(key, |s| map.code(s));
            let symbol = map.entry(0, code as u8);
            if code != 0 && (SHIFT..=CTRLR).contains(&symbol) {
                mask |= 1 << (symbol - SHIFT);
            }
        }
    }
    COUNTS.iter().enumerate().fold(mask, |bits, (i, count)| {
        bits | (u8::from(count.load(SeqCst) != 0) << i)
    })
}

pub(super) enum Delivery {
    Fixed(Action),
    String(usize),
}

/// The input core already intercepted physical Ctrl+Alt+Fn. Neither a
/// scancode assignment nor a disabled or raw keyboard can bypass that.
pub(super) fn translate(
    device: usize,
    vt: usize,
    physical: u16,
    value: i32,
    held: Modifiers,
    state: State,
    out: &mut [u8; OUTPUT],
) -> Delivery {
    use Delivery::Fixed;
    let Ok(index) = u8::try_from(physical) else {
        return Fixed(Action::None);
    };
    let slot = &HELD[device.min(DEVICES - 1)][index as usize];
    if value == RELEASE {
        release(slot);
    }
    let mode = MODE[vt - 1].load(SeqCst);
    let (mode, metabit) = (mode as u8 & !(METABIT as u8), mode & METABIT != 0);
    if mode == K_OFF {
        return Fixed(Action::None);
    }
    let scancode = scan(physical);
    let up = if value == RELEASE { 0x80 } else { 0 };
    if mode == K_RAW {
        return Fixed(match scancode {
            Some(s) if s >= 128 => Action::Bytes(Bytes::of(&[0xe0, (s & 127) | up])),
            Some(s) => Action::Bytes(Bytes::of(&[s | up])),
            None => Action::None,
        });
    }
    read(|map| {
        let code = scancode.map_or(physical, |s| map.code(s));
        if code == 0 {
            return Fixed(Action::None);
        }
        if mode == K_MEDIUMRAW {
            let bytes = if code < 128 {
                Bytes::of(&[code as u8 | up])
            } else {
                Bytes::of(&[up, 0x80 | (code >> 7) as u8, 0x80 | code as u8])
            };
            return Fixed(Action::Bytes(bytes));
        }
        if value == RELEASE {
            return Fixed(Action::None);
        }
        let table = column(map, held, physical);
        let mut symbol = map.entry(table, code as u8);
        if state.caps && (LETTER..META).contains(&symbol) {
            symbol = map.entry(table ^ 1, code as u8);
        }
        let low = symbol as u8;
        let once = |action| if value == PRESS { action } else { Action::None };
        Fixed(match symbol {
            HOLE => Action::None,
            SHIFT..=CTRLR => {
                let m = (symbol - SHIFT) as usize;
                if value == PRESS && modifier_bit(physical).is_none() {
                    COUNTS[m].fetch_add(1, SeqCst);
                    if slot
                        .compare_exchange(0, m as u8 + 1, SeqCst, SeqCst)
                        .is_err()
                    {
                        COUNTS[m].fetch_sub(1, SeqCst);
                    }
                }
                Action::None
            }
            CAPS_LOCK => once(Action::Lock(Lock::Caps)),
            NUM_LOCK => once(Action::Lock(Lock::Num)),
            SCROLL_LOCK => once(Action::Lock(Lock::Scroll)),
            DECR_CONSOLE => once(Action::Switch(Target::Previous, 12)),
            INCR_CONSOLE => once(Action::Switch(Target::Next, 13)),
            SCROLL_BACKWARD | SCROLL_FORWARD => once(Action::Scroll(symbol == SCROLL_BACKWARD)),
            0xd830..=0xd837 => {
                let n = symbol - CONSOLE_1 + 1;
                let chord = if n <= 6 { n - 1 } else { n + 7 };
                once(Action::Switch(Target::Vt(usize::from(n)), chord as u8))
            }
            F1..=0xd9ff | META_F1..=0xdeff => {
                let s = map.string(low);
                let prefix = usize::from(symbol >= META_F1 && !s.is_empty());
                if prefix != 0 {
                    out[0] = 0x1b;
                }
                out[prefix..prefix + s.len()].copy_from_slice(s);
                return Delivery::String(prefix + s.len());
            }
            DEAD..=0xdaff => {
                if value == PRESS {
                    ACCENT[vt - 1].store(u16::from(low) + 1, SeqCst);
                }
                Action::None
            }
            LETTER..=0xdbff => map.character(vt, low.into(), mode == K_UNICODE),
            META..=0xdcff if metabit => map.character(vt, u16::from(low) | 0x80, mode == K_UNICODE),
            META..=0xdcff => Action::Bytes(Bytes::of(&[0x1b, low])),
            SPECIAL..=0xddff => match keymap::action(low.into(), value, modifiers(table), false, state) {
                // Alt with a letter.
                Action::Bytes(bytes) if metabit && modifiers(table).alt() => match bytes.as_slice() {
                    &[0x1b, low] => map.character(vt, u16::from(low) | 0x80, mode == K_UNICODE),
                    _ => Action::Bytes(bytes),
                },
                action => action,
            },
            _ => map.character(vt, symbol, mode == K_UNICODE),
        })
    })
}

pub(super) fn release_hidden(device: usize, physical: u16) {
    if let Some(slot) = HELD[device.min(DEVICES - 1)].get(physical as usize) {
        release(slot);
    }
}
