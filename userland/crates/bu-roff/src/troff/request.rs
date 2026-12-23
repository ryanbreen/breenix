//! The requests of groff(7).
use super::{
    input::{text, Item, Kind, Tok},
    layout::{quantum, Env},
    page::Diversion,
    Fault, Name, Node, Troff, HORIZONTAL, VERTICAL,
};
use crate::hyphen;

/// Every request that does something here.
pub(crate) const REQUESTS: &[&str] = &[
    "ab",
    "ad",
    "af",
    "aln",
    "als",
    "am",
    "am1",
    "as",
    "as1",
    "blm",
    "boxa",
    "box",
    "bp",
    "br",
    "break",
    "brp",
    "c2",
    "cc",
    "ce",
    "cf",
    "cflags",
    "ch",
    "char",
    "chop",
    "color",
    "continue",
    "cu",
    "da",
    "de",
    "de1",
    "di",
    "do",
    "ds",
    "ds1",
    "dt",
    "ec",
    "el",
    "em",
    "eo",
    "ev",
    "evc",
    "ex",
    "fcolor",
    "fi",
    "fl",
    "ft",
    "gcolor",
    "hc",
    "hlm",
    "hw",
    "hy",
    "hym",
    "hys",
    "ie",
    "if",
    "ig",
    "in",
    "it",
    "itc",
    "lc",
    "length",
    "lf",
    "ll",
    "ls",
    "lsm",
    "lt",
    "mc",
    "mk",
    "mso",
    "msoquiet",
    "na",
    "ne",
    "nf",
    "nh",
    "nm",
    "nn",
    "nop",
    "nr",
    "ns",
    "nx",
    "open",
    "opena",
    "os",
    "pc",
    "pi",
    "pl",
    "pn",
    "po",
    "pso",
    "rchar",
    "return",
    "rj",
    "rm",
    "rn",
    "rnn",
    "rr",
    "rs",
    "rt",
    "shift",
    "so",
    "soquiet",
    "sp",
    "ss",
    "stringdown",
    "stringup",
    "substring",
    "sv",
    "sy",
    "ta",
    "tc",
    "ti",
    "tl",
    "tm",
    "tm1",
    "tmc",
    "tr",
    "trf",
    "ul",
    "vs",
    "wh",
    "while",
];

/// Requests for what a terminal cannot show or this formatter need not do.
pub(crate) const IGNORED: &[&str] = &[
    "asciify",
    "backtrace",
    "bd",
    "brnl",
    "brpnl",
    "cp",
    "cs",
    "defcolor",
    "device",
    "devicem",
    "fam",
    "fchar",
    "fp",
    "fschar",
    "fspecial",
    "fzoom",
    "hcode",
    "hla",
    "hpf",
    "hpfa",
    "hpfcode",
    "kern",
    "lg",
    "linetabs",
    "output",
    "pev",
    "pm",
    "pnr",
    "ps",
    "psbb",
    "ptr",
    "sizes",
    "special",
    "spreadwarn",
    "sty",
    "tkf",
    "trin",
    "trnt",
    "troff",
    "uf",
    "unformat",
    "vpt",
    "warn",
    "warnscale",
    "writec",
    "writem",
];

impl Troff<'_> {
    /// Process input until it ends.
    pub(crate) fn run(&mut self) {
        let mut start = true;
        let mut continued = false;
        while self.fault.is_none() {
            self.next();
            if start {
                match self.tok {
                    Tok::Eof => return,
                    Tok::Char(c) if c == self.env.control || c == self.env.control_no_break => {
                        self.breaks = c == self.env.control;
                        self.control_line();
                        continue;
                    }
                    Tok::Left => {
                        self.opened();
                        continue;
                    }
                    Tok::Right => continue,
                    Tok::Loop => {
                        self.test_loop();
                        continue;
                    }
                    Tok::Vertical(n) => {
                        self.break_line(false);
                        self.space(n);
                        continue;
                    }
                    Tok::Newline if !continued => {
                        self.blank_line();
                        continue;
                    }
                    Tok::Space if !continued => {
                        if self.leading_spaces() {
                            continue;
                        }
                    }
                    _ => self.start_page(),
                }
            }
            start = false;
            match self.tok {
                Tok::Eof => {
                    self.end_input_line();
                    return;
                }
                Tok::Newline => {
                    continued = self.env.partial.interrupted;
                    self.end_input_line();
                    start = true;
                }
                Tok::Loop => self.test_loop(),
                Tok::Space => {
                    if self.env.partial.spread {
                        self.env.partial.spread = false;
                        self.break_line(true);
                    } else {
                        self.add();
                        if self.env.partial.pending == 1 {
                            self.fill();
                        }
                    }
                }
                _ => self.add(),
            }
        }
    }

    fn blank_line(&mut self) {
        if let Some(name) = self.blank_macro.clone() {
            return self.spring(&name);
        }
        self.break_line(false);
        if !self.top.no_space {
            self.space(self.env.spacing);
        }
    }

    /// Spaces at the start of a line break the text before it and are kept.
    /// Returns whether the line had nothing else.
    fn leading_spaces(&mut self) -> bool {
        let mut count = 1;
        self.next();
        while self.tok == Tok::Space {
            count += 1;
            self.next();
        }
        if self.tok == Tok::Newline {
            self.blank_line();
            return true;
        }
        self.set_register("lsn", count);
        self.set_register("lss", count * self.env.space);
        if let Some(name) = self.space_macro.clone() {
            self.spring(&name);
        } else {
            self.break_line(false);
            self.append(Node::Motion(count * self.env.space));
        }
        self.env.partial.start = self.env.partial.width;
        false
    }

    /// `\{` was read: the block's text starts after its line.
    fn opened(&mut self) {
        if self.peek_is('\n') {
            self.raw();
        }
    }

    pub(crate) fn skip_spaces(&mut self) {
        while matches!(self.tok, Tok::Space | Tok::Tab) {
            self.next();
        }
    }

    pub(crate) fn ended(&self) -> bool {
        matches!(self.tok, Tok::Newline | Tok::Eof)
    }

    /// Read a name or other word that starts at `self.tok`.
    pub(crate) fn word(&mut self) -> String {
        self.skip_spaces();
        self.bare_word()
    }

    fn bare_word(&mut self) -> String {
        let mut name = String::new();
        while let Tok::Char(c) | Tok::Quoted(c) = self.tok {
            name.push(c);
            self.next();
        }
        name
    }

    fn skip_line(&mut self) {
        if !self.ended() {
            self.copy_line();
            self.tok = Tok::Newline;
        }
    }

    /// The rest of the line as text in copy mode.
    fn rest(&mut self) -> Vec<Item> {
        if self.ended() {
            return vec![];
        }
        let value = self.copy_value();
        self.tok = Tok::Newline;
        value
    }

    fn rest_text(&mut self) -> String {
        plain(&self.rest())
    }

    /// Run the request or macro on a control line.
    fn control_line(&mut self) {
        self.next();
        self.skip_spaces();
        self.dispatch();
    }

    fn dispatch(&mut self) {
        let name = self.bare_word();
        match self.names.get(&name) {
            Some(&Name::Object(index)) => {
                let body = self.objects[index].clone();
                let args = if self.ended() {
                    vec![]
                } else {
                    self.arguments()
                };
                self.push(body, Kind::Macro, &name, Some(args));
            }
            Some(&Name::Request(request)) => self.request(request),
            Some(&Name::Man(request)) => {
                let args = if self.ended() {
                    vec![]
                } else {
                    self.arguments()
                };
                self.man_macro(request, &args);
            }
            None => {
                let start: String = name.chars().take(2).collect();
                if name.chars().count() > 2
                    && self.names.contains_key(&start)
                    && self.unknown.insert(format!(".{name}"))
                {
                    self.say(&format!(
                        "warning: macro '{name}' not defined (possibly missing space after '{start}')"
                    ));
                }
                self.skip_line();
            }
        }
    }

    fn brk(&mut self) {
        if self.breaks {
            self.break_line(false);
        }
    }

    /// An optional number, relative to `old` when it has a sign.
    fn optional(&mut self, scale: char, old: i64) -> Option<i64> {
        self.skip_spaces();
        if self.ended() {
            return None;
        }
        self.number_from(scale, Some(old))
    }

    fn count(&mut self) -> i64 {
        self.skip_spaces();
        if self.ended() {
            1
        } else {
            self.number('u').unwrap_or(0)
        }
    }

    fn request(&mut self, name: &str) {
        self.perform(name);
        if !self.hold {
            self.skip_line();
        }
    }

    fn perform(&mut self, name: &str) {
        match name {
            "" => (),
            "br" => self.brk(),
            "brp" => self.break_line(true),
            "fl" => self.brk(),
            "sp" => {
                self.brk();
                self.skip_spaces();
                self.origin = self.position_now();
                let n = if self.ended() { None } else { self.number('v') };
                self.origin = 0;
                if !self.top.no_space {
                    self.space(quantum(n.unwrap_or(self.env.spacing), VERTICAL));
                }
            }
            "bp" => {
                self.brk();
                let page = self.optional('u', self.page_number);
                if !self.top.started {
                    self.page_number = page.unwrap_or(self.page_number);
                    self.start_page();
                } else if page.is_some() || !self.top.no_space {
                    self.next_page = page.or(self.next_page);
                    self.eject();
                }
            }
            "pn" => {
                if let Some(n) = self.optional('u', self.page_number) {
                    self.next_page = Some(n);
                }
            }
            "pl" => {
                let old = self.top.length;
                let new = self.optional('v', old).unwrap_or(66 * VERTICAL);
                self.top.length = quantum(new, VERTICAL).max(VERTICAL);
            }
            "po" => {
                self.brk();
                if let Some(n) = self.optional('m', self.top.offset) {
                    self.top.offset = quantum(n, HORIZONTAL).max(0);
                }
            }
            "ne" => {
                let n = self.optional('v', 0).unwrap_or(self.env.spacing);
                self.start_page();
                let room = self.to_trap();
                if room < n {
                    self.space(room);
                }
            }
            "sv" => {
                let n = self.optional('v', 0).unwrap_or(self.env.spacing);
                if self.to_trap() >= n {
                    self.space(n);
                } else {
                    self.saved_space = n;
                }
            }
            "os" => {
                let n = std::mem::take(&mut self.saved_space);
                if n > 0 {
                    self.space(n);
                }
            }
            "ns" => self.top.no_space = true,
            "rs" => self.top.no_space = false,
            "mk" => {
                let name = self.word();
                let at = self.position_now();
                if name.is_empty() {
                    match self.diversions.last_mut() {
                        Some(d) => d.mark = at,
                        None => self.mark = at,
                    }
                } else {
                    self.set_register(&name, at);
                }
            }
            "rt" => {
                let at = self.position_now();
                let mark = self.diversions.last().map_or(self.mark, |d| d.mark);
                let target = self.optional('v', at).unwrap_or(mark);
                if target < at {
                    self.space(target - at);
                }
            }
            "fi" | "nf" => {
                self.brk();
                self.env.fill = name == "fi";
            }
            "ad" => {
                self.skip_spaces();
                if let Tok::Char(c) = self.tok {
                    let (alignment, on) = match c {
                        '0' | 'l' => ('l', true),
                        '1' | 'b' | 'n' => ('b', true),
                        '2' => ('c', false),
                        '3' | 'c' => ('c', true),
                        '4' => ('r', false),
                        '5' | 'r' => ('r', true),
                        _ => return,
                    };
                    self.env.alignment = alignment;
                    self.env.adjust = on;
                } else {
                    // `.ad` alone sets both edges again after `.ad l`.
                    if self.env.alignment == 'l' {
                        self.env.alignment = 'b';
                    }
                    self.env.adjust = true;
                }
            }
            "na" => self.env.adjust = false,
            "ce" | "rj" => {
                self.brk();
                let n = self.count().max(0);
                (self.env.center, self.env.right) = if name == "ce" { (n, 0) } else { (0, n) };
            }
            "in" => {
                self.brk();
                self.skip_spaces();
                let old = self.env.indent;
                let new = if self.ended() {
                    Some(self.env.previous_indent)
                } else {
                    self.optional('m', old)
                };
                if let Some(new) = new {
                    self.env.previous_indent = old;
                    self.env.indent = quantum(new, HORIZONTAL).max(0);
                    self.env.temporary = None;
                }
            }
            "ti" => {
                self.brk();
                if let Some(n) = self.optional('m', self.env.indent) {
                    self.env.temporary = Some(quantum(n, HORIZONTAL).max(0));
                }
            }
            "ll" => {
                let old = self.env.length;
                let new = self.optional('m', old).unwrap_or(self.env.previous_length);
                self.env.previous_length = old;
                self.env.length = quantum(new, HORIZONTAL).max(HORIZONTAL);
            }
            "lt" => {
                let old = self.env.title_length;
                let new = self
                    .optional('m', old)
                    .unwrap_or(self.env.previous_title_length);
                self.env.previous_title_length = old;
                self.env.title_length = quantum(new, HORIZONTAL).max(0);
            }
            "vs" => {
                let old = self.env.spacing;
                let new = self.optional('p', old).unwrap_or(self.env.previous_spacing);
                self.env.previous_spacing = old;
                self.env.spacing = quantum(new, VERTICAL).max(VERTICAL);
            }
            "ls" => {
                let old = self.env.line_spacing;
                let new = self
                    .optional('u', old)
                    .unwrap_or(self.env.previous_line_spacing);
                self.env.previous_line_spacing = old;
                self.env.line_spacing = new.max(1);
            }
            "ss" => {
                if let Some(n) = self.optional('u', 0) {
                    let size = |n: i64| quantum(n * HORIZONTAL / 12, HORIZONTAL).max(0);
                    self.env.space = size(n);
                    self.env.sentence = size(self.optional('u', 0).unwrap_or(n));
                }
            }
            "ft" => {
                let name = self.word();
                self.select_font(&name);
            }
            "ul" | "cu" => {
                self.env.underline = self.count().max(0);
                self.env.continuous = name == "cu";
            }
            "gcolor" | "fcolor" => {
                let color = self.word();
                self.select_color(&color, name == "fcolor");
            }
            "color" => self.colors = self.count() != 0,
            "hy" => self.env.hyphenation = self.optional('u', 0).unwrap_or(4),
            "nh" => self.env.hyphenation = 0,
            "hlm" => self.env.hyphen_limit = self.optional('u', 0).unwrap_or(-1),
            // The margins within which a line may stay short have no effect
            // on the reference's adjusted lines.
            "hym" | "hys" => {
                let n = self.optional('m', 0).unwrap_or(0);
                self.set_register(if name == "hym" { ".hym" } else { ".hys" }, n);
            }
            "hc" => self.env.hyphen_char = self.character_argument(),
            "hw" => {
                for word in self.rest_text().split_whitespace() {
                    let (letters, positions) = hyphen::marked(word);
                    self.hyphen_words.insert(letters, positions);
                }
            }
            "ta" => self.set_tabs(),
            "tc" => self.env.tab_glyph = self.glyph_argument(),
            "lc" => self.env.leader_glyph = self.glyph_argument(),
            "mc" => {
                self.skip_spaces();
                self.env.margin = None;
                if !self.ended() {
                    let glyph = self.glyph_argument();
                    let distance = self.optional('m', 0).unwrap_or(HORIZONTAL);
                    self.env.margin = glyph.map(|g| (vec![g], distance));
                }
            }
            "nm" => {
                self.skip_spaces();
                self.env.numbering = if self.ended() {
                    None
                } else {
                    let old = self.env.numbering;
                    self.number_from('u', Some(old.unwrap_or(0)))
                };
            }
            "nn" => self.env.unnumbered = self.count(),
            "cc" => self.env.control = self.character_argument().unwrap_or('.'),
            "c2" => self.env.control_no_break = self.character_argument().unwrap_or('\''),
            "ec" => {
                // The argument may be the current escape character.
                self.escape = Some('\\');
                if self.tok == Tok::Space {
                    match self.raw() {
                        Some(Item::Char('\n')) => self.tok = Tok::Newline,
                        Some(Item::Char(c)) => self.escape = Some(c),
                        _ => (),
                    }
                }
            }
            "eo" => self.escape = None,
            "tr" => self.translate(),
            "cflags" => {
                if let Some(flags) = self.optional('u', 0) {
                    while !self.ended() {
                        if let Some(Node::Glyph(g)) = self.glyph_argument() {
                            self.flags.insert(g.code, flags);
                        }
                    }
                }
            }
            "char" | "rchar" => {
                self.skip_spaces();
                let key = match std::mem::replace(&mut self.tok, Tok::Dummy) {
                    Tok::Special(name) => name,
                    Tok::Char(c) => c.to_string(),
                    other => {
                        self.tok = other;
                        return;
                    }
                };
                if name == "rchar" {
                    self.characters.remove(&key);
                } else {
                    self.next();
                    let value = self.rest();
                    self.characters.insert(key, value);
                }
            }
            "nr" => {
                let name = self.word();
                self.skip_spaces();
                if name.is_empty() || self.ended() {
                    return;
                }
                let old = self.value(&name);
                if let Some(value) = self.number_from('u', Some(old)) {
                    self.set_register(&name, value);
                    if let Some(step) = self.optional('u', 0) {
                        self.set_step(&name, step);
                    }
                }
            }
            "af" => {
                let name = self.word();
                let format = self.word();
                self.set_format(&name, &format);
            }
            "rr" => {
                let name = self.word();
                self.register_names.remove(&name);
            }
            "rnn" => {
                let (old, new) = (self.word(), self.word());
                if let Some(index) = self.register_names.remove(&old) {
                    self.register_names.insert(new, index);
                }
            }
            "aln" => {
                let (new, old) = (self.word(), self.word());
                self.alias_register(&new, &old);
            }
            "ds" | "ds1" | "as" | "as1" => {
                let key = self.word();
                if key.is_empty() {
                    return;
                }
                let value = self.rest();
                if name.starts_with('d') {
                    self.names.remove(&key);
                    self.define(&key, value);
                } else {
                    self.extend(&key, value);
                }
            }
            "de" | "de1" | "am" | "am1" => {
                let key = self.word();
                let end = self.word();
                self.skip_line();
                let body = self.definition(&end, true);
                if key.is_empty() {
                    return;
                }
                if name.starts_with('d') {
                    self.names.remove(&key);
                    self.define(&key, body);
                } else {
                    self.extend(&key, body);
                }
                self.call_end(&end);
            }
            "ig" => {
                let end = self.word();
                self.skip_line();
                self.definition(&end, false);
                self.call_end(&end);
            }
            "rm" => {
                while !self.ended() {
                    let name = self.word();
                    if name.is_empty() {
                        break;
                    }
                    self.names.remove(&name);
                }
            }
            "rn" => {
                let (old, new) = (self.word(), self.word());
                if let Some(value) = self.names.remove(&old) {
                    self.names.insert(new, value);
                }
            }
            "als" => {
                let (new, old) = (self.word(), self.word());
                if let Some(&value) = self.names.get(&old) {
                    self.names.insert(new, value);
                }
            }
            "chop" => {
                let name = self.word();
                self.edit(&name, |value| {
                    value.pop();
                });
            }
            "stringup" | "stringdown" => {
                let up = name == "stringup";
                let key = self.word();
                self.edit(&key, |value| {
                    for item in value {
                        if let Item::Char(c) = item {
                            *c = if up {
                                c.to_ascii_uppercase()
                            } else {
                                c.to_ascii_lowercase()
                            };
                        }
                    }
                });
            }
            "substring" => {
                let name = self.word();
                let from = self.optional_plain().unwrap_or(0);
                let to = self.optional_plain().unwrap_or(-1);
                self.edit(&name, |value| {
                    let len = value.len() as i64;
                    let place = |n: i64| if n < 0 { len + n } else { n };
                    let (mut a, mut b) = (place(from), place(to));
                    if a > b {
                        (a, b) = (b, a);
                    }
                    let (a, b) = (a.clamp(0, len), (b + 1).clamp(0, len));
                    *value = value[a as usize..b as usize].to_vec();
                });
            }
            "length" => {
                let name = self.word();
                let value = self.rest();
                self.set_register(&name, value.len() as i64);
            }
            "di" | "da" | "box" | "boxa" => {
                let key = self.word();
                if key.is_empty() {
                    self.end_diversion();
                    return;
                }
                let items = if name.ends_with('a') {
                    self.object(&key).map_or(vec![], |v| v.to_vec())
                } else {
                    vec![]
                };
                let outside = name
                    .starts_with("box")
                    .then(|| std::mem::take(&mut self.env.partial));
                self.diversions.push(Diversion {
                    name: key,
                    items,
                    position: 0,
                    width: 0,
                    trap: None,
                    outside,
                    mark: 0,
                });
            }
            "dt" => {
                let at = self.optional('v', 0);
                let name = self.word();
                if let Some(d) = self.diversions.last_mut() {
                    d.trap = at.filter(|_| !name.is_empty()).map(|at| (at, name));
                }
            }
            "wh" => {
                if let Some(at) = self.optional_plain_scaled('v') {
                    let name = self.word();
                    self.top.traps.retain(|(place, _)| *place != at);
                    if !name.is_empty() {
                        self.top.traps.push((at, name));
                    }
                }
            }
            "ch" => {
                let name = self.word();
                let at = self.optional_plain_scaled('v');
                match (at, self.top.traps.iter().position(|(_, n)| *n == name)) {
                    (Some(at), Some(i)) => self.top.traps[i].0 = at,
                    (None, Some(i)) => {
                        self.top.traps.remove(i);
                    }
                    _ => (),
                }
            }
            "it" | "itc" => {
                let n = self.optional('u', 0);
                let macro_name = self.word();
                self.env.input_trap = n
                    .filter(|n| *n > 0 && !macro_name.is_empty())
                    .map(|n| (n, macro_name, name == "itc"));
            }
            "em" => self.end_macro = self.optional_name(),
            "blm" => self.blank_macro = self.optional_name(),
            "lsm" => self.space_macro = self.optional_name(),
            "ev" => {
                let name = self.word();
                let next = if name.is_empty() {
                    match self.env_stack.pop() {
                        Some(name) => name,
                        None => return,
                    }
                } else {
                    self.env_stack.push(self.env_name.clone());
                    name
                };
                let env = self.envs.remove(&next).unwrap_or_else(Env::new);
                let old = std::mem::replace(&mut self.env, env);
                let old_name = std::mem::replace(&mut self.env_name, next);
                self.envs.insert(old_name, old);
            }
            "evc" => {
                let name = self.word();
                if let Some(env) = self.envs.get(&name) {
                    let partial = std::mem::take(&mut self.env.partial);
                    self.env = env.clone();
                    self.env.partial = partial;
                }
            }
            "tl" => self.title_line(),
            "pc" => self.page_char = self.character_argument(),
            "if" | "ie" => {
                self.skip_spaces();
                let value = self.condition();
                if name == "ie" {
                    self.conditions.push(value);
                }
                self.choose(value);
            }
            "el" => {
                let value = self.conditions.pop() == Some(false);
                self.choose(value);
            }
            "while" => {
                if !self.ended() {
                    let mut items = vec![Item::Loop];
                    items.append(&mut self.block());
                    self.tok = Tok::Newline;
                    self.push(items.into(), Kind::Loop, "", None);
                }
            }
            "break" | "continue" => {
                self.skip_line();
                self.leave_loop(name == "break");
            }
            "return" => {
                self.skip_line();
                while self.frames.len() > self.floor {
                    if self.frames.pop().is_some_and(|f| f.kind == Kind::Macro) {
                        break;
                    }
                }
            }
            "shift" => {
                let n = self.count().max(0) as usize;
                self.skip_line();
                if let Some(args) = self.frames.iter_mut().rev().find_map(|f| f.args.as_mut()) {
                    args.drain(..n.min(args.len()));
                }
            }
            "nop" => self.resume(),
            "do" => {
                self.skip_spaces();
                self.dispatch();
            }
            "so" | "mso" | "soquiet" | "msoquiet" => {
                let file = self.rest_text();
                self.include(&file, name);
            }
            "cf" | "trf" => {
                let file = self.rest_text();
                self.brk();
                match std::fs::read(&file) {
                    Ok(data) => {
                        for line in String::from_utf8_lossy(&data).lines() {
                            let nodes = line.chars().filter_map(|c| self.character(c)).collect();
                            self.output(nodes);
                        }
                    }
                    Err(e) => self.cannot_open(&file, &e),
                }
            }
            "nx" | "ex" => {
                self.frames.clear();
                self.fault = Some(Fault::Finished);
            }
            "lf" => {
                let line = self.optional('u', 0);
                let name = self.word();
                self.skip_line();
                if let Some(line) = line {
                    self.renumber(line.max(0) as usize, name);
                }
            }
            "tm" | "tm1" | "tmc" => {
                let message = self.rest_text();
                let end = if name == "tmc" { "" } else { "\n" };
                let _ = write!(self.err, "{message}{end}");
            }
            "ab" => {
                let message = self.rest_text();
                if !message.is_empty() {
                    let _ = writeln!(self.err, "{message}");
                }
                self.fault = Some(Fault::Failed);
            }
            // These run commands or write files.
            _ => {
                self.say(&format!(
                    "error: '{name}' request is not allowed in safer mode"
                ));
            }
        }
    }

    fn optional_plain(&mut self) -> Option<i64> {
        self.optional_plain_scaled('u')
    }

    /// An optional number whose sign is its own.
    fn optional_plain_scaled(&mut self, scale: char) -> Option<i64> {
        self.skip_spaces();
        if self.ended() {
            None
        } else {
            self.number(scale)
        }
    }

    fn optional_name(&mut self) -> Option<String> {
        Some(self.word()).filter(|n| !n.is_empty())
    }

    fn character_argument(&mut self) -> Option<char> {
        self.skip_spaces();
        match self.tok {
            Tok::Char(c) | Tok::Quoted(c) => Some(c),
            _ => None,
        }
    }

    /// The character at `self.tok` as it would print.
    fn glyph_argument(&mut self) -> Option<Node> {
        self.skip_spaces();
        let node = match &self.tok {
            &Tok::Char(c) | &Tok::Quoted(c) => self.character(c),
            Tok::Special(name) => {
                let name = name.clone();
                self.special(&name)
            }
            _ => None,
        };
        if !self.ended() {
            self.next();
        }
        node
    }

    fn set_tabs(&mut self) {
        let (mut stops, mut repeat) = (Vec::new(), Vec::new());
        let mut repeating = false;
        let mut last = 0;
        loop {
            self.skip_spaces();
            if self.ended() {
                break;
            }
            if self.tok == Tok::Char('T') {
                repeating = true;
                last = 0;
                self.next();
                continue;
            }
            let Some(at) = self.number_from('m', Some(last)) else {
                break;
            };
            last = quantum(at, HORIZONTAL);
            let kind = match self.tok {
                Tok::Char(c @ ('L' | 'R' | 'C')) => {
                    self.next();
                    c
                }
                _ => 'L',
            };
            if repeating { &mut repeat } else { &mut stops }.push((last, kind));
        }
        self.env.tabs.stops = stops;
        self.env.tabs.repeat = repeat;
    }

    fn translate(&mut self) {
        self.skip_spaces();
        while !self.ended() {
            let from = std::mem::replace(&mut self.tok, Tok::Dummy);
            self.next();
            let to = if self.ended() {
                Tok::Space
            } else {
                let to = self.tok.clone();
                self.next();
                to
            };
            let key = match from {
                Tok::Char(c) | Tok::Quoted(c) => c.to_string(),
                Tok::Special(name) => format!("\\{name}"),
                _ => continue,
            };
            let same = matches!(&to, Tok::Char(c) if c.to_string() == key);
            if same {
                self.translations.remove(&key);
            } else {
                self.translations.insert(key, to);
            }
        }
    }

    /// Append to a string or macro.
    fn extend(&mut self, name: &str, mut value: Vec<Item>) {
        let mut whole = self.object(name).map_or(vec![], |v| v.to_vec());
        whole.append(&mut value);
        self.define(name, whole);
    }

    fn edit(&mut self, name: &str, change: impl FnOnce(&mut Vec<Item>)) {
        if let Some(value) = self.object(name) {
            let mut value = value.to_vec();
            change(&mut value);
            self.define(name, value);
        }
    }

    /// Read lines up to `..`, or to a call of `end`.
    fn definition(&mut self, end: &str, copy: bool) -> Vec<Item> {
        let mut body = Vec::new();
        let mut start = 0;
        let end = if end.is_empty() { "." } else { end };
        loop {
            let item = if copy {
                self.copy().map(|(item, _)| item)
            } else {
                self.raw()
            };
            let Some(item) = item else {
                body.truncate(start);
                break;
            };
            let newline = item == Item::Char('\n');
            body.push(item);
            if newline {
                let line = plain(&body[start..]);
                let mut words = line
                    .strip_prefix('.')
                    .unwrap_or_default()
                    .split_whitespace();
                if words.next() == Some(end) {
                    body.truncate(start);
                    break;
                }
                start = body.len();
            }
        }
        self.tok = Tok::Newline;
        body
    }

    fn call_end(&mut self, end: &str) {
        if !end.is_empty() && self.names.contains_key(end) {
            self.push_text(text(&format!("{}{end}\n", self.env.control)));
        }
    }

    fn title_line(&mut self) {
        self.skip_spaces();
        if self.ended() {
            return;
        }
        let (open, level) = (self.tok.clone(), self.level);
        self.in_title = true;
        let mut parts = Vec::new();
        for _ in 0..3 {
            parts.push(if self.ended() && !parts.is_empty() {
                vec![]
            } else {
                self.nodes_until(&open, level)
            });
        }
        self.in_title = false;
        self.skip_line();
        let [left, center, right] = <[Vec<Node>; 3]>::try_from(parts).unwrap();
        self.title(left, center, right);
    }

    /// Evaluate a condition that starts at `self.tok`.
    fn condition(&mut self) -> bool {
        let mut negated = false;
        while self.tok == Tok::Char('!') {
            negated = !negated;
            self.next();
        }
        let value = match self.tok {
            Tok::Char(c @ ('o' | 'e' | 'n' | 't' | 'v')) => {
                self.next();
                match c {
                    'o' => self.page_number % 2 != 0,
                    'e' => self.page_number % 2 == 0,
                    'n' => true,
                    _ => false,
                }
            }
            Tok::Char(c @ ('r' | 'd' | 'F' | 'S' | 'm')) => {
                self.next();
                let name = self.word();
                match c {
                    'r' => self.has_register(&name),
                    'd' => self.names.contains_key(&name),
                    'F' => ["R", "B", "I", "BI", "CW"].contains(&name.as_str()),
                    _ => false,
                }
            }
            Tok::Char('c') => {
                self.next();
                self.skip_spaces();
                let known = match &self.tok {
                    Tok::Char(_) | Tok::Quoted(_) => true,
                    Tok::Special(name) => {
                        self.characters.contains_key(name) || self.lookup(name).is_some()
                    }
                    _ => false,
                };
                if !self.ended() {
                    self.next();
                }
                known
            }
            Tok::Newline | Tok::Eof => false,
            Tok::Char('0'..='9' | '.' | '(' | '-' | '+' | '|') => {
                self.number('u').is_some_and(|n| n > 0)
            }
            _ => {
                let (open, level) = (self.tok.clone(), self.level);
                let first = self.nodes_until(&open, level);
                if self.ended() {
                    false
                } else {
                    let second = self.nodes_until(&open, level);
                    if !self.ended() {
                        self.next();
                    }
                    first == second
                }
            }
        };
        value != negated
    }

    /// Go on with the rest of a conditional's line, or skip it.
    fn choose(&mut self, value: bool) {
        self.skip_spaces();
        if value {
            self.resume();
        } else if !self.ended() {
            self.skip_block(self.tok == Tok::Left);
            self.tok = Tok::Newline;
        }
    }

    /// Process the rest of the line as if it started there.
    fn resume(&mut self) {
        self.skip_spaces();
        if self.tok == Tok::Left {
            self.opened();
            self.tok = Tok::Newline;
        } else {
            self.hold = true;
        }
    }

    fn skip_block(&mut self, open: bool) {
        let mut depth = i32::from(open);
        while let Some(item) = self.raw() {
            let Item::Char(c) = item else {
                continue;
            };
            if Some(c) == self.escape {
                match self.raw() {
                    Some(Item::Char('{')) => depth += 1,
                    Some(Item::Char('}')) => depth -= 1,
                    _ => (),
                }
            } else if c == '\n' && depth <= 0 {
                break;
            }
        }
    }

    fn test_loop(&mut self) {
        self.next();
        self.skip_spaces();
        if self.condition() {
            self.choose(true);
        } else {
            self.leave_loop(true);
        }
    }

    fn leave_loop(&mut self, all: bool) {
        while self.frames.len() > self.floor {
            if self.frames.last().is_some_and(|f| f.kind == Kind::Loop) {
                if all {
                    self.frames.pop();
                } else {
                    self.frames.last_mut().unwrap().rewind();
                }
                break;
            }
            self.frames.pop();
        }
        self.tok = Tok::Newline;
    }

    fn include(&mut self, file: &str, request: &str) {
        // Pages ask for these, whose work is done here or is not needed.
        const BUILT_IN: [&str; 5] = [
            "an.tmac",
            "man.tmac",
            "an-ext.tmac",
            "pic.tmac",
            "tty-char.tmac",
        ];
        if request.starts_with('m') && BUILT_IN.contains(&file) {
            return;
        }
        match std::fs::read(file) {
            Ok(data) => self.push_file(&String::from_utf8_lossy(&data), file),
            Err(e) if request == "so" => self.cannot_open(file, &e),
            Err(e) if request == "mso" => {
                let reason = bu_diag::file_error(&e);
                self.say(&format!(
                    "warning: can't open macro file '{file}': {reason}"
                ));
            }
            Err(_) => (),
        }
    }

    fn cannot_open(&mut self, file: &str, error: &std::io::Error) {
        let reason = bu_diag::file_error(error);
        self.say(&format!("error: can't open '{file}': {reason}"));
    }

    /// `\!`: text for the diversion that is not to be interpreted yet.
    pub(crate) fn transparent(&mut self, line: Vec<Item>) {
        if let Some(d) = self.diversions.last_mut() {
            d.items.extend(line);
            d.items.push(Item::Char('\n'));
        }
    }
}

/// The characters of stored text.
pub(crate) fn plain(items: &[Item]) -> String {
    items
        .iter()
        .map(|item| match item {
            Item::Char(c) => c.to_string(),
            Item::Node(node) => match &**node {
                Node::Glyph(g) => g.text.to_string(),
                _ => String::new(),
            },
            _ => String::new(),
        })
        .collect()
}
