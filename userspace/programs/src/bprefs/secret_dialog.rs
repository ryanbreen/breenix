//! Text and secret fields for Preferences' sheets. A secret lives in one
//! buffer of the longest password, allocated once and wiped with volatile
//! writes when it is cleared or dropped. It is kept out of growable strings,
//! drawn as dots, and the UI tree reports its length in place of its value.

use libbui::secret_field::SecretField;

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
