//! Character sets, line terminators, and the notes that follow them.

const NEL: u32 = 0x85;

/// ECMA-6 (ASCII) printing characters, and the controls of ECMA-48 that text
/// files hold: BEL, BS, HT, LF, VT, FF, CR, ESC, and NEL (ECMA-48 8.3.86).
fn plain(c: u32) -> bool {
    matches!(c, 7..=13 | 27 | 0x20..=0x7e | NEL)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    Ascii,
    Utf8 { mark: bool },
    Utf16 { little: bool },
    Latin1,
    Extended,
}

#[derive(Debug)]
pub struct Text {
    encoding: Encoding,
    longest: usize,
    crlf: bool,
    cr: bool,
    lf: bool,
    nel: bool,
    escapes: bool,
    overstrikes: bool,
}

/// `cut` says that the file goes on after these bytes.
pub fn classify(bytes: &[u8], cut: bool) -> Option<Text> {
    if bytes.is_empty() {
        return None;
    }
    let single = || bytes.iter().map(|&b| u32::from(b));
    if single().all(plain) {
        return Some(Text::new(Encoding::Ascii, single()));
    }
    if let Some((text, mark)) = utf8(bytes, cut) {
        return Some(Text::new(
            Encoding::Utf8 { mark },
            text.chars().map(u32::from),
        ));
    }
    if let Some((units, little)) = utf16(bytes) {
        return Some(Text::new(Encoding::Utf16 { little }, units.into_iter()));
    }
    // ISO/IEC 8859-1 puts its printing characters at A0 through FF. The bytes
    // between are ECMA-48 C1 controls, which other 8-bit sets use for letters.
    if single().all(|c| plain(c) || c >= 0xa0) {
        return Some(Text::new(Encoding::Latin1, single()));
    }
    if single().all(|c| plain(c) || c >= 0x80) {
        return Some(Text::new(Encoding::Extended, single()));
    }
    None
}

/// RFC 3629, with the signature of section 6. Text without a multibyte
/// character is ASCII, so at least one has to come before a cut sequence.
fn utf8(bytes: &[u8], cut: bool) -> Option<(&str, bool)> {
    let (body, mark) = match bytes.strip_prefix(b"\xef\xbb\xbf") {
        Some(body) if !body.is_empty() => (body, true),
        _ => (bytes, false),
    };
    let text = match std::str::from_utf8(body) {
        Ok(text) => text,
        Err(e) if e.error_len().is_none() => std::str::from_utf8(&body[..e.valid_up_to()]).ok()?,
        Err(_) => return None,
    };
    let sound = text.bytes().all(|b| b >= 0x80 || plain(b.into()));
    (sound && (mark || cut || !text.is_ascii())).then_some((text, mark))
}

/// RFC 2781. The byte order mark of section 3.2 is required.
fn utf16(bytes: &[u8]) -> Option<(Vec<u32>, bool)> {
    let (body, little) = match bytes.split_at_checked(2)? {
        (b"\xff\xfe", body) => (body, true),
        (b"\xfe\xff", body) => (body, false),
        _ => return None,
    };
    let units = body.chunks_exact(2).map(|pair| {
        let pair = [pair[0], pair[1]];
        if little {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        }
    });
    let mut text = Vec::with_capacity(body.len() / 2);
    let mut units = units.peekable();
    while let Some(unit) = units.next() {
        let c = match unit {
            // Section 2.2 joins a pair. One that the end cuts in half is let go.
            0xd800..=0xdbff => match units.next() {
                Some(low @ 0xdc00..=0xdfff) => {
                    0x10000 + ((u32::from(unit) & 0x3ff) << 10 | (u32::from(low) & 0x3ff))
                }
                None => break,
                Some(_) => return None,
            },
            0xdc00..=0xdfff | 0xfffe | 0xffff => return None,
            _ => unit.into(),
        };
        if c < 0x80 && !plain(c) {
            return None;
        }
        text.push(c);
    }
    Some((text, little))
}

impl Text {
    fn new(encoding: Encoding, chars: impl Iterator<Item = u32>) -> Self {
        let mut text = Self {
            encoding,
            longest: 0,
            crlf: false,
            cr: false,
            lf: false,
            nel: false,
            escapes: false,
            overstrikes: false,
        };
        let mut length = 0;
        let mut after_cr = false;
        for c in chars {
            // A CR counts once the next character shows that no LF follows.
            let newline = c == u32::from(b'\n');
            text.crlf |= after_cr && newline;
            text.cr |= after_cr && !newline;
            text.lf |= newline && !after_cr;
            text.nel |= c == NEL;
            text.escapes |= c == 27;
            text.overstrikes |= c == 8;
            after_cr = c == u32::from(b'\r');
            if newline || after_cr || c == NEL {
                length = 0;
            } else {
                length += 1;
                text.longest = text.longest.max(length);
            }
        }
        text
    }

    /// Names from the IANA character set registry.
    pub fn charset(&self) -> &'static str {
        match self.encoding {
            Encoding::Ascii => "us-ascii",
            Encoding::Utf8 { .. } => "utf-8",
            Encoding::Utf16 { little: true } => "utf-16le",
            Encoding::Utf16 { little: false } => "utf-16be",
            Encoding::Latin1 => "iso-8859-1",
            Encoding::Extended => "unknown-8bit",
        }
    }

    pub fn describe(&self, executable: bool) -> String {
        let mut out = String::from(match self.encoding {
            Encoding::Ascii => "ASCII text",
            Encoding::Utf8 { mark: false } => "Unicode text, UTF-8 text",
            Encoding::Utf8 { mark: true } => "Unicode text, UTF-8 (with BOM) text",
            Encoding::Utf16 { little: true } => "Unicode text, UTF-16, little-endian text",
            Encoding::Utf16 { little: false } => "Unicode text, UTF-16, big-endian text",
            Encoding::Latin1 => "ISO-8859 text",
            Encoding::Extended => "Non-ISO extended-ASCII text",
        });
        if executable {
            out.push_str(" executable");
        }
        if self.longest > 300 {
            out.push_str(&format!(", with very long lines ({})", self.longest));
        }
        let ends = [
            (self.crlf, "CRLF"),
            (self.cr, "CR"),
            (self.lf, "LF"),
            (self.nel, "NEL"),
        ];
        let names: Vec<_> = ends.iter().filter(|end| end.0).map(|end| end.1).collect();
        match names[..] {
            [] => out.push_str(", with no line terminators"),
            ["LF"] => {}
            _ => out.push_str(&format!(", with {} line terminators", names.join(", "))),
        }
        if self.escapes {
            out.push_str(", with escape sequences");
        }
        if self.overstrikes {
            out.push_str(", with overstriking");
        }
        out
    }
}
