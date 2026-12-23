//! How nm, objdump, and readelf print a symbol name: --demangle and --unicode.
use crate::cli::{bad, Arg, Args, Result, Spec};
use std::borrow::Cow;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Unicode {
    /// The bytes as they are.
    Default,
    Locale,
    Escape,
    Hex,
    Highlight,
    Invalid,
}

pub struct Names {
    pub unicode: Unicode,
    /// readelf shows control characters in every mode, and marks each byte that is
    /// not part of a character.
    readelf: bool,
    terminal: bool,
    decoder: Option<bu_demangle::Options>,
}

const RECURSION: [&str; 4] = [
    "no-recurse-limit",
    "no-recursion-limit",
    "recurse-limit",
    "recursion-limit",
];
/// The options that nm, objdump, and readelf share.
pub const SPECS: [Spec; 6] = [
    Spec::new("no-demangle", None, Arg::Flag),
    Spec::new(RECURSION[0], None, Arg::Flag),
    Spec::new(RECURSION[1], None, Arg::Flag),
    Spec::new(RECURSION[2], None, Arg::Flag),
    Spec::new(RECURSION[3], None, Arg::Flag),
    Spec::new("demangle", Some('C'), Arg::Optional),
];

impl Names {
    pub fn new(a: &Args) -> Result<Self> {
        let readelf = a.1 == "readelf";
        let unicode = match a.get("unicode") {
            None => Unicode::Default,
            Some(b"default" | b"d") => Unicode::Default,
            Some(b"locale" | b"l") => Unicode::Locale,
            Some(b"escape" | b"e") => Unicode::Escape,
            Some(b"hex" | b"x") => Unicode::Hex,
            Some(b"highlight" | b"h") => Unicode::Highlight,
            Some(b"invalid" | b"i") => Unicode::Invalid,
            Some(other) => return Err(bad_value("invalid argument to -U/--unicode: ", other)),
        };
        let on = a.last(&["demangle", "no-demangle"]) == Some("demangle");
        let on = on
            && match a.get("demangle") {
                None | Some(b"" | b"auto" | b"gnu-v3") => true,
                Some(b"none") => false,
                Some(b"java" | b"gnat" | b"dlang" | b"rust") => {
                    return Err(bad("only the gnu-v3 demangling style is available"))
                }
                Some(other) => return Err(bad_style(other)),
            };
        let extended = a
            .last(&RECURSION)
            .is_some_and(|name| name.starts_with("no-"));
        Ok(Self {
            unicode,
            readelf,
            terminal: std::io::IsTerminal::is_terminal(&std::io::stdout()),
            decoder: on.then(|| bu_demangle::Options {
                extended,
                ..Default::default()
            }),
        })
    }

    /// The name as the command prints it.
    pub fn show<'a>(&self, raw: &'a [u8]) -> Cow<'a, [u8]> {
        match &self.decoder {
            Some(decoder) => Cow::Owned(self.encode(&decoder.decode(raw)).into_owned()),
            None => self.encode(raw),
        }
    }

    /// The name in the --unicode form, without decoding it.
    pub fn encode<'a>(&self, raw: &'a [u8]) -> Cow<'a, [u8]> {
        if self.unicode == Unicode::Default && !self.readelf
            || raw.iter().all(|b| (32..127).contains(b))
        {
            return Cow::Borrowed(raw);
        }
        let mut out = Vec::new();
        for chunk in raw.utf8_chunks() {
            for c in chunk.valid().chars() {
                let mut buffer = [0; 4];
                let bytes = c.encode_utf8(&mut buffer).as_bytes();
                if c.is_ascii() {
                    match bytes[0] {
                        // Caret notation, which moves DEL to 0xbf in the reference too.
                        b @ (..32 | 127) => out.extend([b'^', b + 0x40]),
                        b => out.push(b),
                    }
                    continue;
                }
                let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
                let code = match c as u32 {
                    n @ ..0x10000 => format!("\\u{n:04x}"),
                    n => format!("\\u{n:06x}"),
                };
                match self.unicode {
                    Unicode::Default | Unicode::Locale => out.extend(bytes),
                    Unicode::Highlight if self.terminal => {
                        out.extend(format!("\x1b[31;47m{code}\x1b[0m").bytes())
                    }
                    Unicode::Escape | Unicode::Highlight => out.extend(code.bytes()),
                    Unicode::Hex => out.extend(format!("<0x{hex}>").bytes()),
                    Unicode::Invalid => out.extend(format!("{{0x{hex}}}").bytes()),
                }
            }
            for b in chunk.invalid() {
                if self.readelf && !matches!(self.unicode, Unicode::Default | Unicode::Locale) {
                    out.extend(format!("{{0x{b:02x}}}").bytes())
                } else {
                    out.push(*b)
                }
            }
        }
        Cow::Owned(out)
    }
}

fn bad_value(message: &str, value: &[u8]) -> std::io::Error {
    std::io::Error::other(format!("{message}{}", String::from_utf8_lossy(value)))
}
fn bad_style(value: &[u8]) -> std::io::Error {
    std::io::Error::other(format!(
        "unknown demangling style `{}'",
        String::from_utf8_lossy(value)
    ))
}

#[test]
fn characters_and_bytes_in_each_mode() {
    let names = |unicode, readelf| Names {
        unicode,
        readelf,
        terminal: false,
        decoder: None,
    };
    let raw = b"a\xc3\xa9\xf0\x9f\x98\x80\xff\x01";
    let show = |unicode, readelf| names(unicode, readelf).show(raw).into_owned();
    assert_eq!(show(Unicode::Default, false), raw);
    assert_eq!(show(Unicode::Escape, false), b"a\\u00e9\\u01f600\xff^A");
    assert_eq!(show(Unicode::Escape, true), b"a\\u00e9\\u01f600{0xff}^A");
    assert_eq!(show(Unicode::Hex, true), b"a<0xc3a9><0xf09f9880>{0xff}^A");
}
