//! GNU-style file name quoting. Callers supply QUOTING_STYLE and tty state.
//! Display policies such as ls -q apply separately to the result.
#![forbid(unsafe_code)]
use bu_bytes::{ByteSlice, Unit};
use bu_locale::Class;
use std::{ffi::OsStr, io::Write, os::unix::ffi::OsStrExt};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Style {
    Literal,
    Shell,
    ShellAlways,
    ShellEscape,
    C,
    Escape,
    Locale,
}

impl Style {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "literal" => Self::Literal,
            "shell" => Self::Shell,
            "shell-always" => Self::ShellAlways,
            "shell-escape" => Self::ShellEscape,
            "c" => Self::C,
            "escape" => Self::Escape,
            "locale" => Self::Locale,
            _ => return None,
        })
    }
    pub fn for_ls(option: Option<&str>, quoting_style: Option<&str>, tty: bool) -> Option<Self> {
        match option.or(quoting_style) {
            Some(s) => Self::parse(s),
            None => Some(if tty {
                Self::ShellEscape
            } else {
                Self::Literal
            }),
        }
    }
    pub fn quote(self, text: &str) -> String {
        String::from_utf8(self.quote_bytes(text.as_bytes())).expect("quoting preserves UTF-8")
    }

    pub fn quote_bytes(self, text: &[u8]) -> Vec<u8> {
        let (open, close) = match self {
            Self::Literal => return text.to_vec(),
            Self::Shell | Self::ShellAlways | Self::ShellEscape => return shell(text, self, false),
            Self::C => ("\"", "\""),
            Self::Locale => ("‘", "’"),
            Self::Escape => ("", ""),
        };
        let mut out = open.as_bytes().to_vec();
        for (i, unit) in text.unit_indices() {
            let bytes = &text[i..i + unit.width()];
            if nonprinting(unit) {
                escape(&mut out, bytes);
            } else {
                if bytes == b"\\"
                    || bytes == close.as_bytes()
                    || (self == Self::Escape && bytes == b" ")
                {
                    out.push(b'\\');
                }
                out.extend_from_slice(bytes);
            }
        }
        out.extend_from_slice(close.as_bytes());
        out
    }
}

/// File diagnostics quote even simple names, escaping nonprinting spans.
pub fn diagnostic(name: impl AsRef<OsStr>) -> String {
    String::from_utf8(shell(name.as_ref().as_bytes(), Style::ShellEscape, true))
        .expect("shell-escape encodes every malformed byte")
}

fn nonprinting(unit: Unit) -> bool {
    !unit.scalar().is_some_and(|c| Class::Print.matches(c))
}

fn escape(out: &mut Vec<u8>, bytes: &[u8]) {
    let code = match bytes {
        b"\x07" => b'a',
        b"\x08" => b'b',
        b"\t" => b't',
        b"\n" => b'n',
        b"\x0b" => b'v',
        b"\x0c" => b'f',
        b"\r" => b'r',
        _ => {
            for b in bytes {
                write!(out, "\\{b:03o}").unwrap();
            }
            return;
        }
    };
    out.extend_from_slice(&[b'\\', code]);
}

fn shell(text: &[u8], style: Style, force: bool) -> Vec<u8> {
    let ansi = style == Style::ShellEscape && text.units().any(nonprinting);
    let needs_quotes = force
        || ansi
        || style == Style::ShellAlways
        || text.is_empty()
        || matches!(text.first(), Some(b'~' | b'#'))
        || matches!(text, b"{" | b"}")
        || text
            .iter()
            .any(|b| b" \t\n\r!\"$&'()*;<=>?[\\^\x60|".contains(b));
    if !needs_quotes {
        return text.to_vec();
    }
    let apostrophe = text.contains(&b'\'');
    if apostrophe
        && !ansi
        && !text.units().any(nonprinting)
        && !text
            .iter()
            .any(|b| b"!\"#$&()*;<=>?[\\^\x60{|}~".contains(b))
    {
        return [b"\"".as_slice(), text, b"\""].concat();
    }
    // Alternate single-quoted text and ANSI-C strings. Adjacent nonprinting
    // units share one dollar-quoted span, even across malformed sequences.
    // GNU keeps an empty quoted prefix before a leading escape and
    // before ordinary text with an apostrophe and a trailing escape.
    let mut out = vec![b'\''];
    if ansi
        && apostrophe
        && !text.starts_with(b"'")
        && !text.units().next().is_some_and(nonprinting)
        && text.units().next_back().is_some_and(nonprinting)
    {
        out.extend_from_slice(b"''");
    }
    let mut escaping = false;
    for (i, unit) in text.unit_indices() {
        let bytes = &text[i..i + unit.width()];
        let encoded = ansi && nonprinting(unit);
        if escaping != encoded {
            escaping = encoded;
            if encoded {
                out.extend_from_slice(b"'$'");
            } else if bytes == b"'" {
                out.extend_from_slice(br"'\''");
                continue;
            } else {
                out.extend_from_slice(b"''");
            }
        }
        if encoded {
            escape(&mut out, bytes);
        } else if bytes == b"'" {
            out.extend_from_slice(b"'\\''");
        } else {
            out.extend_from_slice(bytes);
        }
    }
    out.push(b'\'');
    out
}

#[test]
fn apostrophe_with_shell_punctuation_uses_single_quotes() {
    for style in [Style::Shell, Style::ShellAlways, Style::ShellEscape] {
        for (name, expected) in [
            ("Don't Panic!.mp3", r"'Don'\''t Panic!.mp3'"),
            ("What's New?.txt", r"'What'\''s New?.txt'"),
            ("it's (1).txt", r"'it'\''s (1).txt'"),
            ("it's fine", "\"it's fine\""),
        ] {
            assert_eq!(style.quote(name), expected, "{style:?} {name}");
        }
    }
}

// bcapture, GNU ls -1dU --quoting-style=STYLE, C.UTF-8, coreutils 9.1.
#[test]
fn adjacent_invalid_bytes() {
    use Style::*;
    for (style, expected) in [
        (Literal, &b"a\xff\xfeb"[..]),
        (Shell, b"a\xff\xfeb"),
        (ShellAlways, b"'a\xff\xfeb'"),
        (ShellEscape, br"'a'$'\377\376''b'"),
        (Escape, br"a\377\376b"),
        (C, br#""a\377\376b""#),
        (Locale, "‘a\\377\\376b’".as_bytes()),
    ] {
        assert_eq!(style.quote_bytes(b"a\xff\xfeb"), expected, "{style:?}");
    }
}

// GNU ls -1dU, coreutils 9.1, C.UTF-8.
#[test]
fn shell_nonprinting_boundaries() {
    use Style::*;
    for (style, name, expected) in [
        (Shell, &b"q\rz"[..], &b"'q\rz'"[..]),
        (Shell, b"it's\xff", b"'it'\\''s\xff'"),
        (ShellAlways, b"it's\xff", b"'it'\\''s\xff'"),
        (ShellEscape, b"\xffb", br"''$'\377''b'"),
        (ShellEscape, b"it's\xff", br"'''it'\''s'$'\377'"),
        (ShellEscape, b"a\xff'b", br"'a'$'\377'\''b'"),
    ] {
        assert_eq!(style.quote_bytes(name), expected, "{style:?} {name:?}");
    }
}

/// Locale-style diagnostics escape malformed bytes in octal.
pub fn locale(value: impl AsRef<OsStr>) -> String {
    let quoted = String::from_utf8(Style::Locale.quote_bytes(value.as_ref().as_bytes()))
        .expect("locale quoting escapes malformed bytes");
    let locale = ["LC_ALL", "LC_MESSAGES", "LANG"]
        .into_iter()
        .filter_map(std::env::var_os)
        .find(|v| !v.is_empty());
    if locale.is_some_and(|v| v == "C" || v == "POSIX") {
        format!(
            "'{}'",
            quoted['‘'.len_utf8()..quoted.len() - '’'.len_utf8()].replace('\'', "\\'")
        )
    } else {
        quoted
    }
}
