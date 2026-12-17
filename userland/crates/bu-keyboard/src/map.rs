//! Byte-oriented keymaps(5) reader and writer. Numeric actions are Breenix
//! codes (console contract §9.3).
use super::*;
use std::{collections::BTreeMap, path::Path};

#[derive(Default, Debug, PartialEq, Eq)]
pub struct Map {
    pub keys: BTreeMap<(u8, u8), u16>,
    pub strings: BTreeMap<u8, Vec<u8>>,
    pub accents: Option<Vec<[u8; 3]>>,
}

pub fn builtin(name: &[u8]) -> Option<&'static [u8]> {
    Some(match name.strip_suffix(b".map").unwrap_or(name) {
        b"us" => include_bytes!("../maps/us.map"),
        b"uk" => include_bytes!("../maps/uk.map"),
        b"de" => include_bytes!("../maps/de.map"),
        b"fr" => include_bytes!("../maps/fr.map"),
        b"dvorak" => include_bytes!("../maps/dvorak.map"),
        b"pc" => include_bytes!("../maps/pc.map"),
        _ => return None,
    })
}

// Names per keymaps(5), ISO 646 and Latin-1. Values per §9.3.
pub const NAMES: &[(u16, &str)] = &[
    (HOLE, "VoidSymbol"),
    (SHIFT, "Shift"),
    (ALTGR, "AltGr"),
    (CONTROL, "Control"),
    (ALT, "Alt"),
    (SHIFTL, "ShiftL"),
    (SHIFTR, "ShiftR"),
    (CTRLL, "CtrlL"),
    (CTRLR, "CtrlR"),
    (CAPS_LOCK, "Caps_Lock"),
    (NUM_LOCK, "Num_Lock"),
    (SCROLL_LOCK, "Scroll_Lock"),
    (DECR_CONSOLE, "Decr_Console"),
    (INCR_CONSOLE, "Incr_Console"),
    (SCROLL_BACKWARD, "Scroll_Backward"),
    (SCROLL_FORWARD, "Scroll_Forward"),
    (DEAD + 94, "dead_circumflex"),
    (DEAD + 96, "dead_grave"),
    (DEAD + 180, "dead_acute"),
    (DEAD + 168, "dead_diaeresis"),
    (DEAD + 126, "dead_tilde"),
    (DEAD + 184, "dead_cedilla"),
    (9, "Tab"),
    (13, "Return"),
    (27, "Escape"),
    (32, "space"),
    (127, "BackSpace"),
    (33, "exclam"),
    (34, "quotedbl"),
    (35, "numbersign"),
    (36, "dollar"),
    (37, "percent"),
    (38, "ampersand"),
    (39, "apostrophe"),
    (40, "parenleft"),
    (41, "parenright"),
    (42, "asterisk"),
    (43, "plus"),
    (44, "comma"),
    (45, "minus"),
    (46, "period"),
    (47, "slash"),
    (48, "zero"),
    (49, "one"),
    (50, "two"),
    (51, "three"),
    (52, "four"),
    (53, "five"),
    (54, "six"),
    (55, "seven"),
    (56, "eight"),
    (57, "nine"),
    (58, "colon"),
    (59, "semicolon"),
    (60, "less"),
    (61, "equal"),
    (62, "greater"),
    (63, "question"),
    (64, "at"),
    (91, "bracketleft"),
    (92, "backslash"),
    (93, "bracketright"),
    (94, "asciicircum"),
    (95, "underscore"),
    (96, "grave"),
    (123, "braceleft"),
    (124, "bar"),
    (125, "braceright"),
    (126, "asciitilde"),
    (163, "sterling"),
    (167, "section"),
    (223, "ssharp"),
    (231, "ccedilla"),
    (228, "adiaeresis"),
    (246, "odiaeresis"),
    (252, "udiaeresis"),
    (233, "eacute"),
    (SPECIAL + 103, "Up"),
    (SPECIAL + 108, "Down"),
    (SPECIAL + 105, "Left"),
    (SPECIAL + 106, "Right"),
];

pub fn valid(n: u16) -> bool {
    matches!(n, HOLE..=CTRLR|CAPS_LOCK..=SCROLL_LOCK|DECR_CONSOLE..=SCROLL_FORWARD|CONSOLE_1..=0xd837|F1..=0xdeff)
        || char::from_u32(n.into()).is_some()
}

fn number(b: &[u8]) -> Option<u16> {
    let s = std::str::from_utf8(b).ok()?;
    if let Some(hex) = s.strip_prefix("0x").or_else(|| s.strip_prefix("0X")) {
        u16::from_str_radix(hex, 16).ok()
    } else if s.starts_with('0') {
        u16::from_str_radix(s, 8).ok()
    } else {
        s.parse().ok()
    }
}
fn byte(b: &[u8]) -> Option<u8> {
    number(b)?.try_into().ok()
}

pub fn action(mut b: &[u8]) -> Option<u16> {
    let prefix = if let Some(t) = b.strip_prefix(b"+") {
        b = t;
        LETTER
    } else if let Some(t) = b.strip_prefix(b"Meta_") {
        b = t;
        META
    } else {
        0
    };
    let value = if let Some(hex) = b.strip_prefix(b"U+") {
        if hex.len() != 4 {
            return None;
        }
        let n = u16::from_str_radix(std::str::from_utf8(hex).ok()?, 16).ok()?;
        char::from_u32(n.into())?;
        n
    } else if let [c] = b {
        if c.is_ascii_alphabetic() {
            u16::from(*c)
        } else {
            number(b)?
        }
    } else if let Some(n) = number(b) {
        n
    } else if let Some(n) = b.strip_prefix(b"F") {
        F1 + number(n)?.checked_sub(1).filter(|&x| x < 256)?
    } else if let Some(n) = b.strip_prefix(b"Console_") {
        CONSOLE_1 + number(n)?.checked_sub(1).filter(|&x| x < 8)?
    } else if let Some([c]) = b.strip_prefix(b"Control_") {
        if !c.is_ascii_alphabetic() {
            return None;
        }
        u16::from(c & 31)
    } else {
        NAMES.iter().find(|(_, name)| name.as_bytes() == b)?.0
    };
    match prefix {
        0 => valid(value).then_some(value),
        META if (F1..DEAD).contains(&value) => Some(META_F1 + (value - F1)),
        _ if value <= 255 => Some(prefix + value),
        _ => None,
    }
}

pub fn symbol(n: u16) -> String {
    if let Some((_, name)) = NAMES.iter().find(|(v, _)| *v == n) {
        return name.to_string();
    }
    match n {
        CONSOLE_1..=0xd837 => format!("Console_{}", n - CONSOLE_1 + 1),
        F1..=0xd9ff => format!("F{}", n - F1 + 1),
        META_F1..=0xdeff => format!("Meta_F{}", n - META_F1 + 1),
        LETTER..=0xdbff => format!("+{}", symbol(n - LETTER)),
        META..=0xdcff => format!("Meta_{}", symbol(n - META)),
        65..=90 | 97..=122 => (n as u8 as char).to_string(),
        0xd800..=0xdfff => format!("0x{n:04x}"),
        _ => format!("U+{n:04X}"),
    }
}

// keymaps(5) single-action shorthand on the low four modifier bits.
fn expand(v: u16, t: u8) -> u16 {
    let mut c = v as u8;
    if !(v < 256 || (LETTER..META).contains(&v)) || !c.is_ascii_alphabetic() {
        return v;
    }
    if t & 4 != 0 {
        c &= 31
    } else if t & 1 != 0 {
        c ^= 32
    }
    let prefix = if t & 8 != 0 {
        META
    } else if t & 4 == 0 {
        LETTER
    } else {
        0
    };
    prefix + u16::from(c)
}

fn columns(spec: &[u8]) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    for part in spec.split(|&b| b == b',') {
        let mut range = part.split(|&b| b == b'-');
        let start = byte(range.next()?)?;
        let end = match range.next() {
            None => start,
            Some(b) => byte(b)?,
        };
        if range.next().is_some() || start > end || out.last().is_some_and(|&n| n >= start) {
            return None;
        }
        out.extend(start..=end);
    }
    Some(out)
}

fn modifier(words: &[Vec<u8>]) -> Option<u8> {
    if words.len() == 1 && words[0].eq_ignore_ascii_case(b"plain") {
        return Some(0);
    }
    let mut table = 0;
    for word in words {
        let &(code, _) = NAMES.iter().find(|(n, s)| {
            (SHIFT..=CTRLR).contains(n) && word.eq_ignore_ascii_case(s.as_bytes())
        })?;
        table |= 1 << (code - SHIFT);
    }
    Some(table)
}

fn tokens(mut line: &[u8]) -> Option<Vec<Vec<u8>>> {
    let mut out = Vec::new();
    while let Some((&first, rest)) = line.split_first() {
        match first {
            b'#' | b'!' => break,
            b'=' => out.push(vec![first]),
            b'\'' | b'"' => {
                let mut word = vec![first];
                line = rest;
                loop {
                    let (&c, tail) = line.split_first()?;
                    line = tail;
                    if c == first {
                        break;
                    }
                    if c != b'\\' {
                        word.push(c);
                        continue;
                    }
                    let (&esc, tail) = line.split_first()?;
                    line = tail;
                    match esc {
                        b'n' => word.push(b'\n'),
                        b'0'..=b'7' => {
                            let mut v = esc - b'0';
                            for _ in 0..2 {
                                let Some(&d @ b'0'..=b'7') = line.first() else {
                                    break;
                                };
                                v = v.checked_mul(8)?.checked_add(d - b'0')?;
                                line = &line[1..];
                            }
                            word.push(v)
                        }
                        b'\\' | b'"' | b'\'' => word.push(esc),
                        _ => return None,
                    }
                }
                out.push(word);
                continue;
            }
            c if c.is_ascii_whitespace() => (),
            _ => {
                let end = line
                    .iter()
                    .position(|b| b.is_ascii_whitespace() || b"=#!".contains(b))
                    .unwrap_or(line.len());
                out.push(line[..end].to_vec());
                line = &line[end..];
                continue;
            }
        }
        line = rest;
    }
    Some(out)
}

fn character(token: &[u8]) -> Option<u8> {
    if let [b'\'', b] = token {
        Some(*b)
    } else {
        action(token)?.try_into().ok()
    }
}

type Row = (Option<u8>, u8, Vec<u16>);
#[derive(Default)]
struct Parser {
    tables: Option<Vec<u8>>,
    rows: Vec<Row>,
    strings: BTreeMap<u8, Vec<u8>>,
    accents: Vec<[u8; 3]>,
}

impl Parser {
    fn line(&mut self, words: &[Vec<u8>]) -> Option<()> {
        match words {
            [] => (),
            [directive, list] if directive == b"keymaps" => self.tables = Some(columns(list)?),
            [directive, name]
                if directive == b"charset" && name.eq_ignore_ascii_case(b"\"iso-8859-1") => {}
            [directive, key, eq, value] if directive == b"string" && eq == b"=" => {
                let index = action(key)?.checked_sub(F1)?.try_into().ok()?;
                let text = value.strip_prefix(b"\"")?;
                if text.len() > 511 || text.contains(&0) {
                    return None;
                }
                self.strings.insert(index, text.to_vec());
            }
            [directive, a, b, to, c]
                if directive == b"compose" && to == b"to" && self.accents.len() < 256 =>
            {
                self.accents
                    .push([character(a)?, character(b)?, character(c)?]);
            }
            _ => {
                let i = words.iter().position(|w| w == b"keycode")?;
                let [index, eq, actions @ ..] = &words[i + 1..] else {
                    return None;
                };
                if eq != b"=" || actions.len() > 256 || i > 0 && actions.len() != 1 {
                    return None;
                }
                let table = if i == 0 {
                    None
                } else {
                    Some(modifier(&words[..i])?)
                };
                let values = actions
                    .iter()
                    .map(|w| action(w))
                    .collect::<Option<Vec<_>>>()?;
                self.rows.push((table, byte(index)?, values));
            }
        }
        Some(())
    }

    fn read(&mut self, bytes: &[u8], dir: &Path, depth: usize) -> io::Result<()> {
        // Bound recursion for cyclic includes. Resolve file names as native bytes.
        if depth > 16 {
            return Err(error("keymap includes nested too deeply"));
        }
        let mut line = Vec::new();
        for (i, raw) in bytes.split(|b| *b == b'\n').enumerate() {
            let bad = || error(&format!("invalid map at line {}", i + 1));
            let raw = raw.strip_suffix(b"\r").unwrap_or(raw);
            if let Some(part) = raw.strip_suffix(b"\\") {
                line.extend_from_slice(part);
                continue;
            }
            line.extend_from_slice(raw);
            let words = tokens(&line).ok_or_else(bad)?;
            line.clear();
            if let [directive, name] = &words[..] {
                if directive == b"include" {
                    let name = name.strip_prefix(b"\"").ok_or_else(bad)?;
                    if let Some(data) = builtin(name) {
                        self.read(data, dir, depth + 1)?
                    } else {
                        let path = dir.join(OsStr::from_bytes(name));
                        self.read(
                            &std::fs::read(&path)?,
                            path.parent().unwrap_or(dir),
                            depth + 1,
                        )?
                    }
                    continue;
                }
            }
            self.line(&words).ok_or_else(bad)?;
        }
        if !line.is_empty() {
            return Err(error("unfinished keymap continuation"));
        }
        Ok(())
    }
}

pub fn quoted(b: u8) -> String {
    match b {
        b' '..=b'~' if !b"'\"\\".contains(&b) => (b as char).to_string(),
        _ => format!("\\{b:03o}"),
    }
}
impl Map {
    pub fn parse(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.read(bytes, Path::new("."))
    }
    pub fn read(&mut self, bytes: &[u8], dir: &Path) -> io::Result<()> {
        let mut p = Parser::default();
        p.read(bytes, dir, 0)?;
        let tables = p.tables.unwrap_or_else(|| {
            let count = p
                .rows
                .iter()
                .map(|(_, _, row)| row.len())
                .max()
                .unwrap_or(0);
            (0..count).map(|t| t as u8).collect()
        });
        for (table, key, row) in p.rows {
            if let Some(t) = table {
                self.keys.insert((t, key), row[0]);
                continue;
            }
            if row.len() > tables.len() {
                return Err(error("too many keymap columns"));
            }
            for (i, &t) in tables.iter().enumerate() {
                let v = if row.len() == 1 {
                    expand(row[0], t)
                } else {
                    row.get(i).copied().unwrap_or(HOLE)
                };
                self.keys.insert((t, key), v);
            }
        }
        self.strings.extend(p.strings);
        if !p.accents.is_empty() {
            self.accents.get_or_insert_with(Vec::new).extend(p.accents)
        }
        if self.accents.as_ref().is_some_and(|a| a.len() > 256) {
            return Err(error("too many compose entries"));
        }
        Ok(())
    }
    pub fn install(&self, dev: &Console) -> io::Result<()> {
        for (&(t, k), &n) in &self.keys {
            if dev.entry(t, k)? != n {
                dev.bind(t, k, n)?
            }
        }
        for (&i, text) in &self.strings {
            if dev.string(i)? != *text {
                dev.set_string(i, text)?
            }
        }
        if let Some(items) = &self.accents {
            dev.set_accents(items)?
        }
        Ok(())
    }
    pub fn write(&self, out: &mut impl Write, numeric: bool, full: bool) -> io::Result<()> {
        let show = |v| {
            if numeric {
                format!("0x{v:04x}")
            } else {
                symbol(v)
            }
        };
        if !self.keys.is_empty() {
            // Write dense rows for complete tables. Use explicit
            // modifiers for sparse overlays to preserve unspecified entries.
            let tables: Vec<_> = (0..=255u8)
                .filter(|&t| self.keys.range((t, 0)..=(t, 255)).next().is_some())
                .collect();
            let spec = tables
                .iter()
                .map(u8::to_string)
                .collect::<Vec<_>>()
                .join(",");
            writeln!(out, "keymaps {spec}")?;
            for k in 0..=255 {
                let row: Vec<_> = tables
                    .iter()
                    .filter_map(|&t| self.keys.get(&(t, k)).map(|&v| (t, v)))
                    .collect();
                if row.is_empty() {
                    continue;
                }
                if row.len() != tables.len() || row.len() == 1 {
                    for (t, v) in row {
                        if t == 0 {
                            write!(out, "plain ")?
                        }
                        for bit in 0..8 {
                            if t & (1 << bit) != 0 {
                                write!(out, "{} ", symbol(SHIFT + bit))?
                            }
                        }
                        writeln!(out, "keycode {k} = {}", show(v))?;
                    }
                } else {
                    write!(out, "keycode {k} =")?;
                    let first = row[0].1;
                    if !full && row.iter().all(|&(t, v)| expand(first, t) == v) {
                        write!(out, " {}", show(first))?;
                    } else {
                        for (_, v) in row {
                            write!(out, " {}", show(v))?
                        }
                    }
                    writeln!(out)?;
                }
            }
        }
        for (&index, text) in &self.strings {
            write!(out, "string F{} = \"", u16::from(index) + 1)?;
            for &b in text {
                write!(out, "{}", quoted(b))?
            }
            writeln!(out, "\"")?;
        }
        if let Some(items) = &self.accents {
            for &[a, b, c] in items {
                writeln!(
                    out,
                    "compose '{}' '{}' to '{}'",
                    quoted(a),
                    quoted(b),
                    quoted(c)
                )?
            }
        }
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn symbols_and_bytes_round_trip() {
        for n in 0..=u16::MAX {
            if valid(n) {
                assert_eq!(action(symbol(n).as_bytes()), Some(n), "{n:04x}");
            }
        }
        let mut m = Map::default();
        m.parse(b"keymaps 0-1,4,9\nkeycode 30 = z\nstring F31 = \"#\\377\xfe!\"\ncompose '^' 'a' to '\\342'\n").unwrap();
        assert_eq!(m.keys[&(4, 30)], 26);
        assert_eq!(m.keys[&(9, 30)], META + 90);
        assert_eq!(m.strings[&30], b"#\xff\xfe!");
        assert_eq!(m.accents, Some(vec![[94, 97, 226]]));
        let mut text = Vec::new();
        m.write(&mut text, false, false).unwrap();
        let mut copy = Map::default();
        copy.parse(&text).unwrap();
        assert_eq!(m, copy);
    }
    #[test]
    fn layout_modifiers_and_backslash() {
        for (name, plain, shifted) in [
            ("us", '\\', '|'),
            ("uk", '#', '~'),
            ("de", '#', '\''),
            ("fr", '*', 'µ'),
            ("dvorak", '\\', '|'),
        ] {
            let mut m = Map::default();
            m.parse(builtin(name.as_bytes()).unwrap()).unwrap();
            for (key, modifier) in [
                (29, CONTROL),
                (42, SHIFT),
                (54, SHIFT),
                (56, ALT),
                (97, CONTROL),
            ] {
                assert_eq!(m.keys[&(0, key)], modifier, "{name} keycode {key}");
            }
            assert_eq!(m.keys[&(0, 43)], plain as u16, "{name}");
            assert_eq!(m.keys[&(1, 43)], shifted as u16, "{name}");
        }
    }
    #[test]
    fn chart_positions() {
        for (name, key, table, expected) in [
            ("us", 16, 0, "+q"),
            ("uk", 4, 1, "U+00A3"),
            ("de", 21, 0, "+z"),
            ("fr", 16, 0, "+a"),
            ("dvorak", 31, 0, "+o"),
            ("de", 16, 2, "U+0040"),
            ("fr", 9, 2, "U+005C"),
        ] {
            let mut m = Map::default();
            m.parse(builtin(name.as_bytes()).unwrap()).unwrap();
            assert_eq!(
                m.keys.get(&(table, key)).copied(),
                action(expected.as_bytes()),
                "{name}"
            );
        }
    }
}
