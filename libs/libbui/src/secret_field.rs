//! A secret typed into a form: one buffer of the longest password, allocated once and wiped
//! with volatile writes when it is cleared or dropped, so it stays out of growable strings.
//! `TextField::secret` keeps its text in one, and Preferences' sheets and the login screen hold
//! one themselves.

use alloc::boxed::Box;

/// The longest secret in bytes, as bu_crypt and the shared login input allow.
pub const MAX_SECRET: usize = 1024;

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
        let end = self.chars();
        self.replace(end, end, text);
    }
    /// Remove the last character.
    pub fn pop(&mut self) {
        let end = self.chars();
        self.replace(end.saturating_sub(1), end, "");
    }
    /// Put typed `text`, without its control characters, in the place of characters
    /// `start..end`. Text that would pass the limit is refused whole.
    pub fn replace(&mut self, start: usize, end: usize, text: &str) -> bool {
        let typed = || text.chars().filter(|c| !c.is_control());
        let size = typed().map(char::len_utf8).sum::<usize>();
        let (from, to) = (self.byte(start), self.byte(end.max(start)));
        let len = self.len - (to - from) + size;
        if len > MAX_SECRET {
            return false;
        }
        self.bytes.copy_within(to..self.len, from + size);
        if len < self.len {
            wipe(&mut self.bytes[len..self.len]);
        }
        let mut at = from;
        for c in typed() {
            let mut encoded = [0; 4];
            let part = c.encode_utf8(&mut encoded).as_bytes();
            self.bytes[at..at + part.len()].copy_from_slice(part);
            at += part.len();
            wipe(&mut encoded);
        }
        self.len = len;
        true
    }
    /// Where character `index` starts, or the end.
    fn byte(&self, index: usize) -> usize {
        let starts = self.bytes().iter().enumerate().filter(|(_, &b)| b & 0xc0 != 0x80);
        starts.map(|(at, _)| at).nth(index).unwrap_or(self.len)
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
        // SAFETY: `byte` is a valid, exclusive reference.
        unsafe { core::ptr::write_volatile(byte, 0) };
    }
}
