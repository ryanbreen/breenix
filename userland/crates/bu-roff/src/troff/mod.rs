//! A formatter for the roff language of groff(7), for terminals, with the
//! macros of man(7). The behavior was settled by giving the reference small
//! documents and reading its output.
mod input;
mod layout;
mod man;
mod number;
mod page;
mod request;
mod tty;

use crate::glyphs::GLYPHS;
use input::{Item, Kind, Text, Tok};
use layout::{quantum, Env, Glyph, Node};
use std::{
    collections::{HashMap, HashSet},
    io::Write,
    sync::OnceLock,
};

/// The unit of measure is 1/240 inch, of which a character takes 24 across
/// and 40 down.
const INCH: i64 = 240;
const HORIZONTAL: i64 = 24;
const VERTICAL: i64 = 40;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Device {
    #[default]
    Utf8,
    Latin1,
    Ascii,
}

/// How to format, as nroff(1)'s options say.
#[derive(Clone, Debug, Default)]
pub struct Settings {
    pub device: Device,
    /// Overstrike instead of using ECMA-48 sequences.
    pub overstrike: bool,
    /// Use tabs for wide gaps.
    pub tabs: bool,
    /// Slant instead of underlining.
    pub slanted: bool,
    /// Load the man macros.
    pub man: bool,
    /// Registers and strings to set, with a register's value an expression.
    pub registers: Vec<(String, String)>,
    pub strings: Vec<(String, String)>,
    pub first_page: Option<i64>,
    /// The ranges of pages to print; none for all.
    pub pages: Vec<(i64, i64)>,
    /// Another document could not be read, so the last line stays unfinished.
    pub truncated: bool,
}

/// A terminal's four fonts.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Font {
    bold: bool,
    italic: bool,
}

impl Font {
    const ROMAN: Self = Self {
        bold: false,
        italic: false,
    };
    const ITALIC: Self = Self {
        bold: false,
        italic: true,
    };
    const BOLD: Self = Self {
        bold: true,
        italic: false,
    };
    const BOTH: Self = Self {
        bold: true,
        italic: true,
    };

    /// The font's mounting position.
    fn position(self) -> i64 {
        1 + i64::from(self.italic) + 2 * i64::from(self.bold)
    }
}

/// Why processing stopped before the end of the input.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Fault {
    Finished,
    Failed,
}

/// What a control line's name means.
#[derive(Clone, Copy, Debug)]
enum Name {
    /// A macro, string, or diversion, by its index.
    Object(usize),
    Request(&'static str),
    Man(&'static str),
}

struct Troff<'a> {
    settings: &'a Settings,
    err: &'a mut dyn Write,
    out: Vec<u8>,
    frames: Vec<input::Frame>,
    /// Frames below this one belong to what a trap interrupted.
    floor: usize,
    nested: usize,
    tok: Tok,
    /// `self.tok` is still to be processed.
    hold: bool,
    /// How many frames there were when `self.tok` was read.
    level: usize,
    line: usize,
    fault: Option<Fault>,

    names: HashMap<String, Name>,
    objects: Vec<Text>,
    register_names: HashMap<String, usize>,
    registers: Vec<number::Register>,
    /// Where `|` in an expression counts from.
    origin: i64,

    escape: Option<char>,
    /// Whether the request being run may break the line.
    breaks: bool,
    conditions: Vec<bool>,
    translations: HashMap<String, Tok>,
    characters: HashMap<String, Vec<Item>>,
    /// `.cflags` settings.
    flags: HashMap<char, i64>,
    hyphen_words: HashMap<String, Vec<usize>>,
    unknown: HashSet<String>,
    colors: bool,
    in_title: bool,
    page_char: Option<char>,
    characters_read: u64,

    env: Env,
    env_name: String,
    envs: HashMap<String, Env>,
    env_stack: Vec<String>,

    top: page::Top,
    diversions: Vec<page::Diversion>,
    page_number: i64,
    next_page: Option<i64>,
    /// How many pages have ended.
    pages: u64,
    mark: i64,
    saved_space: i64,
    done: bool,
    end_macro: Option<String>,
    blank_macro: Option<String>,
    space_macro: Option<String>,

    man: Option<man::Man>,
}

/// Format documents one after another. The result is the output and whether
/// nothing stopped the formatter early.
pub fn nroff(
    settings: &Settings,
    documents: &[(String, String)],
    err: &mut dyn Write,
) -> (Vec<u8>, bool) {
    let mut troff = Troff::new(settings, err);
    let device = match settings.device {
        Device::Utf8 => "utf8",
        Device::Latin1 => "latin1",
        Device::Ascii => "ascii",
    };
    troff.define(".T", input::text(device));
    for (name, value) in &settings.strings {
        troff.define(name, input::text(value));
    }
    for (name, value) in &settings.registers {
        if let Some(value) = troff.measure(value, 'u') {
            troff.set_register(name, value);
        }
    }
    if settings.man {
        troff.load_man();
    }
    for (name, document) in documents {
        troff.push_file(document, name);
        troff.run();
        if troff.fault.is_some() {
            break;
        }
    }
    troff.conclude()
}

impl<'a> Troff<'a> {
    fn new(settings: &'a Settings, err: &'a mut dyn Write) -> Self {
        let requests = request::REQUESTS.iter().map(|&r| (r, Name::Request(r)));
        let ignored = request::IGNORED.iter().map(|&r| (r, Name::Request("")));
        let macros = man::MACROS.iter().map(|&m| (m, Name::Man(m)));
        let mut troff = Self {
            settings,
            err,
            out: Vec::new(),
            frames: Vec::new(),
            floor: 0,
            nested: 0,
            tok: Tok::Eof,
            hold: false,
            level: 0,
            line: 0,
            fault: None,
            names: requests
                .chain(ignored)
                .chain(macros.filter(|_| settings.man))
                .map(|(name, value)| (name.to_owned(), value))
                .collect(),
            objects: Vec::new(),
            register_names: HashMap::new(),
            registers: Vec::new(),
            origin: 0,
            escape: Some('\\'),
            breaks: true,
            conditions: Vec::new(),
            translations: HashMap::new(),
            characters: HashMap::new(),
            flags: HashMap::new(),
            hyphen_words: HashMap::new(),
            unknown: HashSet::new(),
            colors: true,
            in_title: false,
            page_char: Some('%'),
            characters_read: 0,
            env: Env::new(),
            env_name: "0".into(),
            envs: HashMap::new(),
            env_stack: Vec::new(),
            top: page::Top {
                length: 66 * VERTICAL,
                ..page::Top::default()
            },
            diversions: Vec::new(),
            page_number: settings.first_page.unwrap_or(1),
            next_page: None,
            pages: 0,
            mark: 0,
            saved_space: 0,
            done: false,
            end_macro: None,
            blank_macro: None,
            space_macro: None,
            man: None,
        };
        troff.env.leader_glyph = troff.character('.');
        troff
    }

    /// Report a problem at the current place in the input.
    fn say(&mut self, message: &str) {
        self.say_as("troff", message);
    }

    fn say_as(&mut self, who: &str, message: &str) {
        let place = match self.file_name() {
            file if file.is_empty() => String::new(),
            file => format!("{file}:{}: ", self.line),
        };
        let place = if place.is_empty() { " " } else { &place };
        let _ = writeln!(self.err, "{who}:{place}{message}");
    }

    fn file_name(&self) -> String {
        self.frames
            .iter()
            .rev()
            .find(|f| f.kind == Kind::File)
            .map_or(String::new(), |f| f.name.clone())
    }

    fn push_file(&mut self, document: &str, name: &str) {
        let mut items: Vec<Item> = document
            .chars()
            // C0 controls other than these are not valid input.
            .filter(|c| !c.is_control() || matches!(c, '\n' | '\t' | '\u{1}'))
            .map(Item::Char)
            .collect();
        if items.last().is_some_and(|c| *c != Item::Char('\n')) {
            items.push(Item::Char('\n'));
        }
        self.push(items.into(), Kind::File, name, None);
    }

    fn renumber(&mut self, line: usize, name: String) {
        if let Some(frame) = self.frames.iter_mut().rev().find(|f| f.kind == Kind::File) {
            frame.line = line;
            if !name.is_empty() {
                frame.name = name;
            }
        }
    }

    /// The value of a string, macro, or diversion.
    fn object(&self, name: &str) -> Option<Text> {
        match self.names.get(name) {
            Some(&Name::Object(index)) => Some(self.objects[index].clone()),
            _ => None,
        }
    }

    /// Run the end macro, print the last page, and give up the output.
    fn conclude(mut self) -> (Vec<u8>, bool) {
        let failed = self.fault == Some(Fault::Failed) || self.settings.truncated;
        self.fault = None;
        self.frames.clear();
        if !failed {
            if let Some(name) = self.end_macro.take() {
                self.spring(&name);
            }
            self.break_partial();
            if self.man.is_some() {
                self.end_man();
            }
            self.done = true;
            // A page that the last line filled is not followed by another.
            let blank = self.top.position == 0 && self.top.cells.is_empty();
            if self.top.started && !(blank && self.pages > 0) {
                self.eject();
            }
        } else if self.top.started {
            if self.man.is_some() {
                self.top.length = self.top.position.max(VERTICAL);
            }
            self.flush_page();
        }
        (self.out, !failed)
    }

    fn break_partial(&mut self) {
        if !self.env.partial.nodes.is_empty() {
            self.break_line(false);
        }
    }

    /// The table's row for a special character.
    fn lookup(&self, name: &str) -> Option<String> {
        static TABLE: OnceLock<HashMap<&str, [&str; 3]>> = OnceLock::new();
        let table = TABLE.get_or_init(|| {
            GLYPHS
                .iter()
                .map(|&(name, utf8, latin1, ascii)| (name, [utf8, latin1, ascii]))
                .collect()
        });
        let column = self.settings.device as usize;
        if name == "ru" {
            return Some("_".into());
        }
        if let Some(row) = table.get(name) {
            // Some have no form in ASCII.
            return Some(row[column].to_owned()).filter(|text| !text.is_empty());
        }
        if let Some(code) = name.strip_prefix("char") {
            let c = char::from_u32(code.parse().ok()?)?;
            return self.plain_char(c);
        }
        if let Some(codes) = name.strip_prefix('u') {
            let codes: Option<Vec<char>> = codes
                .split('_')
                .map(|code| {
                    (code.len() >= 4)
                        .then(|| char::from_u32(u32::from_str_radix(code, 16).ok()?))
                        .flatten()
                })
                .collect();
            return self.combined(&codes?);
        }
        if name.contains(' ') {
            let mut chars = Vec::new();
            for (i, part) in name.split_ascii_whitespace().enumerate() {
                let accent = match part {
                    "aa" => '\u{301}',
                    "ga" => '\u{300}',
                    "a^" | "^" | "ha" => '\u{302}',
                    "a~" | "~" | "ti" => '\u{303}',
                    "ad" => '\u{308}',
                    "ac" => '\u{327}',
                    "ah" => '\u{30c}',
                    "ao" => '\u{30a}',
                    _ if i == 0 && part.chars().count() == 1 => part.chars().next()?,
                    _ => return None,
                };
                chars.push(accent);
            }
            return self.combined(&chars);
        }
        None
    }

    /// A character with its accents, as the table has it or one by one.
    fn combined(&self, codes: &[char]) -> Option<String> {
        if let &[base, accent] = codes {
            let mark = match accent {
                '\u{300}' => "`",
                '\u{301}' => "'",
                '\u{302}' => "^",
                '\u{303}' => "~",
                '\u{308}' => ":",
                '\u{30a}' => "o",
                '\u{30c}' => "v",
                '\u{327}' => ",",
                _ => "",
            };
            if !mark.is_empty() {
                if let Some(found) = self.lookup(&format!("{mark}{base}")) {
                    return Some(found);
                }
            }
        }
        codes.iter().map(|&c| self.plain_char(c)).collect()
    }

    /// How the device shows a character, or `None` when it cannot.
    fn plain_char(&self, c: char) -> Option<String> {
        let direct = match self.settings.device {
            Device::Utf8 => true,
            Device::Latin1 => (c as u32) < 256,
            Device::Ascii => c.is_ascii(),
        };
        if direct {
            return Some(c.to_string());
        }
        let column = self.settings.device as usize;
        GLYPHS
            .iter()
            .find(|row| row.1.chars().eq([c]))
            .map(|row| [row.1, row.2, row.3][column].to_owned())
    }

    fn glyph(&mut self, text: &str, code: char) -> Node {
        self.characters_read += 1;
        // A backspace takes back the column before it.
        let columns: i64 = text
            .chars()
            .map(|c| match c {
                '\x08' => -1,
                c => i64::from(bu_locale::wcwidth(c).max(0)),
            })
            .sum();
        Node::Glyph(Glyph {
            text: text.into(),
            width: columns * HORIZONTAL,
            style: self.env.style(),
            code,
        })
    }

    fn warn_unknown(&mut self, name: &str) {
        if self.unknown.insert(name.to_owned()) {
            self.say(&format!("warning: special character '{name}' not defined"));
        }
    }

    /// A special character by its groff_char(7) name.
    fn special(&mut self, name: &str) -> Option<Node> {
        if let Some(to) = self.translations.get(&format!("\\{name}")).cloned() {
            return self.translated(to);
        }
        if name == "-" && self.settings.man {
            return Some(self.glyph("-", '−'));
        }
        let Some(text) = self.lookup(name) else {
            self.warn_unknown(name);
            return None;
        };
        let code = match name {
            "hy" => '-',
            "em" => '—',
            // Unlike a typed quote, this one can end a sentence's word.
            "dq" => ' ',
            _ => {
                // The utf8 form tells what the character is on any device.
                let row = GLYPHS.iter().find(|row| row.0 == name);
                let shown = row.map_or(text.as_str(), |row| row.1);
                shown.chars().next().unwrap_or(' ')
            }
        };
        Some(self.glyph(&text, code))
    }

    /// An ordinary input character.
    fn character(&mut self, c: char) -> Option<Node> {
        if self.in_title && Some(c) == self.page_char {
            let number = self.register_text("%");
            let nodes = number.chars().map(|c| self.glyph(&c.to_string(), c));
            return Some(Node::Group(nodes.collect()));
        }
        if !self.translations.is_empty() {
            if let Some(to) = self.translations.get(&c.to_string()).cloned() {
                return self.translated(to);
            }
        }
        if !self.settings.man {
            // groff_char(7): these typed characters are typographic ones,
            // which the man macros undo for the sake of code.
            let name = match c {
                '\'' => "cq",
                '`' => "oq",
                '-' => "hy",
                _ => "",
            };
            if !name.is_empty() && self.settings.device == Device::Utf8 {
                let text = self.lookup(name)?;
                let code = if c == '-' { '-' } else { text.chars().next()? };
                return Some(self.glyph(&text, code));
            }
            if self.settings.device == Device::Utf8 && matches!(c, '^' | '~') {
                return Some(self.glyph(if c == '^' { "ˆ" } else { "˜" }, c));
            }
        }
        let Some(text) = self.plain_char(c) else {
            self.warn_unknown(&format!("u{:04X}", c as u32));
            return None;
        };
        Some(self.glyph(&text, c))
    }

    fn translated(&mut self, to: Tok) -> Option<Node> {
        match to {
            Tok::Char(c) | Tok::Quoted(c) => {
                let saved = std::mem::take(&mut self.translations);
                let node = self.character(c);
                self.translations = saved;
                node
            }
            Tok::Special(name) => {
                let saved = std::mem::take(&mut self.translations);
                let node = self.special(&name);
                self.translations = saved;
                node
            }
            _ => Some(Node::Motion(self.env.space)),
        }
    }
}
