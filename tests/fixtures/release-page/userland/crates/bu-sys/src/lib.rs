//! The sample's one package with unsafe code. Only three uses count: unsafe
//! in a comment, a string, or a character's neighborhood is text.
/* A nested /* unsafe */ comment, still unsafe. */
pub const TEXT: [&str; 2] = ["unsafe \" unsafe", r#"unsafe " unsafe"#];
pub const QUOTE: [char; 3] = ['"', '\'', '\u{22}'];

/// Read one byte.
///
/// # Safety
/// `at` must be readable.
pub unsafe fn read<'a>(at: *const u8) -> u8 {
    // SAFETY: the caller vouches for the pointer.
    unsafe { at.read() }
}

pub struct Shared(*const u8);
// SAFETY: the pointer is not read through.
unsafe impl Sync for Shared {}
