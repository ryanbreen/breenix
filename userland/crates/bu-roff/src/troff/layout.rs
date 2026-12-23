//! Collecting words into lines: filling, hyphenation, and adjustment
//! (groff(7), "Filling" and "Hyphenation").
use super::{input::Item, input::Tok, Font, Troff, HORIZONTAL, INCH, VERTICAL};
use crate::hyphen;
use std::{fmt, rc::Rc};

/// How a character looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Style {
    pub font: Font,
    pub color: Option<u8>,
    pub fill: Option<u8>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Glyph {
    /// The characters to print. One after a backspace shares its column.
    pub text: Rc<str>,
    pub width: i64,
    pub style: Style,
    /// The character for hyphenation and sentence ends.
    pub code: char,
}

/// A piece of a line.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Node {
    Glyph(Glyph),
    /// A space between words. `breaks` is false for `\~`.
    Space {
        width: i64,
        breaks: bool,
        /// Set where `.cu` underlines spaces too.
        style: Option<Style>,
    },
    Motion(i64),
    /// Up by this much, or down when negative.
    Raise(i64),
    Dummy,
    Transparent,
    /// `\:`, where a line may break.
    Break,
    /// `\%`, where a line may break with a hyphen.
    Hyphen,
    /// `\o`: characters centered on one another.
    Over(Vec<Node>, i64),
    /// `\b`: characters above one another.
    Pile(Vec<Node>),
    /// `\z` and `\Z`: printed without moving.
    Zero(Vec<Node>),
    Group(Vec<Node>),
    /// `\x`: extra space above (negative) or below the line.
    Extra(i64),
    /// A hyperlink's start, or its end when empty.
    Link(String),
}

impl Node {
    pub fn width(&self) -> i64 {
        match self {
            Self::Glyph(g) => g.width,
            Self::Space { width, .. } | Self::Motion(width) | Self::Over(_, width) => *width,
            Self::Pile(nodes) => nodes.iter().map(Self::width).max().unwrap_or(0),
            Self::Group(nodes) => nodes.iter().map(Self::width).sum(),
            _ => 0,
        }
    }

    pub fn over(nodes: Vec<Self>) -> Self {
        let width = nodes.iter().map(Self::width).max().unwrap_or(0);
        Self::Over(nodes, width)
    }
}

pub(crate) fn width(nodes: &[Node]) -> i64 {
    nodes.iter().map(Node::width).sum()
}

/// `n` rounded to a multiple of what the device can move by.
pub(crate) fn quantum(n: i64, unit: i64) -> i64 {
    (n.abs() + unit / 2 - 1) / unit * unit * n.signum()
}

/// A line under construction.
#[derive(Clone, Debug, Default)]
pub(crate) struct Partial {
    pub nodes: Vec<Node>,
    pub width: i64,
    /// Spaces read but not yet known to be inside the line.
    pub pending: usize,
    /// Where the current input line began, from which tabs count.
    pub start: i64,
    /// `\c` was read: the next input line continues this one.
    pub interrupted: bool,
    /// `\p` was read: the line is to be spread at the end of the word.
    pub spread: bool,
    /// A full line was just printed, so spaces before the next word go.
    pub fresh: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Tabs {
    pub stops: Vec<(i64, char)>,
    /// Stops that repeat after the last one.
    pub repeat: Vec<(i64, char)>,
}

impl Tabs {
    fn next(&self, from: i64) -> Option<(i64, char)> {
        if let Some(&stop) = self.stops.iter().find(|(at, _)| *at > from) {
            return Some(stop);
        }
        let mut base = self.stops.last().map_or(0, |s| s.0);
        let period = self.repeat.last().map_or(0, |s| s.0);
        if period <= 0 {
            return None;
        }
        base += (from - base).max(0) / period * period;
        self.repeat
            .iter()
            .map(|&(at, kind)| (base + at, kind))
            .find(|(at, _)| *at > from)
    }
}

impl fmt::Display for Tabs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut words: Vec<String> = Vec::new();
        for (i, list) in [&self.stops, &self.repeat].into_iter().enumerate() {
            if i == 1 && !list.is_empty() {
                words.push("T".into());
            }
            for (at, kind) in list {
                let kind = if *kind == 'L' {
                    String::new()
                } else {
                    kind.to_string()
                };
                words.push(format!("{at}u{kind}"));
            }
        }
        f.write_str(&words.join(" "))
    }
}

/// An environment: everything `.ev` switches (groff(7), "Environments").
#[derive(Clone, Debug)]
pub(crate) struct Env {
    pub partial: Partial,
    pub fill: bool,
    pub adjust: bool,
    /// `b`, `l`, `r`, or `c`.
    pub alignment: char,
    /// Lines left to center or to set at the right.
    pub center: i64,
    pub right: i64,
    pub length: i64,
    pub previous_length: i64,
    pub indent: i64,
    pub previous_indent: i64,
    /// The next output line's own indentation.
    pub temporary: Option<i64>,
    pub title_length: i64,
    pub previous_title_length: i64,
    pub spacing: i64,
    pub previous_spacing: i64,
    pub line_spacing: i64,
    pub previous_line_spacing: i64,
    pub font: Font,
    pub previous_font: Font,
    pub color: Option<u8>,
    pub previous_color: Option<u8>,
    pub fill_color: Option<u8>,
    pub previous_fill_color: Option<u8>,
    pub space: i64,
    pub sentence: i64,
    pub hyphenation: i64,
    /// The most lines in a row that may end in a hyphen, or -1.
    pub hyphen_limit: i64,
    pub hyphen_run: i64,
    pub hyphen_char: Option<char>,
    pub tabs: Tabs,
    pub tab_glyph: Option<Node>,
    pub leader_glyph: Option<Node>,
    pub control: char,
    pub control_no_break: char,
    /// Input lines left to underline, and whether spaces are too.
    pub underline: i64,
    pub continuous: bool,
    pub margin: Option<(Vec<Node>, i64)>,
    /// The next line number, and lines left without one.
    pub numbering: Option<i64>,
    pub unnumbered: i64,
    /// Input lines before a trap, its macro, and whether a line that `\c`
    /// continues counts as one.
    pub input_trap: Option<(i64, String, bool)>,
    /// Whether the next adjusted line is widened from its left end.
    pub from_left: bool,
    pub last_width: i64,
}

impl Env {
    pub fn new() -> Self {
        // groff's nroff has lines of 65 characters, and a tab stop at every
        // 0.8 inch.
        let length = 65 * HORIZONTAL;
        Self {
            partial: Partial::default(),
            fill: true,
            adjust: true,
            alignment: 'b',
            center: 0,
            right: 0,
            length,
            previous_length: length,
            indent: 0,
            previous_indent: 0,
            temporary: None,
            title_length: length,
            previous_title_length: length,
            spacing: VERTICAL,
            previous_spacing: VERTICAL,
            line_spacing: 1,
            previous_line_spacing: 1,
            font: Font::ROMAN,
            previous_font: Font::ROMAN,
            color: None,
            previous_color: None,
            fill_color: None,
            previous_fill_color: None,
            space: HORIZONTAL,
            sentence: HORIZONTAL,
            hyphenation: 4,
            hyphen_limit: -1,
            hyphen_run: 0,
            hyphen_char: None,
            tabs: Tabs {
                stops: vec![],
                repeat: vec![(INCH * 8 / 10, 'L')],
            },
            tab_glyph: None,
            leader_glyph: None,
            control: '.',
            control_no_break: '\'',
            underline: 0,
            continuous: false,
            margin: None,
            numbering: None,
            unnumbered: 0,
            input_trap: None,
            from_left: true,
            last_width: 0,
        }
    }

    pub fn style(&self) -> Style {
        let mut font = self.font;
        font.italic |= self.underline > 0;
        Style {
            font,
            color: self.color,
            fill: self.fill_color,
        }
    }

    /// The length left for text after this line's indentation.
    pub fn output_length(&self) -> i64 {
        self.length - self.temporary.unwrap_or(self.indent)
    }

    fn space_node(&self, width: i64, breaks: bool) -> Node {
        let style = (self.underline > 0 && self.continuous).then(|| self.style());
        Node::Space {
            width,
            breaks,
            style,
        }
    }
}

/// Where a line can end: after this many nodes, and whether to add a hyphen
/// or, for a word divided by the patterns, to divide a glyph list.
#[derive(Clone, Copy, Debug)]
struct Point {
    at: usize,
    hyphen: bool,
    width: i64,
}

fn letter(node: &Node) -> Option<char> {
    match node {
        Node::Glyph(g) if g.code.is_ascii_alphabetic() => Some(g.code.to_ascii_lowercase()),
        _ => None,
    }
}

impl Troff<'_> {
    pub(crate) fn append(&mut self, node: Node) {
        self.flush_spaces();
        self.env.partial.fresh = false;
        self.env.partial.width += node.width();
        self.env.partial.nodes.push(node);
    }

    /// Put the spaces read so far into the line: more text follows them.
    pub(crate) fn flush_spaces(&mut self) {
        let count = std::mem::take(&mut self.env.partial.pending);
        if count > 0 && !self.env.partial.fresh {
            let width = count as i64 * self.env.space;
            let node = self.env.space_node(width, true);
            self.env.partial.width += width;
            self.env.partial.nodes.push(node);
        }
    }

    /// Add `self.tok` to the line under construction.
    pub(crate) fn add(&mut self) {
        match self.tok.clone() {
            Tok::Char(c) => {
                if Some(c) == self.env.hyphen_char {
                    self.append(Node::Hyphen);
                } else {
                    self.add_char(c);
                }
            }
            Tok::Quoted(c) => self.add_char(c),
            Tok::Special(name) => {
                if let Some(value) = self.characters.get(&name).cloned() {
                    let nodes = self.nodes_of(&value);
                    self.append(Node::Group(nodes));
                } else if let Some(node) = self.special(&name) {
                    self.append(node);
                }
            }
            Tok::Escape => {
                if let Some(c) = self.escape {
                    self.add_char(c);
                }
            }
            Tok::Space => self.env.partial.pending += 1,
            Tok::Fixed => {
                let width = self.env.space;
                match self.env.space_node(width, false) {
                    node @ Node::Space { style: Some(_), .. } => self.append(node),
                    _ => self.append(Node::Motion(width)),
                }
            }
            Tok::Stretch => {
                let node = self.env.space_node(self.env.space, false);
                self.append(node);
            }
            Tok::Tab => self.tab(false),
            Tok::Leader => self.tab(true),
            Tok::Dummy => self.append(Node::Dummy),
            Tok::Transparent => self.append(Node::Transparent),
            Tok::Hyphen => self.append(Node::Hyphen),
            Tok::Break => self.append(Node::Break),
            Tok::Interrupt => self.env.partial.interrupted = true,
            Tok::Spread => self.env.partial.spread = true,
            Tok::Node(node) => self.append((*node).clone()),
            _ => (),
        }
    }

    fn add_char(&mut self, c: char) {
        if let Some(node) = self.character(c) {
            self.append(node);
        }
    }

    /// Move to the next tab stop, past or under the text up to the next tab
    /// or the end of the line for a right or centered stop.
    fn tab(&mut self, leader: bool) {
        self.flush_spaces();
        let from = self.position();
        let Some((stop, kind)) = self.env.tabs.next(from) else {
            return;
        };
        let mut distance = stop - from;
        let mut text = Vec::new();
        if kind != 'L' {
            // Read the text the stop aligns, and leave its end to be read.
            let saved = std::mem::take(&mut self.env.partial);
            loop {
                self.next();
                if matches!(self.tok, Tok::Tab | Tok::Leader | Tok::Newline | Tok::Eof) {
                    self.hold = true;
                    break;
                }
                self.add();
            }
            self.flush_spaces();
            text = std::mem::replace(&mut self.env.partial, saved).nodes;
            distance -= match kind {
                'R' => width(&text),
                _ => width(&text) / HORIZONTAL / 2 * HORIZONTAL,
            };
            distance = quantum(distance, HORIZONTAL);
        }
        let glyph = if leader {
            self.env.leader_glyph.clone()
        } else {
            self.env.tab_glyph.clone()
        };
        match glyph {
            Some(glyph) if glyph.width() > 0 && distance > 0 => {
                let count = distance / glyph.width();
                self.append(Node::Motion(distance - count * glyph.width()));
                let row = std::iter::repeat_n(glyph, count as usize).collect();
                self.append(Node::Group(row));
            }
            _ => self.append(Node::Motion(distance)),
        }
        for node in text {
            self.append(node);
        }
    }

    /// Whether the line so far ends a sentence.
    fn ends_sentence(&self) -> bool {
        for node in self.env.partial.nodes.iter().rev() {
            match node {
                Node::Transparent => (),
                Node::Glyph(g) => match self.flags.get(&g.code) {
                    Some(flags) if flags & 1 != 0 => return true,
                    Some(flags) if flags & 32 != 0 => (),
                    Some(_) => return false,
                    None if matches!(g.code, '.' | '?' | '!') => return true,
                    None if "\"')]*†‡”’".contains(g.code) => (),
                    None => return false,
                },
                _ => return false,
            }
        }
        false
    }

    /// End an input line that is text.
    pub(crate) fn end_input_line(&mut self) {
        if self.env.partial.spread {
            self.env.partial.spread = false;
            self.env.partial.pending = 0;
            self.break_line(true);
        }
        let interrupted = std::mem::take(&mut self.env.partial.interrupted);
        let centered = self.env.center > 0 || self.env.right > 0;
        if interrupted {
            self.flush_spaces();
        } else {
            self.env.partial.pending = 0;
            if centered || !self.env.fill {
                self.fill();
                self.break_line(false);
            } else if !self.env.partial.nodes.is_empty() {
                self.fill();
                let ended = self.ends_sentence();
                let spaced = matches!(
                    self.env.partial.nodes.last(),
                    None | Some(Node::Space { .. })
                );
                if !spaced {
                    let extra = if ended { self.env.sentence } else { 0 };
                    let width = self.env.space + extra;
                    self.env.partial.width += width;
                    self.env.partial.nodes.push(Node::Space {
                        width,
                        breaks: true,
                        style: None,
                    });
                }
            }
            self.env.center -= i64::from(self.env.center > 0);
            self.env.right -= i64::from(self.env.right > 0);
        }
        self.env.partial.start = self.env.partial.width;
        self.env.underline -= i64::from(self.env.underline > 0);
        if let Some((count, name, continues)) = self.env.input_trap.take() {
            if interrupted && continues {
                self.env.input_trap = Some((count, name, continues));
            } else if count > 1 {
                self.env.input_trap = Some((count - 1, name, continues));
            } else {
                self.spring(&name);
            }
        }
    }

    /// Output full lines for as long as the text is too long for one.
    pub(crate) fn fill(&mut self) {
        while self.env.fill {
            let limit = self.env.output_length();
            let trailing = match self.env.partial.nodes.last() {
                Some(Node::Space { width, .. }) => *width,
                _ => 0,
            };
            if self.env.partial.width - trailing <= limit {
                return;
            }
            let Some((point, fits)) = self.find_break(limit) else {
                // One word without a place to break it.
                return self.give_up();
            };
            if !fits {
                self.warn_line("cannot break line");
            }
            self.divide(point);
        }
    }

    /// Print a single word that is longer than the line.
    fn give_up(&mut self) {
        self.warn_line("cannot break line");
        let nodes = std::mem::take(&mut self.env.partial.nodes);
        self.env.partial.width = 0;
        self.env.partial.start = 0;
        self.env.partial.fresh = true;
        self.finish(nodes, true, false);
    }

    /// The last place where the line fits, or else the first one.
    fn find_break(&mut self, limit: i64) -> Option<(Point, bool)> {
        let nodes = std::mem::take(&mut self.env.partial.nodes);
        let mut best: Option<Point> = None;
        let mut first: Option<Point> = None;
        let (mut at, mut width_) = (0, 0);
        while at < nodes.len() {
            let end = nodes[at..]
                .iter()
                .position(|n| matches!(n, Node::Space { breaks: true, .. }))
                .map_or(nodes.len(), |i| at + i);
            let word = &nodes[at..end];
            let word_width = width(word);
            if width_ + word_width > limit {
                for mut point in self.inner_points(word) {
                    point.at += at;
                    point.width += width_;
                    if point.width + if point.hyphen { HORIZONTAL } else { 0 } <= limit {
                        best = Some(point);
                    } else if first.is_none() {
                        first = Some(point);
                    }
                }
            }
            width_ += word_width;
            if end < nodes.len() {
                let point = Point {
                    at: end,
                    hyphen: false,
                    width: width_,
                };
                if end > 0 && width_ <= limit {
                    best = Some(point);
                } else if first.is_none() && end > 0 {
                    first = Some(point);
                }
                width_ += nodes[end].width();
            }
            if width_ > limit && (best.is_some() || first.is_some()) {
                break;
            }
            at = end + 1;
        }
        self.env.partial.nodes = nodes;
        best.map(|p| (p, true)).or(first.map(|p| (p, false)))
    }

    /// The places to break inside a word.
    fn inner_points(&self, word: &[Node]) -> Vec<Point> {
        let mut points = Vec::new();
        let mut widths = Vec::with_capacity(word.len() + 1);
        let mut total = 0;
        for node in word {
            widths.push(total);
            total += node.width();
        }
        // A hyphenation character in a word replaces the patterns, and one
        // at its start turns them off.
        let marked = word.iter().any(|n| matches!(n, Node::Hyphen));
        for (i, node) in word.iter().enumerate() {
            let explicit = match node {
                Node::Hyphen
                    if widths[i] > 0 && i + 1 < word.len() && word[i - 1] != Node::Break =>
                {
                    Some(true)
                }
                Node::Break if widths[i] > 0 => Some(false),
                Node::Glyph(g) if matches!(g.code, '-' | '‐' | '—') => {
                    let before = word[..i].iter().rev().find_map(letter);
                    let previous = word[..i].iter().rev().find(|n| n.width() > 0);
                    let next = word[i + 1..].iter().find(|n| n.width() > 0);
                    let between = before.is_some()
                        && previous.and_then(letter).is_some()
                        && next.and_then(letter).is_some()
                        && !matches!(word.get(i + 1), Some(Node::Hyphen));
                    between.then_some(false)
                }
                _ => None,
            };
            if let Some(hyphen) = explicit {
                points.push(Point {
                    at: i + 1,
                    hyphen,
                    width: widths[i] + node.width(),
                });
            }
        }
        if !marked && self.may_hyphenate() {
            let mut run: Vec<(usize, char)> = Vec::new();
            for (i, node) in word.iter().map(Some).chain([None]).enumerate() {
                match node {
                    Some(node) if letter(node).is_some() => run.push((i, letter(node).unwrap())),
                    Some(Node::Dummy | Node::Transparent) => run.clear(),
                    Some(node) if node.width() == 0 => (),
                    _ => {
                        let letters: String = run.iter().map(|(_, c)| c).collect();
                        for position in self.divisions(&letters) {
                            let at = run[position].0;
                            points.push(Point {
                                at,
                                hyphen: true,
                                width: widths[at],
                            });
                        }
                        run.clear();
                    }
                }
            }
            points.sort_by_key(|p| p.at);
        }
        points
    }

    fn divisions(&self, word: &str) -> Vec<usize> {
        let mut found = match self.hyphen_words.get(word) {
            Some(positions) => positions.clone(),
            None => hyphen::divide(word),
        };
        // `.hy`: 8 keeps the first two characters together.
        if self.env.hyphenation & 8 != 0 {
            found.retain(|&p| p > 2);
        }
        found
    }

    fn may_hyphenate(&self) -> bool {
        let env = &self.env;
        env.hyphenation != 0
            && !(env.hyphen_limit >= 0 && env.hyphen_run >= env.hyphen_limit)
            // `.hy 2`: not in the last line before a trap or the page's end.
            && !(env.hyphenation & 2 != 0
                && self.diversions.is_empty()
                && self.to_trap() <= env.spacing * env.line_spacing)
    }

    /// End a line at `point` and keep the rest for the next one.
    fn divide(&mut self, point: Point) {
        let rest = self.env.partial.nodes.split_off(point.at);
        let mut line = std::mem::take(&mut self.env.partial.nodes);
        if point.hyphen {
            let style = line.iter().rev().find_map(|n| match n {
                Node::Glyph(g) => Some(g.style),
                _ => None,
            });
            if let Some(Node::Glyph(mut glyph)) = self.special("hy") {
                glyph.style = style.unwrap_or_default();
                line.push(Node::Glyph(glyph));
            }
        }
        let skipped = rest
            .iter()
            .take_while(|n| matches!(n, Node::Space { breaks: true, .. } | Node::Break))
            .count();
        let before = self.env.partial.width;
        self.env.partial.nodes = rest[skipped..].to_vec();
        self.env.partial.fresh = self.env.partial.nodes.is_empty();
        self.env.partial.width = width(&self.env.partial.nodes);
        self.env.partial.start -= before - self.env.partial.width;
        self.finish(line, true, point.hyphen);
    }

    /// Print the line under construction. With `spread`, it is adjusted as a
    /// full line is.
    pub(crate) fn break_line(&mut self, spread: bool) {
        self.env.partial.pending = 0;
        self.env.partial.interrupted = false;
        self.env.partial.fresh = false;
        let nodes = std::mem::take(&mut self.env.partial.nodes);
        self.env.partial.width = 0;
        self.env.partial.start = 0;
        if nodes.is_empty() {
            self.start_page();
            return;
        }
        self.finish(nodes, spread, false);
        self.env.hyphen_run = 0;
    }

    /// Adjust a line and send it to the page or the diversion.
    fn finish(&mut self, mut nodes: Vec<Node>, full: bool, hyphenated: bool) {
        while matches!(nodes.last(), Some(Node::Space { breaks: true, .. })) {
            nodes.pop();
        }
        self.env.hyphen_run = if hyphenated {
            self.env.hyphen_run + 1
        } else {
            0
        };
        let natural = width(&nodes);
        let room = self.env.output_length() - natural;
        let mut offset = 0;
        let alignment = if self.env.center > 0 {
            'c'
        } else if self.env.right > 0 {
            'r'
        } else if self.env.fill && self.env.adjust {
            self.env.alignment
        } else {
            'l'
        };
        match alignment {
            'c' => offset = quantum(room.max(0) / 2, HORIZONTAL),
            'r' => offset = room.max(0),
            'b' if full && room > 0 => self.adjust(&mut nodes, room),
            _ => (),
        }
        self.env.last_width = width(&nodes);
        let indent = self.env.temporary.take().unwrap_or(self.env.indent) + offset;
        if indent != 0 {
            nodes.insert(0, Node::Motion(indent));
        }
        if let Some((margin, distance)) = &self.env.margin {
            let gap = self.env.length + distance - width(&nodes);
            nodes.push(Node::Motion(quantum(gap, HORIZONTAL)));
            nodes.extend(margin.iter().cloned());
        }
        if let Some(number) = self.env.numbering {
            if self.env.unnumbered > 0 {
                self.env.unnumbered -= 1;
            } else {
                self.env.numbering = Some(number + 1);
                let label: Vec<Item> = format!("{number:3} ").chars().map(Item::Char).collect();
                let mut label = self.nodes_of(&label);
                label.append(&mut nodes);
                nodes = label;
            }
        }
        self.output(nodes);
    }

    /// Widen the spaces of a line by `room` in all, from the left and from
    /// the right on alternate lines so that no side is looser.
    fn adjust(&mut self, nodes: &mut [Node], room: i64) {
        let mut spaces: Vec<&mut i64> = nodes
            .iter_mut()
            .filter_map(|n| match n {
                Node::Space { width, .. } => Some(width),
                _ => None,
            })
            .collect();
        if spaces.is_empty() {
            self.warn_line("cannot adjust line");
            return;
        }
        if !self.env.from_left {
            spaces.reverse();
        }
        self.env.from_left = !self.env.from_left;
        let mut left = room / HORIZONTAL;
        let mut count = spaces.len() as i64;
        for space in spaces {
            let share = (left + count - 1) / count;
            *space += share * HORIZONTAL;
            left -= share;
            count -= 1;
        }
    }

    fn warn_line(&mut self, what: &str) {
        let tenths = (self.position_now() * 10 + INCH / 2) / INCH;
        let page = self.page_number;
        self.say(&format!(
            "warning [p {page}, {}.{}i]: {what}",
            tenths / 10,
            tenths % 10
        ));
    }
}
