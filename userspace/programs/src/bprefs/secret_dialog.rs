//! Text and secret fields for Preferences' sheets. A secret lives in one
//! buffer of the longest password, allocated once and wiped with volatile
//! writes when it is cleared or dropped. It is kept out of growable strings,
//! drawn as dots, and the UI tree reports its length in place of its value.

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

/// A plain text field, such as a full or account name.
#[derive(Default)]
pub struct TextField {
    pub text: String,
    pub max_chars: usize,
}

impl TextField {
    pub fn new(max_chars: usize) -> Self {
        Self { text: String::new(), max_chars }
    }
    pub fn push_str(&mut self, text: &str) {
        for c in text.chars().filter(|c| !c.is_control()) {
            if self.text.chars().count() >= self.max_chars {
                break;
            }
            self.text.push(c);
        }
    }
    pub fn pop(&mut self) {
        self.text.pop();
    }
}

pub enum Input {
    Text(TextField),
    Secret(SecretField),
}

/// One labelled field of a sheet. `key` names it in the UI tree.
pub struct Field {
    pub key: &'static str,
    pub label: &'static str,
    pub input: Input,
}

impl Field {
    pub fn text(key: &'static str, label: &'static str, max_chars: usize) -> Self {
        Self { key, label, input: Input::Text(TextField::new(max_chars)) }
    }
    pub fn secret(key: &'static str, label: &'static str) -> Self {
        Self { key, label, input: Input::Secret(SecretField::new()) }
    }
    /// The field with `text` already in it, as a setting's current value.
    pub fn filled(mut self, text: &str) -> Self {
        self.push_str(text);
        self
    }
    pub fn push_str(&mut self, text: &str) {
        match &mut self.input {
            Input::Text(field) => field.push_str(text),
            Input::Secret(field) => field.push_str(text),
        }
    }
    pub fn pop(&mut self) {
        match &mut self.input {
            Input::Text(field) => field.pop(),
            Input::Secret(field) => field.pop(),
        }
    }
    pub fn bytes(&self) -> &[u8] {
        match &self.input {
            Input::Text(field) => field.text.as_bytes(),
            Input::Secret(field) => field.bytes(),
        }
    }
    /// What the field shows: its text, or one dot per character.
    pub fn shown(&self) -> String {
        match &self.input {
            Input::Text(field) => field.text.clone(),
            Input::Secret(field) => "\u{2022}".repeat(field.chars()),
        }
    }
    pub fn is_secret(&self) -> bool {
        matches!(self.input, Input::Secret(_))
    }
    pub fn clear_secret(&mut self) {
        if let Input::Secret(field) = &mut self.input {
            field.clear();
        }
    }
}
