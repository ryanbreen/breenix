//! The desktop's clipboard, as the text fields use it. libbui does not talk to the compositor:
//! breengel connects the real one when an app opens its window, and a field's Command X, C, and
//! V go through it. Until one is connected, those keys have no effect.

use alloc::string::String;
use core::ptr::null_mut;
use core::sync::atomic::{AtomicPtr, Ordering};

pub trait Clipboard: Sync {
    /// The text on the clipboard, if it has any and this window may read it.
    fn get(&self) -> Option<String>;
    /// Replace what is on the clipboard. False when it was refused.
    fn set(&self, text: &str) -> bool;
}

static CONNECTED: AtomicPtr<&'static dyn Clipboard> = AtomicPtr::new(null_mut());

/// Use `clipboard` for this process's text fields from now on.
pub fn connect(clipboard: &'static &'static dyn Clipboard) {
    CONNECTED.store(core::ptr::from_ref(clipboard).cast_mut(), Ordering::Release);
}

/// The one connected, for an app with a text of its own to edit.
pub fn connected() -> Option<&'static dyn Clipboard> {
    // SAFETY: the pointer is null or came from a `'static` reference in `connect`, and is only
    // read through.
    unsafe { CONNECTED.load(Ordering::Acquire).as_ref() }.copied()
}
