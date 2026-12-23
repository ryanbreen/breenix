//! Reading input: a stack of files, macros, and strings, the escape sequences
//! of groff(7), and copy mode.
use super::{Env, Fault, Font, Node, Troff, HORIZONTAL};
use std::rc::Rc;

/// One element of stored text. A diversion holds finished pieces of lines
/// between its characters.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Item {
    Char(char),
    Node(Rc<Node>),
    /// Vertical space inside a diversion.
    Vertical(i64),
    /// The start of a `.while` loop's text.
    Loop,
}

pub(crate) type Text = Rc<[Item]>;

pub(crate) fn text(s: &str) -> Vec<Item> {
    s.chars().map(Item::Char).collect()
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Tok {
    Char(char),
    /// A character that is never a control character or delimiter.
    Quoted(char),
    Special(String),
    /// `\e`: the escape character itself.
    Escape,
    Space,
    Newline,
    Tab,
    Leader,
    /// `\ `, a space that neither breaks nor stretches.
    Fixed,
    /// `\~`, a space that stretches but does not break.
    Stretch,
    Dummy,
    Transparent,
    Hyphen,
    Break,
    Interrupt,
    Spread,
    Left,
    Right,
    Node(Rc<Node>),
    Vertical(i64),
    Loop,
    Eof,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    File,
    Text,
    Macro,
    Loop,
}

pub(crate) struct Frame {
    items: Text,
    pos: usize,
    pub kind: Kind,
    /// The name and arguments of a macro or string call.
    pub name: String,
    pub args: Option<Vec<Text>>,
    pub line: usize,
}

/// groff(1)'s fatal error for input that never ends its nesting.
const DEPTH: usize = 1000;

impl Frame {
    /// Read the text again from its start.
    pub fn rewind(&mut self) {
        self.pos = 0;
    }
}

impl Troff<'_> {
    pub(crate) fn push(&mut self, items: Text, kind: Kind, name: &str, args: Option<Vec<Text>>) {
        if self.frames.len() >= DEPTH {
            self.say("fatal error: input stack limit exceeded (probable infinite loop)");
            self.fault = Some(Fault::Failed);
            return;
        }
        self.frames.push(Frame {
            items,
            pos: 0,
            kind,
            name: name.to_owned(),
            args,
            line: 1,
        });
    }

    pub(crate) fn push_text(&mut self, items: Vec<Item>) {
        self.push(items.into(), Kind::Text, "", None);
    }

    /// The next element of the input, before any interpretation.
    pub(crate) fn raw(&mut self) -> Option<Item> {
        if self.fault.is_some() {
            return None;
        }
        while self.frames.len() > self.floor {
            let frame = self.frames.last_mut()?;
            if let Some(item) = frame.items.get(frame.pos) {
                frame.pos += 1;
                if frame.kind == Kind::File {
                    self.line = frame.line;
                    if *item == Item::Char('\n') {
                        frame.line += 1;
                    }
                }
                let item = item.clone();
                self.level = self.frames.len();
                return Some(item);
            }
            if frame.kind == Kind::Loop {
                frame.pos = 0;
            } else {
                self.frames.pop();
            }
        }
        None
    }

    /// The element `raw` would return, without taking it.
    fn peek(&self) -> Option<&Item> {
        self.frames[self.floor..]
            .iter()
            .rev()
            .find_map(|f| f.items.get(f.pos))
    }

    pub(crate) fn peek_is(&self, c: char) -> bool {
        self.peek() == Some(&Item::Char(c))
    }

    /// Skip a comment up to its newline.
    fn comment(&mut self) {
        while self.peek().is_some() && !self.peek_is('\n') {
            self.raw();
        }
    }

    /// The next element in copy mode: only the escapes that insert text, end
    /// a line, or stand for one character are interpreted. The second value
    /// is whether an escape character was left for later.
    pub(crate) fn copy(&mut self) -> Option<(Item, bool)> {
        loop {
            let item = self.raw()?;
            let (Item::Char(c), Some(escape)) = (&item, self.escape) else {
                return Some((item, false));
            };
            if *c != escape {
                return Some((item, false));
            }
            let level = self.level;
            let Some(&Item::Char(next)) = self.peek() else {
                return Some((item, true));
            };
            match next {
                '\n' => {
                    self.raw();
                }
                '"' => self.comment(),
                '#' => {
                    self.comment();
                    self.raw();
                }
                't' => {
                    self.raw();
                    return Some((Item::Char('\t'), false));
                }
                'a' => {
                    self.raw();
                    return Some((Item::Char('\u{1}'), false));
                }
                '.' => {
                    self.raw();
                    return Some((Item::Char('.'), false));
                }
                'n' | '*' | '$' | 'V' | 'g' => {
                    self.raw();
                    self.interpolate(next);
                }
                _ if next == escape => {
                    self.raw();
                    return Some((item, false));
                }
                _ => {
                    self.level = level;
                    return Some((item, true));
                }
            }
        }
    }

    /// The rest of the line in copy mode, without its newline.
    pub(crate) fn copy_line(&mut self) -> Vec<Item> {
        let mut out = Vec::new();
        while let Some((item, _)) = self.copy() {
            if item == Item::Char('\n') {
                break;
            }
            out.push(item);
        }
        out
    }

    /// A string request's value: one opening quote keeps leading spaces.
    pub(crate) fn copy_value(&mut self) -> Vec<Item> {
        while matches!(self.peek(), Some(Item::Char(' '))) {
            self.raw();
        }
        let mut line = self.copy_line();
        if line.first() == Some(&Item::Char('"')) {
            line.remove(0);
        }
        line
    }

    /// The arguments of a macro call, through the end of its line.
    pub(crate) fn arguments(&mut self) -> Vec<Text> {
        let mut args = Vec::new();
        let mut current: Vec<Item> = Vec::new();
        let (mut inside, mut quoted) = (false, false);
        let mut closed = false;
        while let Some((item, escape)) = self.copy() {
            let Item::Char(c) = item else {
                current.push(item);
                inside = true;
                continue;
            };
            if c == '\n' {
                break;
            }
            if closed {
                // A doubled quote inside quotes stands for one.
                closed = false;
                if c == '"' {
                    current.push(Item::Char('"'));
                    quoted = true;
                    continue;
                }
                args.push(std::mem::take(&mut current).into());
                inside = false;
            }
            if escape {
                current.push(item);
                inside = true;
                if let Some(next) = self.raw() {
                    current.push(next);
                }
            } else if quoted {
                if c == '"' {
                    quoted = false;
                    closed = true;
                } else {
                    current.push(item);
                }
            } else if c == ' ' || (c == '\t' && !inside) {
                if inside {
                    args.push(std::mem::take(&mut current).into());
                    inside = false;
                }
            } else if c == '"' && !inside {
                quoted = true;
                inside = true;
            } else {
                current.push(item);
                inside = true;
            }
        }
        if inside {
            args.push(current.into());
        }
        args
    }

    /// A name after an escape: one character, `(` and two, or `[` and any
    /// number up to `]`.
    pub(crate) fn name(&mut self) -> String {
        match self.copy() {
            Some((Item::Char('('), _)) => {
                let mut name = String::new();
                for _ in 0..2 {
                    if let Some((Item::Char(c), _)) = self.copy() {
                        name.push(c);
                    }
                }
                name
            }
            Some((Item::Char('['), _)) => {
                let mut name = String::new();
                let mut depth = 0;
                while let Some((item, _)) = self.copy() {
                    match item {
                        Item::Char('\n') => break,
                        Item::Char(']') if depth == 0 => break,
                        Item::Char(c) => {
                            depth += i32::from(c == '[') - i32::from(c == ']');
                            name.push(c);
                        }
                        _ => (),
                    }
                }
                name
            }
            Some((Item::Char(c), _)) => c.to_string(),
            _ => String::new(),
        }
    }

    /// The macro or string call whose arguments `\$` means.
    pub(crate) fn call(&self) -> Option<&Frame> {
        self.frames.iter().rev().find(|f| f.args.is_some())
    }

    /// Insert the value of `\n`, `\*`, `\$`, `\V`, or `\g`.
    fn interpolate(&mut self, code: char) {
        match code {
            'n' => {
                let sign = match self.peek() {
                    Some(&Item::Char(c @ ('+' | '-'))) => {
                        self.raw();
                        Some(c)
                    }
                    _ => None,
                };
                let name = self.name();
                if let Some(sign) = sign {
                    self.step(&name, sign);
                }
                let value = self.register_text(&name);
                self.push_text(text(&value));
            }
            'g' => {
                let name = self.name();
                let format = self.format_of(&name);
                self.push_text(text(&format));
            }
            'V' => {
                let name = self.name();
                let value = std::env::var(name).unwrap_or_default();
                self.push_text(text(&value));
            }
            '*' => {
                let whole = self.name();
                let mut words = whole.split(' ');
                let name = words.next().unwrap_or_default();
                let args: Vec<Text> = words
                    .filter(|w| !w.is_empty())
                    .map(|w| text(w).into())
                    .collect();
                if let Some(value) = self.object(name) {
                    let args = (!args.is_empty()).then_some(args);
                    self.push(value, Kind::Text, name, args);
                }
            }
            _ => {
                let name = self.name();
                let Some(call) = self.call() else {
                    return;
                };
                let args = call.args.as_deref().unwrap_or_default();
                let value: Vec<Item> = match name.as_str() {
                    "0" => text(&call.name),
                    "*" => args.join(&Item::Char(' ')),
                    "@" | "^" => {
                        let mut out = Vec::new();
                        for (i, arg) in args.iter().enumerate() {
                            if i > 0 {
                                out.push(Item::Char(' '));
                            }
                            out.push(Item::Char('"'));
                            out.extend(arg.iter().cloned());
                            out.push(Item::Char('"'));
                        }
                        out
                    }
                    number => number
                        .parse::<usize>()
                        .ok()
                        .and_then(|n| args.get(n.checked_sub(1)?))
                        .map(|arg| arg.to_vec())
                        .unwrap_or_default(),
                };
                self.push_text(value);
            }
        }
    }

    /// Read the next token into `self.tok`.
    pub(crate) fn next(&mut self) {
        if !std::mem::take(&mut self.hold) {
            self.tok = self.token();
        }
    }

    fn token(&mut self) -> Tok {
        loop {
            let Some(item) = self.raw() else {
                return Tok::Eof;
            };
            let c = match item {
                Item::Char(c) => c,
                Item::Node(node) => return Tok::Node(node),
                Item::Vertical(n) => return Tok::Vertical(n),
                Item::Loop => return Tok::Loop,
            };
            if Some(c) == self.escape {
                match self.escaped() {
                    Some(tok) => return tok,
                    None => continue,
                }
            }
            return match c {
                ' ' => Tok::Space,
                '\n' => Tok::Newline,
                '\t' => Tok::Tab,
                '\u{1}' => Tok::Leader,
                c => Tok::Char(c),
            };
        }
    }

    /// The token an escape sequence makes, if it makes one.
    fn escaped(&mut self) -> Option<Tok> {
        let Some(item) = self.raw() else {
            return Some(Tok::Eof);
        };
        let Item::Char(c) = item else {
            return None;
        };
        if Some(c) == self.escape {
            return Some(Tok::Escape);
        }
        Some(match c {
            '\n' => return None,
            '"' => {
                self.comment();
                return None;
            }
            '#' => {
                self.comment();
                self.raw();
                return None;
            }
            'n' | '*' | '$' | 'V' | 'g' => {
                self.interpolate(c);
                return None;
            }
            'e' | 'E' => Tok::Escape,
            '&' => Tok::Dummy,
            ')' => Tok::Transparent,
            '%' => Tok::Hyphen,
            ':' => Tok::Break,
            'c' => Tok::Interrupt,
            'p' => Tok::Spread,
            '{' => Tok::Left,
            '}' => Tok::Right,
            ' ' => Tok::Fixed,
            '~' => Tok::Stretch,
            '0' => Tok::Node(Rc::new(Node::Motion(HORIZONTAL))),
            // Too thin to see, but unlike the corrections a separate thing.
            '|' | '^' => Tok::Node(Rc::new(Node::Motion(0))),
            '/' | ',' => return None,
            '.' => Tok::Quoted('.'),
            '\'' => Tok::Special("aa".into()),
            '`' => Tok::Special("ga".into()),
            '-' => Tok::Special("-".into()),
            '_' => Tok::Special("ul".into()),
            // These are a tab and a leader in copy mode only.
            't' | 'a' => return None,
            '(' => {
                let mut name = String::new();
                for _ in 0..2 {
                    if let Some((Item::Char(c), _)) = self.copy() {
                        name.push(c);
                    }
                }
                Tok::Special(name)
            }
            '[' => {
                let mut name = String::new();
                while let Some((Item::Char(c), _)) = self.copy() {
                    if c == ']' || c == '\n' {
                        break;
                    }
                    name.push(c);
                }
                Tok::Special(name)
            }
            'C' => Tok::Special(self.delimited_text()),
            'N' => {
                let code = self.delimited_text().trim().parse().ok();
                match code.and_then(char::from_u32) {
                    Some(c) => Tok::Quoted(c),
                    None => return None,
                }
            }
            'f' => {
                let name = self.name();
                self.select_font(&name);
                return None;
            }
            'F' => {
                self.name();
                return None;
            }
            's' => {
                self.size_escape();
                return None;
            }
            'm' | 'M' => {
                let name = self.name();
                self.select_color(&name, c == 'M');
                return None;
            }
            'H' | 'S' => {
                self.delimited_text();
                return None;
            }
            'k' => {
                let name = self.name();
                let at = self.position();
                self.set_register(&name, at);
                return None;
            }
            'R' => {
                self.register_escape();
                return None;
            }
            'h' => {
                self.origin = self.position();
                let n = self.delimited_number('m')?;
                Tok::Node(Rc::new(Node::Motion(super::quantum(n, HORIZONTAL))))
            }
            'v' => {
                let n = self.delimited_number('v')?;
                Tok::Node(Rc::new(Node::Raise(-n)))
            }
            'u' => Tok::Node(Rc::new(Node::Raise(super::VERTICAL / 2))),
            'd' => Tok::Node(Rc::new(Node::Raise(-super::VERTICAL / 2))),
            'r' => Tok::Node(Rc::new(Node::Raise(super::VERTICAL))),
            'x' => {
                let n = self.delimited_number('v')?;
                Tok::Node(Rc::new(Node::Extra(n)))
            }
            'w' => {
                let nodes = self.delimited_nodes();
                let width: i64 = nodes.iter().map(Node::width).sum();
                self.push_text(text(&width.to_string()));
                return None;
            }
            'A' => {
                let name = self.delimited_text();
                let valid = !name.is_empty() && !name.contains([' ', '\t']);
                self.push_text(text(if valid { "1" } else { "0" }));
                return None;
            }
            'B' => {
                let text_ = self.delimited_text();
                let valid = self.measure(&text_, 'u').is_some();
                self.push_text(text(if valid { "1" } else { "0" }));
                return None;
            }
            'o' => {
                let nodes = self.delimited_nodes();
                Tok::Node(Rc::new(Node::over(nodes)))
            }
            'b' => {
                let nodes = self.delimited_nodes();
                Tok::Node(Rc::new(Node::Pile(nodes)))
            }
            'z' => {
                let saved = std::mem::take(&mut self.env.partial);
                self.next();
                if self.tok == Tok::Newline {
                    self.env.partial = saved;
                    return Some(Tok::Newline);
                }
                self.add();
                let nodes = std::mem::replace(&mut self.env.partial, saved).nodes;
                Tok::Node(Rc::new(Node::Zero(nodes)))
            }
            'Z' => {
                let nodes = self.delimited_nodes();
                Tok::Node(Rc::new(Node::Zero(nodes)))
            }
            'l' | 'L' => Tok::Node(Rc::new(self.rule(c == 'L')?)),
            'D' => Tok::Node(Rc::new(self.drawing()?)),
            'X' => {
                let command = self.delimited_text();
                return self.device_command(&command).map(|n| Tok::Node(Rc::new(n)));
            }
            'O' | 'Y' => {
                self.name();
                return None;
            }
            '!' => {
                let line = self.copy_line();
                self.transparent(line);
                return None;
            }
            c => Tok::Char(c),
        })
    }

    /// A delimited argument's characters, with nested escapes that insert
    /// text already replaced.
    pub(crate) fn delimited_text(&mut self) -> String {
        let Some((Item::Char(open), _)) = self.copy() else {
            return String::new();
        };
        let level = self.level;
        let mut out = String::new();
        while let Some((item, _)) = self.copy() {
            match item {
                Item::Char('\n') => {
                    self.push_text(text("\n"));
                    break;
                }
                Item::Char(c) if c == open && self.level == level => break,
                Item::Char(c) => out.push(c),
                _ => (),
            }
        }
        out
    }

    /// A delimited argument formatted on its own, as `\w` measures it. Font
    /// changes inside do not last.
    pub(crate) fn delimited_nodes(&mut self) -> Vec<Node> {
        self.next();
        if matches!(self.tok, Tok::Newline | Tok::Eof) {
            return vec![];
        }
        let (open, level) = (self.tok.clone(), self.level);
        let nodes = self.nodes_until(&open, level);
        if self.tok == Tok::Newline {
            self.push_text(text("\n"));
        }
        nodes
    }

    /// Format tokens up to `close`, which `self.tok` then holds, unless the
    /// line ends first.
    pub(crate) fn nodes_until(&mut self, close: &Tok, level: usize) -> Vec<Node> {
        let saved = std::mem::take(&mut self.env.partial);
        let fonts = (self.env.font, self.env.previous_font);
        loop {
            self.next();
            match self.tok {
                Tok::Newline | Tok::Eof => break,
                _ if self.tok == *close && self.level == level => break,
                _ => self.add(),
            }
        }
        self.flush_spaces();
        (self.env.font, self.env.previous_font) = fonts;
        std::mem::replace(&mut self.env.partial, saved).nodes
    }

    /// Format stored text on its own.
    pub(crate) fn nodes_of(&mut self, items: &[Item]) -> Vec<Node> {
        let mut items = items.to_vec();
        // A newline cannot occur in the text, so it ends it.
        items.push(Item::Char('\n'));
        self.push_text(items);
        let saved = std::mem::take(&mut self.env.partial);
        let fonts = (self.env.font, self.env.previous_font);
        let tok = self.tok.clone();
        loop {
            self.next();
            if matches!(self.tok, Tok::Newline | Tok::Eof) {
                break;
            }
            self.add();
        }
        self.flush_spaces();
        self.tok = tok;
        (self.env.font, self.env.previous_font) = fonts;
        std::mem::replace(&mut self.env.partial, saved).nodes
    }

    /// Read the rest of a line, and any `\{` block it opens, unprocessed.
    pub(crate) fn block(&mut self) -> Vec<Item> {
        let mut out = Vec::new();
        let mut depth = 0;
        while let Some(item) = self.raw() {
            let c = match &item {
                Item::Char(c) => *c,
                _ => ' ',
            };
            out.push(item);
            if Some(c) == self.escape {
                let Some(next) = self.raw() else {
                    break;
                };
                depth += match next {
                    Item::Char('{') => 1,
                    Item::Char('}') => -1,
                    _ => 0,
                };
                out.push(next);
            } else if c == '\n' && depth <= 0 {
                break;
            }
        }
        out
    }

    /// `\s` with its many forms. A terminal has one size, so only the
    /// argument matters, and only to be skipped.
    fn size_escape(&mut self) {
        let mut next = self.copy();
        if let Some((Item::Char('+' | '-'), _)) = next {
            next = self.copy();
        }
        match next {
            Some((Item::Char('('), _)) => {
                for _ in 0..2 {
                    self.copy();
                }
            }
            Some((Item::Char(open @ ('[' | '\'')), _)) => {
                let close = if open == '[' { ']' } else { open };
                while let Some((Item::Char(c), _)) = self.copy() {
                    if c == close || c == '\n' {
                        break;
                    }
                }
            }
            _ => (),
        }
    }

    fn register_escape(&mut self) {
        let argument = self.delimited_text();
        let Some((name, value)) = argument.trim_start().split_once(' ') else {
            return;
        };
        let old = self.number_of(name);
        if let Some(value) = self.measure_from(value.trim(), 'u', Some(old)) {
            self.set_register(name, value);
        }
    }

    /// Where the next glyph goes, from the start of the input line.
    pub(crate) fn position(&self) -> i64 {
        let Env { partial, .. } = &self.env;
        partial.width + partial.pending as i64 * self.env.space - partial.start
    }

    /// `\l` and `\L`: a line drawn with a repeated character.
    fn rule(&mut self, vertical: bool) -> Option<Node> {
        self.next();
        let (open, level) = (self.tok.clone(), self.level);
        self.next();
        self.origin = self.position();
        let length = self.number(if vertical { 'v' } else { 'm' })?;
        let saved = std::mem::take(&mut self.env.partial);
        while !(self.tok == open && self.level == level) {
            if matches!(self.tok, Tok::Newline | Tok::Eof) {
                self.push_text(text("\n"));
                break;
            }
            self.add();
            self.next();
        }
        let mut glyphs = std::mem::replace(&mut self.env.partial, saved).nodes;
        glyphs.retain(|n| n.width() > 0);
        if glyphs.is_empty() {
            glyphs.push(self.special(if vertical { "br" } else { "ru" })?);
        }
        let glyph = glyphs.swap_remove(0);
        Some(if vertical {
            let count = length.abs() / super::VERTICAL;
            let wide = glyph.width();
            let mut parts = Vec::new();
            let down = if length < 0 { 1 } else { -1 };
            for _ in 0..count {
                if length > 0 {
                    parts.push(Node::Raise(down * super::VERTICAL));
                }
                parts.push(Node::Zero(vec![glyph.clone()]));
                if length < 0 {
                    parts.push(Node::Raise(down * super::VERTICAL));
                }
            }
            parts.push(Node::Motion(wide));
            Node::Group(parts)
        } else {
            let count = (length.abs() / glyph.width().max(1)) as usize;
            let line = std::iter::repeat_n(glyph, count);
            if length < 0 {
                Node::Group(std::iter::once(Node::Motion(length)).chain(line).collect())
            } else {
                Node::Group(line.collect())
            }
        })
    }

    /// `\D`: horizontal and vertical lines are all a terminal can draw.
    fn drawing(&mut self) -> Option<Node> {
        let command = self.delimited_text();
        let mut words = command.split_whitespace();
        if words.next()? != "l" {
            return None;
        }
        let across = self.measure(words.next()?, 'm')?;
        let down = self.measure(words.next().unwrap_or("0"), 'v')?;
        let (name, count) = match (across, down) {
            (x, 0) if x > 0 => ("ru", x / HORIZONTAL),
            (0, y) if y > 0 => ("br", y / super::VERTICAL),
            _ => return None,
        };
        let glyph = match (name, self.special("br")?) {
            ("br", glyph) => glyph,
            (_, Node::Glyph(mut glyph)) => {
                glyph.text = if self.settings.device == super::Device::Utf8 {
                    "─".into()
                } else {
                    "-".into()
                };
                Node::Glyph(glyph)
            }
            _ => return None,
        };
        let mut parts = Vec::new();
        for _ in 0..count {
            if name == "br" {
                parts.push(Node::Raise(-super::VERTICAL));
                parts.push(Node::Zero(vec![glyph.clone()]));
            } else {
                parts.push(glyph.clone());
            }
        }
        Some(Node::Group(parts))
    }

    /// `\X'tty: link URL'` starts a hyperlink and `\X'tty: link'` ends it.
    fn device_command(&mut self, command: &str) -> Option<Node> {
        let link = command.strip_prefix("tty: link")?;
        (!self.settings.overstrike).then(|| Node::Link(link.trim().to_owned()))
    }

    pub(crate) fn select_font(&mut self, name: &str) {
        let font = match name {
            "" | "P" => self.env.previous_font,
            "R" | "1" | "CW" | "CR" | "TR" | "HR" => Font::ROMAN,
            // A heading is bold throughout.
            "I" | "2" if self.in_heading() => Font::BOTH,
            "I" | "2" | "CI" | "TI" | "HI" => Font::ITALIC,
            "B" | "3" | "CB" | "TB" | "HB" => Font::BOLD,
            "BI" | "4" | "CBI" | "TBI" | "HBI" => Font::BOTH,
            _ => {
                self.say(&format!("warning: cannot select font '{name}'"));
                return;
            }
        };
        self.env.previous_font = std::mem::replace(&mut self.env.font, font);
    }

    pub(crate) fn select_color(&mut self, name: &str, fill: bool) {
        const COLORS: [&str; 8] = [
            "black", "red", "green", "yellow", "blue", "magenta", "cyan", "white",
        ];
        let color = COLORS.iter().position(|&c| c == name).map(|c| c as u8);
        let (now, before) = if fill {
            (&mut self.env.fill_color, &mut self.env.previous_fill_color)
        } else {
            (&mut self.env.color, &mut self.env.previous_color)
        };
        let next = match name {
            "" => *before,
            _ => color,
        };
        *before = std::mem::replace(now, next);
    }
}
