//! POSIX.1-2024 ex, Set and Edit Options in ex.
use super::{address::number, Editor, Result, WRITE};
use bu_bytes::ByteSlice;
use std::{collections::BTreeMap, io::Write, os::unix::ffi::OsStringExt};

#[derive(Clone, Copy)]
enum DefaultValue {
    Flag(bool),
    Number(usize),
    Text(&'static [u8]),
}
use DefaultValue::{Flag, Number, Text};
type Entry = (&'static str, &'static str, DefaultValue);

// Names, abbreviations and defaults from Edit Options. Keep Breenix's
// existing ro abbreviation and daily vi mode indicator. The unspecified
// tags path is the local tags file. Zero denotes automatic screen sizing.
const OPTIONS: &[Entry] = &[
    ("autoindent", "ai", Flag(false)),
    ("autoprint", "ap", Flag(true)),
    ("autowrite", "aw", Flag(false)),
    ("beautify", "bf", Flag(false)),
    ("directory", "dir", Text(b"")),
    ("edcompatible", "ed", Flag(false)),
    ("errorbells", "eb", Flag(false)),
    ("exrc", "", Flag(false)),
    ("ignorecase", "ic", Flag(false)),
    ("list", "", Flag(false)),
    ("magic", "", Flag(true)),
    ("mesg", "", Flag(true)),
    ("number", "nu", Flag(false)),
    ("paragraphs", "para", Text(b"IPLPPPQPP LIpplpipbp")),
    ("prompt", "", Flag(true)),
    ("readonly", "ro", Flag(false)),
    ("redraw", "", Flag(false)),
    ("remap", "", Flag(true)),
    ("report", "", Number(5)),
    ("scroll", "scr", Number(0)),
    ("sections", "", Text(b"NHSHH HUnhsh")),
    ("shell", "sh", Text(b"sh")),
    ("shiftwidth", "sw", Number(8)),
    ("showmatch", "sm", Flag(false)),
    ("showmode", "", Flag(true)),
    ("slowopen", "", Flag(false)),
    ("tabstop", "ts", Number(8)),
    ("taglength", "tl", Number(0)),
    ("tags", "", Text(b"tags")),
    ("term", "", Text(b"")),
    ("terse", "", Flag(false)),
    ("warn", "", Flag(true)),
    ("window", "", Number(0)),
    ("wrapmargin", "wm", Number(0)),
    ("wrapscan", "ws", Flag(true)),
    ("writeany", "wa", Flag(false)),
];

fn lookup(key: &[u8]) -> Option<Entry> {
    OPTIONS.iter().copied().find(|(name, alias, _)| {
        !key.is_empty() && (name.as_bytes() == key || alias.as_bytes() == key)
    })
}

pub(crate) struct Settings {
    flags: BTreeMap<&'static str, bool>,
    numbers: BTreeMap<&'static str, usize>,
    strings: BTreeMap<&'static str, Vec<u8>>,
    shell: Vec<u8>,
    term: Vec<u8>,
    lines: Option<usize>,
}

impl Default for Settings {
    fn default() -> Self {
        let env = |key| std::env::var_os(key).unwrap_or_default().into_vec();
        Self {
            flags: BTreeMap::new(),
            numbers: BTreeMap::new(),
            strings: BTreeMap::new(),
            shell: env("SHELL"),
            term: env("TERM"),
            lines: std::env::var("LINES")
                .ok()
                .and_then(|n| n.parse().ok())
                .filter(|&n| n > 0),
        }
    }
}

fn blanks(mut s: &[u8]) -> &[u8] {
    while matches!(s.first(), Some(b' ' | b'\t')) {
        s = &s[1..];
    }
    s
}

fn string(s: &mut &[u8]) -> Vec<u8> {
    let mut value = Vec::new();
    while let Some((&b, rest)) = s.split_first() {
        if matches!(b, b' ' | b'\t') {
            break;
        }
        *s = rest;
        if b == b'\\'
            && matches!(
                rest.first(),
                Some(b' ' | b'\t' | b'\\' | b'|' | b'"' | b'\n')
            )
        {
            value.push(rest[0]);
            *s = &rest[1..];
        } else {
            value.push(b);
        }
    }
    value
}

impl Editor {
    pub fn flag(&self, name: &str) -> bool {
        let Some((key, _, Flag(default))) = lookup(name.as_bytes()) else {
            return false;
        };
        match key {
            "number" => self.numbered,
            "ignorecase" => self.ignore_case,
            "readonly" => self.options.readonly,
            _ => self.settings.flags.get(key).copied().unwrap_or(default),
        }
    }

    fn window_limit(&self) -> usize {
        // bu-screen Terminal::window uses btest's 24-row PTY as fallback.
        self.terminal
            .as_ref()
            .map_or(24, |tty| tty.window().0)
            .saturating_sub(1)
    }

    fn default_number(&self, key: &str, default: usize) -> usize {
        match key {
            "window" => self
                .settings
                .lines
                .unwrap_or(usize::MAX)
                .min(self.window_limit()),
            "scroll" => self.window_limit() / 2,
            _ => default,
        }
    }

    pub fn num(&self, name: &str) -> usize {
        let Some((key, _, Number(default))) = lookup(name.as_bytes()) else {
            return 0;
        };
        if key == "window" {
            if let Some(n) = self.options.window {
                let limit = self.window_limit();
                return if n == 0 { limit } else { n.min(limit) };
            }
        }
        self.settings
            .numbers
            .get(key)
            .copied()
            .unwrap_or_else(|| self.default_number(key, default))
    }

    fn default_text(&self, key: &str, default: &'static [u8]) -> &[u8] {
        match key {
            "shell" if !self.settings.shell.is_empty() => &self.settings.shell,
            "term" => &self.settings.term,
            _ => default,
        }
    }

    pub fn value(&self, name: &str) -> &[u8] {
        let Some((key, _, Text(default))) = lookup(name.as_bytes()) else {
            return b"";
        };
        self.settings
            .strings
            .get(key)
            .map_or_else(|| self.default_text(key, default), Vec::as_slice)
    }

    fn show_option(
        &self,
        (key, _, kind): Entry,
        changed_only: bool,
        out: &mut dyn Write,
    ) -> Result<()> {
        match kind {
            Flag(default) => {
                let on = self.flag(key);
                if changed_only && on == default {
                    return Ok(());
                }
                writeln!(out, "{}{key}", if on { "" } else { "no" })
            }
            Number(default) => {
                let n = self.num(key);
                if changed_only && n == self.default_number(key, default) {
                    return Ok(());
                }
                writeln!(out, "{key}={n}")
            }
            Text(default) => {
                let value = self.value(key);
                if changed_only && key != "term" && value == self.default_text(key, default) {
                    return Ok(());
                }
                write!(out, "{key}=").map_err(|_| WRITE)?;
                out.write_all(value).map_err(|_| WRITE)?;
                writeln!(out)
            }
        }
        .map_err(|_| WRITE)
    }

    fn set_flag(&mut self, key: &'static str, on: bool) {
        match key {
            "number" => self.numbered = on,
            "ignorecase" => self.ignore_case = on,
            "readonly" => self.options.readonly = on,
            "prompt" => {
                self.prompt = on && !self.options.script;
                if self.prompt {
                    self.options.prompt = Some(b":".to_vec());
                }
            }
            _ => {}
        }
        self.settings.flags.insert(key, on);
    }

    pub(crate) fn set(&mut self, args: &[u8], out: &mut dyn Write) -> Result<()> {
        let mut s = blanks(args);
        if s.is_empty() {
            for &entry in OPTIONS {
                self.show_option(entry, true, out)?;
            }
        }
        while !s.is_empty() {
            let n = s.iter().take_while(|b| b.is_ascii_alphabetic()).count();
            let (name, rest) = s.split_at(n);
            s = rest;
            let negative = name.starts_with(b"no");
            let query = blanks(s).strip_prefix(b"?");
            let assign = s.strip_prefix(b"=");
            if query.is_none() && assign.is_none() && blanks(s) == s && !s.is_empty() {
                return Err("Invalid option");
            }
            if name == b"all" && query.is_none() && assign.is_none() {
                for &entry in OPTIONS {
                    self.show_option(entry, false, out)?;
                }
            } else {
                let entry =
                    lookup(name.strip_prefix(b"no").unwrap_or(name)).ok_or("Unknown option")?;
                let (key, _, kind) = entry;
                match (kind, negative, assign, query) {
                    (Flag(_), _, None, None) => self.set_flag(key, !negative),
                    (_, false, None, q) => {
                        if let Some(tail) = q {
                            s = tail;
                        }
                        self.show_option(entry, false, out)?;
                    }
                    (Number(_), false, Some(mut tail), _) => {
                        let n = number(&mut tail)
                            .map_err(|_| "Invalid number")?
                            .ok_or("Invalid number")?;
                        if !tail.is_empty() && blanks(tail) == tail {
                            return Err("Invalid number");
                        }
                        s = tail;
                        if n == 0 && matches!(key, "tabstop" | "shiftwidth" | "scroll") {
                            return Err("Expected positive number");
                        }
                        // Local resource limit for indentation and display expansion.
                        if matches!(key, "shiftwidth" | "tabstop") && n > u16::MAX as usize {
                            return Err("Column size too large");
                        }
                        if key == "window" {
                            let limit = self.window_limit();
                            self.options.window = Some(if n == 0 { limit } else { n.min(limit) });
                        } else {
                            self.settings.numbers.insert(key, n);
                        }
                    }
                    (Text(_), false, Some(tail), _) => {
                        s = tail;
                        let value = string(&mut s);
                        if matches!(key, "paragraphs" | "sections")
                            && !value.units().count().is_multiple_of(2)
                        {
                            return Err("Expected character pairs");
                        }
                        self.settings.strings.insert(key, value);
                    }
                    _ => return Err("Invalid option"),
                }
            }
            if !s.is_empty() && blanks(s) == s {
                return Err("Invalid option");
            }
            s = blanks(s);
        }
        Ok(())
    }
}
