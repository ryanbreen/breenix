//! A page's name is its file's, whose bytes need not be UTF-8. As text, each
//! byte that is not becomes a private-use character that no page has a
//! reason to contain, so that the name can be turned back into the file's.
use std::{ffi::OsString, os::unix::ffi::OsStringExt};

const BASE: u32 = 0x10_ff00;

/// The character that stands for a byte.
pub(crate) fn stand_in(byte: u8) -> char {
    char::from_u32(BASE + u32::from(byte)).unwrap()
}

/// The byte that a character stands for, if it does.
pub(crate) fn byte(c: char) -> Option<u8> {
    u8::try_from(u32::from(c).checked_sub(BASE)?)
        .ok()
        .filter(|b| !b.is_ascii())
}

pub fn decode(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len());
    for chunk in bytes.utf8_chunks() {
        text.push_str(chunk.valid());
        text.extend(chunk.invalid().iter().map(|&b| stand_in(b)));
    }
    text
}

pub fn encode(text: &str) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(text.len());
    for c in text.chars() {
        match byte(c) {
            Some(b) => bytes.push(b),
            None => bytes.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes()),
        }
    }
    bytes
}

/// The name of a page's file, without a compression suffix.
pub fn file(name: &str, extension: &str) -> OsString {
    OsString::from_vec(encode(&format!("{name}.{extension}")))
}
