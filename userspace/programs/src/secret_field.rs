//! A secret typed into a form: one buffer of the longest password, allocated once
//! and wiped with volatile writes when it is cleared or dropped, so it stays out of
//! growable strings. Preferences' sheets and the login screen share it.

use crate::wire::MAX_SECRET;

pub struct SecretField {
    bytes: Box<[u8; MAX_SECRET]>,
    len: usize,
}

impl SecretField {
    pub fn new() -> Self {
        Self { bytes: Box::new([0; MAX_SECRET]), len: 0 }
    }
    /// Append typed text; input that would pass the limit is refused whole.
    pub fn push_str(&mut self, text: &str) {
        let typed = || text.chars().filter(|c| !c.is_control());
        if self.len + typed().map(char::len_utf8).sum::<usize>() > MAX_SECRET {
            return;
        }
        for c in typed() {
            let mut encoded = [0; 4];
            let part = c.encode_utf8(&mut encoded).as_bytes();
            self.bytes[self.len..self.len + part.len()].copy_from_slice(part);
            self.len += part.len();
            encoded.iter_mut().for_each(zero);
        }
    }
    /// Remove the last character.
    pub fn pop(&mut self) {
        while self.len > 0 {
            self.len -= 1;
            let byte = self.bytes[self.len];
            wipe(&mut self.bytes[self.len..self.len + 1]);
            if byte & 0xc0 != 0x80 {
                break;
            }
        }
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes[..self.len]
    }
    /// Characters typed (Unicode scalar values), what the dots show.
    pub fn chars(&self) -> usize {
        self.bytes().iter().filter(|&&b| b & 0xc0 != 0x80).count()
    }
    pub fn clear(&mut self) {
        wipe(&mut self.bytes[..]);
        self.len = 0;
    }
}

impl Default for SecretField {
    fn default() -> Self {
        Self::new()
    }
}

impl Drop for SecretField {
    fn drop(&mut self) {
        self.clear();
    }
}

/// Overwrite with zeros through volatile writes, which the compiler keeps.
pub fn wipe(bytes: &mut [u8]) {
    for byte in bytes.iter_mut() {
        zero(byte);
    }
}

fn zero(byte: &mut u8) {
    // SAFETY: `byte` is a valid, exclusive reference.
    unsafe { core::ptr::write_volatile(byte, 0) };
}
