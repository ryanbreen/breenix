//! The console's key consumer (`docs/console/contract.md` sections 1.6, 5.5,
//! 7 and 9): the input core hands it each key event, and it acts on the
//! foreground terminal through the keymap (`keymap.rs`).
//!
//! It runs where the event was reported, in interrupt context or the xHCI
//! worker: it waits only on locks whose holders mask interrupts, and only tries
//! the others; it does not allocate and does not log. A switch is left for the render thread
//! (`vt::key_switch`); the scrollback view moves under the console's
//! interrupt-masked lock, as `VT_SCROLLVIEW` moves it; bytes go to the
//! foreground terminal's input.

use super::kbd::{self, Delivery};
use super::keymap::{self, Action, Lock, Target};
use super::vt::{self, VT_COUNT};
use crate::input::event::{Modifiers, PRESS, RELEASE, REPEAT};
use core::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};

/// Caps Lock, kept per terminal (section 9.1).
static CAPS: [AtomicBool; VT_COUNT] = [const { AtomicBool::new(false) }; VT_COUNT];
static NUM: AtomicBool = AtomicBool::new(false);
static SCROLL: AtomicBool = AtomicBool::new(false);

// Key codes in the console bindings fit in two words. Track each physical keyboard.
static CONSUMED: [[AtomicU64; 2]; crate::input::DEVICES] = [const { [const { AtomicU64::new(0) }; 2] }; crate::input::DEVICES];

pub(crate) fn detach(device: usize) {
    kbd::detach(device);
    if let Some(words) = CONSUMED.get(device) {
        for word in words { word.store(0, Ordering::Relaxed); }
    }
}

/// One key event. Returns how many bytes it sent the foreground terminal.
pub fn key(device: usize, code: u16, value: i32, modifiers: Modifiers, reserved: bool, source: crate::tty::InputSource) -> usize {
    use crate::input::host::diagnostics::{INPUT, Site};
    let at = (device == crate::input::Device::HostKeyboard.index())
        .then(|| INPUT.enter(Site::ConsoleKey));
    // A key press while the boot splash is up ends it and is otherwise ignored.
    if value == PRESS && super::splash::key() {
        return 0;
    }
    let fg = vt::foreground();
    let state = keymap::State {
        text: !vt::foreground_graphics(),
        caps: CAPS[fg - 1].load(Ordering::Relaxed),
        num: NUM.load(Ordering::Relaxed),
    };
    let consumed = if code < 128 && device < CONSUMED.len() {
        let word = &CONSUMED[device][code as usize / 64];
        let bit = 1u64 << (code % 64);
        if value == RELEASE {
            word.fetch_and(!bit, Ordering::Relaxed);
        } else if value == REPEAT && word.load(Ordering::Relaxed) & bit != 0 {
            return 0;
        }
        Some((word, bit))
    } else { None };
    let mut output = [0; kbd::OUTPUT];
    let delivery = if reserved || !state.text {
        if value == RELEASE { kbd::release_hidden(device, code); }
        Delivery::Fixed(keymap::action(code, value, modifiers, reserved, state))
    } else {
        kbd::translate(device, fg, code, value, modifiers, state, &mut output)
    };
    let action = match delivery {
        Delivery::String(n) => {
            if let Some(at) = &at { at.at(Site::Tty); }
            return output[..n].iter().take_while(|&&b| crate::tty::push_char_nonblock_from(b, source)).count();
        }
        Delivery::Fixed(action) => action,
    };
    if value == PRESS && (reserved || matches!(action, Action::Switch(..) | Action::Scroll(_) | Action::Lock(_) | Action::CtrlAltDel)) {
        if let Some((word, bit)) = consumed { word.fetch_or(bit, Ordering::Relaxed); }
    }
    if reserved && value == PRESS
        && (crate::input::event::KEY_F1 + 6..=crate::input::event::KEY_F1 + 7).contains(&code)
    {
        let n = usize::from(code - crate::input::event::KEY_F1) + 1;
        if vt::allocated(n) { vt::key_switch(n, 16 + (n - 7) as u8); }
        return 0;
    }
    match action {
        Action::None => 0,
        Action::Bytes(bytes) => {
            if let Some(at) = &at { at.at(Site::Tty); }
            bytes.as_slice().iter().filter(|&&byte| crate::tty::push_char_nonblock_from(byte, source)).count()
        }
        Action::Switch(target, chord) => {
            if let Some(at) = &at { at.at(Site::VtSwitch); }
            // Previous and next count from a switch a key asked for and the render thread has not made yet.
            let from = vt::key_switch_pending().unwrap_or(fg);
            let to = match target {
                Target::Vt(n) => n,
                Target::Previous | Target::Next => {
                    let step = if target == Target::Previous { VT_COUNT - 1 } else { 1 };
                    (1..=VT_COUNT).map(|i| (from - 1 + step * i) % VT_COUNT + 1)
                        .find(|&n| vt::allocated(n)).unwrap_or(fg)
                }
            };
            if vt::allocated(to) { vt::key_switch(to, chord); }
            0
        }
        Action::Scroll(back) => {
            let half = (vt::size(fg).1 / 2) as isize;
            vt::scroll_view(fg, if back { half } else { -half });
            0
        }
        Action::Lock(lock) => {
            let flag = match lock {
                Lock::Caps => &CAPS[fg - 1],
                Lock::Num => &NUM,
                Lock::Scroll => &SCROLL,
            };
            flag.fetch_xor(true, Ordering::Relaxed);
            0
        }
        Action::CtrlAltDel => {
            // Noted here; the render thread restarts or signals PID 1.
            crate::syscall::reboot::ctrl_alt_del_pressed();
            0
        }
    }
}

/// The flags that `KDSKBLED` gives a terminal as its defaults: kept for who asks.
static DEFAULTS: [AtomicU8; VT_COUNT] = [const { AtomicU8::new(0) }; VT_COUNT];

/// `KDGKBLED` on terminal `vt` (1-based): its lock flags in ioctl_kd(2)'s bits, and its
/// defaults in the next four.
pub fn flags(vt: usize) -> u8 {
    lock_flags(vt) | DEFAULTS[vt - 1].load(Ordering::Relaxed) << 4
}

/// `KDSKBLED`: both. Num Lock and Scroll Lock are those of every terminal.
pub fn set_flags(vt: usize, flags: u8) {
    use super::kd_ioctl::abi::{LED_CAP, LED_NUM, LED_SCR};
    CAPS[vt - 1].store(flags & LED_CAP != 0, Ordering::Relaxed);
    NUM.store(flags & LED_NUM != 0, Ordering::Relaxed);
    SCROLL.store(flags & LED_SCR != 0, Ordering::Relaxed);
    DEFAULTS[vt - 1].store(flags >> 4, Ordering::Relaxed);
}

fn lock_flags(vt: usize) -> u8 {
    super::requests::lock_lights(
        CAPS[vt - 1].load(Ordering::Relaxed),
        NUM.load(Ordering::Relaxed),
        SCROLL.load(Ordering::Relaxed),
    )
}

/// `KDSETLED`'s lights for each terminal, in ioctl_kd(2) bits, or `FOLLOW`
/// while they show its lock flags (the default, and after a higher bit).
static LIGHTS: [AtomicU8; VT_COUNT] = [const { AtomicU8::new(FOLLOW) }; VT_COUNT];
const FOLLOW: u8 = 0x80;

/// `KDGETLED` on terminal `vt` (1-based): the lights it shows, ioctl_kd(2) bits.
pub fn lights(vt: usize) -> u8 {
    match LIGHTS[vt - 1].load(Ordering::Relaxed) {
        FOLLOW => lock_flags(vt),
        set => set,
    }
}

/// `KDSETLED` on terminal `vt` (1-based); the caller sends a foreground
/// terminal's keyboards the new lights (`kd_ioctl`).
pub fn set_lights(vt: usize, arg: u64) {
    LIGHTS[vt - 1].store(super::requests::led_override(arg).unwrap_or(FOLLOW), Ordering::Relaxed);
}

/// The keyboard LEDs for the foreground terminal's lights, as a HID boot
/// keyboard's LED report orders them: bit 0 Num Lock, bit 1 Caps Lock (the
/// foreground terminal's), bit 2 Scroll Lock.
pub fn leds() -> u8 {
    super::requests::hid_report(lights(vt::foreground()))
}
