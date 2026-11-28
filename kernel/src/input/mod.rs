//! The input core, first slice (GUI plan section 5.1; `docs/console/contract.md`
//! section 9).
//!
//! Keyboard drivers report key events here and do no translation of their own:
//! a key code from the published `input-event-codes.h` and a value, 0 release,
//! 1 press, 2 repeat. The core derives the modifier state from those events,
//! the same way for each driver, and routes each event to its consumer. The
//! console keymap (`console::keys`) is the one consumer so far; the
//! window-manager effort adds the event ABI, `/dev/uinput`, grabs and the
//! compositor consumer here.
//!
//! `report_key` runs in interrupt handlers (PS/2, virtio-input) and in the xHCI
//! worker thread: it waits only on locks whose holders mask interrupts, and only
//! tries the others; it does not allocate and does not log.

pub mod control;
pub mod event;
pub mod hardware;
pub mod host;
pub mod pointer;
pub mod stream;

mod keyboard;

pub use keyboard::{has_pending_super_tap, poll_modifier_state, report_key, take_super_tap_count, Device};
pub(crate) use keyboard::DEVICES;
use keyboard::{observe_key, reset_keyboard};
