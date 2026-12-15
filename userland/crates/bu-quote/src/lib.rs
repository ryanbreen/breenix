//! GNU-style file name quoting. Callers supply QUOTING_STYLE and tty state.
//! Display policies such as ls -q apply separately to the result.
use bu_locale::Class;
use std::fmt::Write;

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
        match self {
            Self::Literal => text.to_owned(),
            Self::Shell | Self::ShellAlways | Self::ShellEscape => shell(text, self),
            _ => {
                let (open, close) = match self {
                    Self::C => ("\"", "\""),
                    Self::Locale => ("‘", "’"),
                    _ => ("", ""),
                };
                let mut out = String::from(open);
                for c in text.chars() {
                    if !Class::Print.matches(c) {
                        escape(&mut out, c);
                    } else {
                        if c == '\\' || close.starts_with(c) || (self == Self::Escape && c == ' ') {
                            out.push('\\');
                        }
                        out.push(c);
                    }
                }
                out.push_str(close);
                out
            }
        }
    }
}

fn escape(out: &mut String, c: char) {
    let code = match c {
        '\x07' => 'a',
        '\x08' => 'b',
        '\t' => 't',
        '\n' => 'n',
        '\x0b' => 'v',
        '\x0c' => 'f',
        '\r' => 'r',
        _ => {
            for b in c.encode_utf8(&mut [0; 4]).bytes() {
                write!(out, "\\{b:03o}").unwrap();
            }
            return;
        }
    };
    out.push('\\');
    out.push(code);
}

fn shell(text: &str, style: Style) -> String {
    let special = |c: char| !Class::Print.matches(c);
    let controls = text.contains(special);
    let needs_quotes = text.is_empty()
        || controls
        || text.starts_with(['~', '#'])
        || matches!(text, "{" | "}")
        || text.contains([
            ' ', '!', '"', '$', '&', '\'', '(', ')', '*', ';', '<', '=', '>', '?', '[', '\\', '^',
            '\x60', '|',
        ]);
    if !needs_quotes && style != Style::ShellAlways {
        return text.to_owned();
    }
    let ansi = style == Style::ShellEscape && controls;
    let punctuation = |c: char| "!\"#$&()*;<=>?[\\^`{|}~".contains(c);
    if !ansi && text.contains('\'') && !text.contains(punctuation) {
        return format!("\"{text}\"");
    }
    // Alternate single-quoted text and ANSI-C strings. Adjacent control
    // characters share a single dollar-quoted span.
    let mut out = String::new();
    let mut mode = None;
    for c in text.chars() {
        let encoded = ansi && special(c);
        if mode != Some(encoded) {
            if mode.is_some() {
                out.push('\'');
            }
            out.push_str(if encoded { "$'" } else { "'" });
            mode = Some(encoded);
        }
        if encoded {
            escape(&mut out, c);
        } else if c == '\'' {
            out.push_str("'\\''");
        } else {
            out.push(c);
        }
    }
    if mode.is_none() {
        out.push('\'');
    }
    out.push('\'');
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
