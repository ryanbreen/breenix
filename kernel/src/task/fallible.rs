//! Fallible allocation for process and thread lifecycle and signals (E1-13).
//!
//! Fork, clone, spawn and exec build what a new thread or image needs before
//! they publish it, so a refused allocation returns the call's errno before
//! the change (tools/kmem-host-tests/tests/e1_13_lifecycle.rs). These
//! helpers are the fallible forms of the boxes, shared pointers and strings
//! those builds make. They use only `alloc`, so
//! the host sweep (`tools/kmem-host-tests/tests/lifecycle_sweep.rs`) runs them
//! under an allocator that refuses each allocation in turn.

use alloc::{boxed::Box, string::String, sync::Arc, vec::Vec};
use core::fmt;

/// An allocation was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoMemory;

pub fn try_box<T>(value: T) -> Result<Box<T>, NoMemory> {
    Box::try_new(value).map_err(|_| NoMemory)
}

pub fn try_arc<T>(value: T) -> Result<Arc<T>, NoMemory> {
    Arc::try_new(value).map_err(|_| NoMemory)
}

/// A copy of `text`.
pub fn try_string(text: &str) -> Result<String, NoMemory> {
    let mut copy = String::new();
    copy.try_reserve_exact(text.len()).map_err(|_| NoMemory)?;
    copy.push_str(text);
    Ok(copy)
}

/// `format!`, with the string's room reserved before it is written: the
/// arguments are formatted once to measure them and once into the reserved
/// string.
pub fn try_format(args: fmt::Arguments<'_>) -> Result<String, NoMemory> {
    struct Measure(usize);
    impl fmt::Write for Measure {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            self.0 += text.len();
            Ok(())
        }
    }
    struct Reserved<'a>(&'a mut String);
    impl fmt::Write for Reserved<'_> {
        fn write_str(&mut self, text: &str) -> fmt::Result {
            if self.0.capacity() - self.0.len() < text.len() {
                return Err(fmt::Error);
            }
            self.0.push_str(text);
            Ok(())
        }
    }
    let mut measure = Measure(0);
    fmt::write(&mut measure, args).map_err(|_| NoMemory)?;
    let mut text = String::new();
    text.try_reserve_exact(measure.0).map_err(|_| NoMemory)?;
    fmt::write(&mut Reserved(&mut text), args).map_err(|_| NoMemory)?;
    Ok(text)
}

/// Append `value` to `buffer` in room a caller reserved earlier.
pub fn push_reserved<T>(buffer: &mut Vec<T>, value: T) {
    assert!(buffer.len() < buffer.capacity(), "push past the room reserved for it");
    buffer.push(value);
}

/// Give `held` the items of `moved` without allocating, keeping the spare
/// room a caller reserved in `held` when it has room for them, or else
/// `moved`'s, when that has room for `held`'s items. When neither has, `held`
/// becomes `moved` and its own items are dropped, as an assignment would.
pub fn merge_reserved<T>(held: &mut Vec<T>, mut moved: Vec<T>) {
    if held.capacity() - held.len() >= moved.len() {
        held.append(&mut moved);
    } else if moved.capacity() - moved.len() >= held.len() {
        moved.append(held);
        *held = moved;
    } else {
        *held = moved;
    }
}

/// `collect` into room reserved for `len` items first; items past `len` are
/// not taken.
pub fn try_collect<T>(items: impl Iterator<Item = T>, len: usize) -> Result<Vec<T>, NoMemory> {
    let mut out = Vec::new();
    out.try_reserve_exact(len).map_err(|_| NoMemory)?;
    for item in items.take(len) {
        out.push(item);
    }
    Ok(out)
}

/// A copy of `items`.
pub fn try_to_vec<T: Clone>(items: &[T]) -> Result<Vec<T>, NoMemory> {
    let mut copy = Vec::new();
    copy.try_reserve_exact(items.len()).map_err(|_| NoMemory)?;
    copy.extend_from_slice(items);
    Ok(copy)
}
