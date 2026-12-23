//! Keyboard shortcuts: the one place that decides which modifier is the desktop's primary
//! shortcut key.
//!
//! "Primary" is Command (the logo or Super key) or Control. Command is the desktop's main
//! shortcut key; Control does the same for PC keyboards, except where an app passes Control
//! through to a program (the terminal), which asks for [`Primary::Command`]. Shortcuts match
//! by the letter typed rather than by a key code: `Shortcut::cmd(b'z')` matches Command Z and
//! Control Z (whose text is the control byte 0x1a), and a shifted punctuation key matches its
//! unshifted base, so Command Shift period is `Shortcut::cmd_shift(b'.')`.

use crate::input::{Key, KeyInput};

/// Which modifier keys act as the primary shortcut key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Primary {
    /// Command or Control (the apps other than the terminal).
    CommandOrControl,
    /// Command only; Control goes to the program (the terminal).
    Command,
}

impl Primary {
    /// Whether `input` holds this policy's primary modifier.
    pub fn held(self, input: &KeyInput) -> bool {
        match self {
            Primary::CommandOrControl => input.logo || input.ctrl,
            Primary::Command => input.logo,
        }
    }
}

/// Whether a key press may type text into a field: not while Command or Control is held.
pub fn types_text(input: &KeyInput) -> bool {
    !input.logo && !input.ctrl
}

/// A modifier as the menus draw it, in the Mac's order (Control, Option, Shift, Command).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Glyph {
    Control,
    Option,
    Shift,
    Command,
}

/// A keyboard shortcut: an optional primary modifier, Shift, Option, and a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shortcut {
    /// The key's unshifted character (lowercase for letters); 0 = no shortcut. `+` is zoom
    /// in, typed as `=` with or without Shift.
    pub key: u8,
    pub primary: bool,
    pub shift: bool,
    pub alt: bool,
}

impl Shortcut {
    pub const NONE: Self = Self { key: 0, primary: false, shift: false, alt: false };

    /// Command (or Control) and `key`.
    pub const fn cmd(key: u8) -> Self {
        Self { key: base(key), primary: true, shift: false, alt: false }
    }

    /// Command (or Control), Shift and `key`.
    pub const fn cmd_shift(key: u8) -> Self {
        Self { key: base(key), primary: true, shift: true, alt: false }
    }

    /// Command (or Control), Option and `key`.
    pub const fn cmd_alt(key: u8) -> Self {
        Self { key: base(key), primary: true, shift: false, alt: true }
    }

    /// `key` alone.
    pub const fn key(key: u8) -> Self {
        Self { key: base(key), primary: false, shift: false, alt: false }
    }

    /// Option and `key`.
    pub const fn alt(key: u8) -> Self {
        Self { key: base(key), primary: false, shift: false, alt: true }
    }

    pub fn is_some(&self) -> bool {
        self.key != 0
    }

    /// Whether `input` is this shortcut, with Command or Control as the primary modifier.
    pub fn matches(&self, input: &KeyInput) -> bool {
        self.matches_with(input, Primary::CommandOrControl)
    }

    /// Whether `input` is this shortcut under `policy`.
    pub fn matches_with(&self, input: &KeyInput, policy: Primary) -> bool {
        if self.key == 0 || self.primary != policy.held(input) || self.alt != input.alt {
            return false;
        }
        // Under the Command-only policy a held Control is the program's, not a modifier
        // this shortcut may ignore.
        if policy == Primary::Command && input.ctrl {
            return false;
        }
        let Some(typed) = typed(input) else { return false };
        if self.key == b'+' {
            return typed == b'=' || typed == b'+';
        }
        typed == self.key && self.shift == input.shift
    }

    /// The modifier glyphs, in the order the menus draw them.
    pub fn glyphs(&self) -> impl Iterator<Item = Glyph> + '_ {
        [
            (false, Glyph::Control),
            (self.alt, Glyph::Option),
            (self.shift, Glyph::Shift),
            (self.primary, Glyph::Command),
        ]
        .into_iter()
        .filter(|(on, _)| *on)
        .map(|(_, glyph)| glyph)
    }

    /// The key as a menu shows it: an uppercase letter, a digit or the punctuation itself.
    pub fn key_label(&self) -> u8 {
        self.key.to_ascii_uppercase()
    }

    /// Format as plain text ("Cmd+Shift+S"), for logs and tools without the glyphs.
    pub fn format(&self, buf: &mut [u8; 24]) -> usize {
        if self.key == 0 {
            return 0;
        }
        let mut pos = 0;
        for (on, word) in [(self.alt, &b"Opt+"[..]), (self.shift, b"Shift+"), (self.primary, b"Cmd+")] {
            if on {
                buf[pos..pos + word.len()].copy_from_slice(word);
                pos += word.len();
            }
        }
        buf[pos] = self.key_label();
        pos + 1
    }
}

/// The desktop's standard shortcuts (DEV-649 (2)), for the apps that have the action.
pub mod standard {
    use super::Shortcut;
    pub const UNDO: Shortcut = Shortcut::cmd(b'z');
    pub const REDO: Shortcut = Shortcut::cmd_shift(b'z');
    pub const CUT: Shortcut = Shortcut::cmd(b'x');
    pub const COPY: Shortcut = Shortcut::cmd(b'c');
    pub const PASTE: Shortcut = Shortcut::cmd(b'v');
    pub const SELECT_ALL: Shortcut = Shortcut::cmd(b'a');
    pub const NEW: Shortcut = Shortcut::cmd(b'n');
    pub const OPEN: Shortcut = Shortcut::cmd(b'o');
    pub const SAVE: Shortcut = Shortcut::cmd(b's');
    pub const SAVE_AS: Shortcut = Shortcut::cmd_shift(b's');
    /// Close the window.
    pub const CLOSE: Shortcut = Shortcut::cmd(b'w');
    /// Quit the app.
    pub const QUIT: Shortcut = Shortcut::cmd(b'q');
    pub const PREFERENCES: Shortcut = Shortcut::cmd(b',');
    pub const ZOOM_IN: Shortcut = Shortcut::cmd(b'+');
    pub const ZOOM_OUT: Shortcut = Shortcut::cmd(b'-');
    pub const ZOOM_RESET: Shortcut = Shortcut::cmd(b'0');
}

/// What Command W or Command Q asks of a window, for an app with no menu of its own.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WindowAction {
    Close,
    Quit,
}

/// Command (or Control) W closes the window and Command Q quits the app.
pub fn window_action(input: &KeyInput) -> Option<WindowAction> {
    if standard::CLOSE.matches(input) {
        Some(WindowAction::Close)
    } else if standard::QUIT.matches(input) {
        Some(WindowAction::Quit)
    } else {
        None
    }
}

/// The character typed with a shortcut, as its key's unshifted base: Control's control
/// bytes become their letters, letters fold to lowercase, and shifted US punctuation folds
/// to its key. Navigation keys and empty text give no character.
pub fn typed(input: &KeyInput) -> Option<u8> {
    if !matches!(input.key, Key::Char | Key::Space) {
        return None;
    }
    let &byte = input.text.as_bytes().first()?;
    Some(match byte {
        1..=26 => b'a' + byte - 1,
        _ => base(byte),
    })
}

/// A key's unshifted character on a US keyboard.
const fn base(byte: u8) -> u8 {
    match byte {
        b'A'..=b'Z' => byte + 32,
        b'!' => b'1',
        b'@' => b'2',
        b'#' => b'3',
        b'$' => b'4',
        b'%' => b'5',
        b'^' => b'6',
        b'&' => b'7',
        b'*' => b'8',
        b'(' => b'9',
        b')' => b'0',
        b'_' => b'-',
        b'{' => b'[',
        b'}' => b']',
        b':' => b';',
        b'"' => b'\'',
        b'~' => b'`',
        b'|' => b'\\',
        b'<' => b',',
        b'>' => b'.',
        b'?' => b'/',
        // `+` stays: it is the zoom-in shortcut, typed as `=` with or without Shift.
        _ => byte,
    }
}
