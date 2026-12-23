//! The macros of man(7) and groff_man(7).
use super::{
    input::{text, Item, Text},
    layout::{quantum, width, Env, Tabs},
    request::plain,
    Font, Node, Troff, HORIZONTAL, INCH, VERTICAL,
};

pub(crate) const MACROS: &[&str] = &[
    "TH", "SH", "SS", "P", "PP", "LP", "TP", "TQ", "IP", "HP", "RS", "RE", "PD", "B", "I", "SM",
    "SB", "BR", "BI", "IB", "IR", "RB", "RI", "EX", "EE", "UR", "UE", "MT", "ME", "MR", "SY", "OP",
    "YS", "AT", "UC", "DT", "TS", "TE", "Dd", "an-next", "an-tag", "an-head", "an-top", "an-foot",
];

/// What to do at the end of the next line of text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Next {
    Roman,
    Tag,
    Heading,
}

#[derive(Clone, Debug, Default)]
struct Title {
    name: Vec<Node>,
    section: Vec<Node>,
    date: Vec<Node>,
    source: Vec<Node>,
    manual: Vec<Node>,
}

#[derive(Debug)]
pub(crate) struct Man {
    title: Option<Title>,
    /// The title of the page after this one, when pages are divided.
    next_title: Option<Title>,
    /// One long page, as opposed to pages with a header and a footer each.
    continuous: bool,
    /// How far text stands from the headings, and subheadings from those.
    indent: i64,
    heading: i64,
    title_length: i64,
    /// The left edge of the text, and the width of tags.
    margin: i64,
    tag: i64,
    outer: Vec<(i64, i64)>,
    /// The space before a paragraph.
    space: i64,
    next: Vec<Next>,
    /// Filling and adjustment outside a tag, which is always filled and never
    /// adjusted.
    fill: bool,
    adjust: bool,
    /// How text is aligned until a page says otherwise, and after each tag.
    alignment: char,
    /// A heading is being read.
    in_heading: bool,
    /// Adjustment and hyphenation outside `.SY`.
    synopsis: Option<(bool, i64)>,
    /// `.UR`'s address, and how many characters were read before it.
    link: Option<(Text, u64)>,
}

/// The names of the manual's sections (groff_man(7), ".TH").
fn manual_of(section: &str) -> &'static str {
    match section {
        "1" => "General Commands Manual",
        "2" => "System Calls Manual",
        "3" => "Library Functions Manual",
        "4" => "Kernel Interfaces Manual",
        "5" => "File Formats Manual",
        "6" => "Games Manual",
        "7" => "Miscellaneous Information Manual",
        "8" => "System Manager's Manual",
        "9" => "Kernel Developer's Manual",
        _ => "",
    }
}

fn join(parts: &[&[Item]]) -> Vec<Item> {
    parts.concat()
}

fn strip_spaces(env: &mut Env) {
    while matches!(
        env.partial.nodes.last(),
        Some(Node::Space { breaks: true, .. })
    ) {
        let node = env.partial.nodes.pop().unwrap();
        env.partial.width -= node.width();
    }
}

impl Troff<'_> {
    /// Set up the man macros. The registers LL, LT, IN, SN, and HY, and the
    /// string AD, are read here, so they come from the command line.
    pub(crate) fn load_man(&mut self) {
        let set = |troff: &Self, name: &str, default: i64| {
            if troff.register_names.contains_key(name) {
                troff.number_of(name)
            } else {
                default
            }
        };
        let length = set(self, "LL", 78 * HORIZONTAL).max(HORIZONTAL);
        let indent = quantum(set(self, "IN", 7 * HORIZONTAL), HORIZONTAL);
        let title_length = set(self, "LT", length);
        let mut man = Man {
            title: None,
            next_title: None,
            continuous: set(self, "cR", 1) != 0,
            indent,
            heading: quantum(set(self, "SN", 3 * HORIZONTAL), HORIZONTAL),
            title_length,
            margin: 0,
            tag: indent,
            outer: vec![],
            space: VERTICAL,
            next: vec![],
            fill: true,
            adjust: true,
            alignment: 'b',
            in_heading: false,
            synopsis: None,
            link: None,
        };
        self.env.length = length;
        self.env.previous_length = length;
        self.env.title_length = title_length;
        self.env.hyphenation = set(self, "HY", 4);
        self.env.tabs = Tabs {
            stops: vec![],
            repeat: vec![(INCH / 2, 'L')],
        };
        let alignment = self.object("AD").and_then(|v| plain(&v).chars().next());
        man.alignment = alignment.filter(|c| "lrc".contains(*c)).unwrap_or('b');
        self.env.alignment = man.alignment;
        if man.continuous {
            // No page is this long; the end sets the length it came to.
            self.top.length = i64::from(i32::MAX) * VERTICAL;
        }
        for (name, value) in [
            ("R", "\\[rg]"),
            ("Tm", "\\[tm]"),
            ("lq", "\\[lq]"),
            ("rq", "\\[rq]"),
            ("S", ""),
        ] {
            self.define(name, text(value));
        }
        self.man = Some(man);
    }

    fn realign(&mut self) {
        self.env.alignment = self.man_state().alignment;
        self.env.adjust = true;
    }

    fn man_state(&mut self) -> &mut Man {
        self.man.as_mut().expect("the man macros are loaded")
    }

    /// Have the line's text read next, ahead of the rest of the input.
    fn insert(&mut self, parts: &[&[Item]], then: &str) {
        let mut items = join(parts);
        items.push(Item::Char('\n'));
        if !then.is_empty() {
            items.extend(text(&format!("{}{then}\n", self.env.control)));
        }
        self.push_text(items);
    }

    fn after_line(&mut self, next: Next) {
        self.man_state().next.push(next);
        self.env.input_trap = Some((1, "an-next".into(), true));
    }

    fn roman(&mut self) {
        self.env.font = Font::ROMAN;
        self.env.previous_font = Font::ROMAN;
    }

    /// End a paragraph and forget what was to follow it.
    fn end_paragraph(&mut self) {
        self.break_line(false);
        let man = self.man_state();
        let tagged = man.next.contains(&Next::Tag);
        man.next.clear();
        man.in_heading = false;
        let (fill, adjust) = (man.fill, man.adjust);
        let margin = man.margin;
        if tagged {
            self.env.fill = fill;
            self.env.adjust = adjust;
        }
        self.env.input_trap = None;
        self.env.indent = margin;
        self.env.temporary = None;
        self.roman();
    }

    fn paragraph_space(&mut self) {
        let space = self.man_state().space;
        if !self.top.no_space {
            self.space(space);
        }
        self.top.no_space = true;
    }

    fn end_synopsis(&mut self) {
        if let Some((adjust, hyphenation)) = self.man_state().synopsis.take() {
            self.env.adjust = adjust;
            self.env.hyphenation = hyphenation;
        }
    }

    /// A tag's width from an argument, which later paragraphs keep.
    fn set_tag(&mut self, arg: Option<&Text>) {
        if let Some(arg) = arg.filter(|a| !a.is_empty()) {
            if let Some(n) = self.measure(&source(arg), 'n') {
                self.man_state().tag = quantum(n, HORIZONTAL);
            }
        }
    }

    pub(crate) fn man_macro(&mut self, name: &str, args: &[Text]) {
        match name {
            "TH" => self.heading_line(args),
            "SH" | "SS" => {
                self.end_synopsis();
                self.end_paragraph();
                let man = self.man_state();
                man.outer.clear();
                man.margin = man.indent;
                man.tag = man.indent;
                let (margin, sub) = (man.margin, man.heading);
                self.env.fill = true;
                self.paragraph_space();
                self.env.indent = margin;
                self.env.temporary = Some(if name == "SH" { 0 } else { sub });
                self.env.font = Font::BOLD;
                self.env.previous_font = Font::BOLD;
                self.man_state().in_heading = true;
                if args.is_empty() {
                    self.after_line(Next::Heading);
                } else {
                    let words = args.join(&Item::Char(' '));
                    self.insert(&[&text("\\&"), &words], "an-head");
                }
            }
            "P" | "PP" | "LP" => {
                self.end_paragraph();
                let man = self.man_state();
                man.tag = man.indent;
                self.paragraph_space();
            }
            "TP" | "TQ" => {
                self.end_paragraph();
                if name == "TP" {
                    self.set_tag(args.first());
                    self.paragraph_space();
                }
                self.start_tag();
                self.after_line(Next::Tag);
            }
            "IP" => {
                self.end_paragraph();
                self.set_tag(args.get(1));
                self.paragraph_space();
                match args.first().filter(|a| !a.is_empty()) {
                    Some(tag) => {
                        self.start_tag();
                        self.man_state().next.push(Next::Tag);
                        self.insert(&[&text("\\&"), tag], "an-tag");
                    }
                    None => {
                        let man = self.man_state();
                        self.env.indent = man.margin + man.tag;
                    }
                }
            }
            "HP" => {
                self.end_paragraph();
                self.set_tag(args.first());
                self.paragraph_space();
                let man = self.man_state();
                let (margin, tag) = (man.margin, man.tag);
                self.env.indent = margin + tag;
                self.env.temporary = Some(margin);
            }
            "RS" => {
                self.break_line(false);
                let default = self.man_state().tag;
                let by = match args.first() {
                    Some(arg) => self.measure(&source(arg), 'n').unwrap_or(default),
                    None => default,
                };
                let man = self.man_state();
                man.outer.push((man.margin, man.tag));
                man.margin = (man.margin + quantum(by, HORIZONTAL)).max(0);
                man.tag = man.indent;
                self.env.indent = self.man_state().margin;
            }
            "RE" => {
                self.break_line(false);
                let man = self.man_state();
                let level = match args.first().and_then(|a| plain(a).parse::<usize>().ok()) {
                    Some(level) => level.saturating_sub(1),
                    None => man.outer.len().saturating_sub(1),
                };
                if level < man.outer.len() {
                    (man.margin, man.tag) = man.outer[level];
                    man.outer.truncate(level);
                }
                self.env.indent = self.man_state().margin;
            }
            "PD" => {
                let space = match args.first() {
                    Some(arg) => self.measure(&source(arg), 'v').unwrap_or(VERTICAL),
                    None => VERTICAL,
                };
                self.man_state().space = quantum(space, VERTICAL).max(0);
            }
            "B" | "I" | "SB" | "SM" => {
                let font = match name {
                    "I" => "I",
                    "SM" => "",
                    _ => "B",
                };
                if args.is_empty() {
                    if !font.is_empty() {
                        self.select_font(font);
                        self.after_line(Next::Roman);
                    }
                } else if font.is_empty() {
                    let words = args.join(&Item::Char(' '));
                    self.insert(&[&text("\\&"), &words], "");
                } else {
                    let words = args.join(&Item::Char(' '));
                    let start = text(&format!("\\&\\f[{font}]"));
                    self.insert(&[&start, &words, &text("\\f[R]")], "");
                }
            }
            "BR" | "BI" | "IB" | "IR" | "RB" | "RI" => {
                if args.is_empty() {
                    return;
                }
                let mut line = text("\\&");
                for (i, arg) in args.iter().enumerate() {
                    line.extend(text(&format!("\\f[{}]", &name[i % 2..=i % 2])));
                    line.extend(arg.iter().cloned());
                }
                self.insert(&[&line, &text("\\f[R]")], "");
            }
            "EX" | "EE" => {
                self.break_line(false);
                self.env.fill = name == "EE";
            }
            "UR" | "MT" => {
                let address = args.first().cloned().unwrap_or_else(|| vec![].into());
                self.start_link(&if name == "UR" {
                    target(&address)
                } else {
                    format!("mailto:{}", target(&address))
                });
                let count = self.characters_read;
                self.man_state().link = Some((address, count));
            }
            "UE" | "ME" => {
                let Some((address, before)) = self.man_state().link.take() else {
                    return;
                };
                let trail = args.first().map_or(&[][..], |a| a);
                let mut line = text("\\)");
                if self.characters_read == before {
                    // The address is the text.
                    if !address.is_empty() {
                        line = text("\\%");
                        line.extend(address.iter().cloned());
                    }
                } else {
                    strip_spaces(&mut self.env);
                }
                self.insert(&[&line, &text("\\X'tty: link'"), trail], "");
            }
            "MR" => {
                let part = |i: usize| args.get(i).map_or(&[][..], |a| a);
                let page = target(part(0));
                let link = format!("\\X'tty: link man:{page}({})'", target(part(1)));
                self.insert(
                    &[
                        &text("\\&"),
                        &text(&link),
                        &text("\\%"),
                        &text("\\f[I]"),
                        part(0),
                        &text("\\f[R]("),
                        part(1),
                        &text(")\\X'tty: link'"),
                        part(2),
                    ],
                    "",
                );
            }
            "SY" => {
                self.end_paragraph();
                if self.man_state().synopsis.is_none() {
                    self.paragraph_space();
                    let old = (self.env.adjust, self.env.hyphenation);
                    self.man_state().synopsis = Some(old);
                }
                self.env.adjust = false;
                self.env.hyphenation = 0;
                let Some(command) = args.first() else {
                    return;
                };
                let line = join(&[&text("\\&\\f[B]"), command, &text("\\f[R]")]);
                let wide = width(&self.nodes_of(&line)) + self.env.space;
                let margin = self.man_state().margin;
                self.env.indent = margin + wide;
                self.env.temporary = Some(margin);
                self.insert(&[&line], "");
            }
            "OP" => {
                let mut line = text("\\&[\\f[B]");
                line.extend(args.first().into_iter().flat_map(|a| a.iter().cloned()));
                line.extend(text("\\f[R]"));
                if let Some(value) = args.get(1) {
                    line.extend(text("\\ \\f[I]"));
                    line.extend(value.iter().cloned());
                    line.extend(text("\\f[R]"));
                }
                self.insert(&[&line, &text("]")], "");
            }
            "YS" => {
                self.end_paragraph();
                self.end_synopsis();
            }
            "AT" | "UC" => {
                let arg = |i: usize| args.get(i).map(|a| plain(a)).unwrap_or_default();
                let system = match (name, arg(0).as_str()) {
                    ("AT", "4") => "System III".to_owned(),
                    ("AT", "5") if args.len() > 1 => format!("System V Release {}", arg(1)),
                    ("AT", "5") => "System V".to_owned(),
                    ("AT", _) => "7th Edition".to_owned(),
                    (_, "4") => "4th Berkeley Distribution".to_owned(),
                    (_, "5") => "4.2 Berkeley Distribution".to_owned(),
                    (_, "6") => "4.3 Berkeley Distribution".to_owned(),
                    (_, "7") => "4.4 Berkeley Distribution".to_owned(),
                    _ => "3rd Berkeley Distribution".to_owned(),
                };
                let system = self.nodes_of(&text(&system));
                if let Some(title) = &mut self.man_state().title {
                    title.source = system;
                }
            }
            "DT" => {
                self.env.tabs = Tabs {
                    stops: vec![],
                    repeat: vec![(INCH / 2, 'L')],
                }
            }
            "Dd" => self.say("error: mdoc(7) pages are not supported"),
            "an-next" => {
                let mut next = std::mem::take(&mut self.man_state().next);
                if next.contains(&Next::Roman) {
                    self.roman();
                    next.retain(|n| *n != Next::Roman);
                }
                for step in next {
                    match step {
                        Next::Heading => self.end_heading(),
                        _ => self.end_tag(),
                    }
                }
            }
            "an-head" => self.end_heading(),
            "an-tag" => {
                self.man_state().next.clear();
                self.end_tag();
            }
            "an-top" => {
                self.space(3 * VERTICAL);
                self.print_header();
                self.space(2 * VERTICAL);
                self.top.no_space = true;
            }
            "an-foot" => {
                self.space(3 * VERTICAL);
                self.print_footer(true);
                let man = self.man_state();
                if let Some(next) = man.next_title.take() {
                    man.title = Some(next);
                }
                self.eject();
            }
            "TE" => {
                if !self.has_register("TW") && self.unknown.insert(".TE".into()) {
                    self.say_as(
                        "an.tmac",
                        "warning: tbl preprocessor failed, or it or soelim was not run; \
                         table(s) likely not rendered (TE macro called with TW register undefined)",
                    );
                }
            }
            _ => (),
        }
    }

    fn start_link(&mut self, target: &str) {
        if !self.settings.overstrike {
            self.append(Node::Link(target.to_owned()));
        }
    }

    pub(crate) fn in_heading(&self) -> bool {
        self.man.as_ref().is_some_and(|man| man.in_heading)
    }

    fn end_heading(&mut self) {
        self.break_line(false);
        self.man_state().in_heading = false;
        self.roman();
        self.top.no_space = true;
    }

    fn start_tag(&mut self) {
        let fill = std::mem::replace(&mut self.env.fill, true);
        let adjust = std::mem::replace(&mut self.env.adjust, false);
        let man = self.man_state();
        man.fill = fill;
        man.adjust = adjust;
        self.env.indent = man.margin;
    }

    /// Text goes beside a tag that leaves a column free, and else below it.
    fn end_tag(&mut self) {
        let man = self.man_state();
        let (fill, margin, tag) = (man.fill, man.margin, man.tag);
        self.env.partial.pending = 0;
        strip_spaces(&mut self.env);
        // The tag's own spaces do not stretch with the line.
        for node in &mut self.env.partial.nodes {
            if let Node::Space { width, .. } = *node {
                *node = Node::Motion(width);
            }
        }
        let room = tag - self.env.partial.width;
        if room >= HORIZONTAL {
            self.env.temporary = Some(margin);
            self.append(Node::Motion(room));
            self.env.partial.start = self.env.partial.width;
        } else {
            self.break_line(false);
        }
        self.roman();
        self.env.indent = margin + tag;
        self.env.fill = fill;
        self.realign();
    }

    fn heading_line(&mut self, args: &[Text]) {
        self.end_synopsis();
        // The first page starts once its header is known.
        if self.top.started || !self.env.partial.nodes.is_empty() {
            self.end_paragraph();
        }
        self.realign();
        let mut part = |i: usize| match args.get(i) {
            Some(arg) => self.nodes_of(&join(&[&text("\\&"), arg])),
            None => vec![],
        };
        let mut title = Title {
            date: part(2),
            source: part(3),
            manual: part(4),
            ..Title::default()
        };
        let name = args.first().map_or(&[][..], |a| a);
        let section = args.get(1).map_or(&[][..], |a| a);
        title.name = self.nodes_of(&join(&[&text("\\f[I]"), name]));
        title.section = self.nodes_of(&join(&[&text("("), section, &text(")")]));
        if args.len() < 5 {
            title.manual = self.nodes_of(&text(manual_of(&plain(section))));
        }
        let man = self.man_state();
        man.margin = 0;
        man.tag = man.indent;
        man.outer.clear();
        self.env.indent = 0;
        self.env.fill = true;
        if self.man_state().continuous {
            if self.man_state().title.is_some() {
                self.end_page();
                let rule = if self.settings.device == super::Device::Utf8 {
                    "\\[u2500]"
                } else {
                    "-"
                };
                let columns = self.man_state().title_length / HORIZONTAL + 1;
                let rule = self.nodes_of(&text(&rule.repeat(columns as usize)));
                self.output(rule);
            }
            self.man_state().title = Some(title);
            self.print_header();
            self.space(VERTICAL);
            self.top.no_space = true;
        } else if self.man_state().title.is_some() {
            self.man_state().next_title = Some(title);
            self.eject();
        } else {
            self.man_state().title = Some(title);
            self.top.traps.push((0, "an-top".into()));
            self.top.traps.push((-6 * VERTICAL, "an-foot".into()));
            if self.top.started && self.top.position == 0 {
                self.spring("an-top");
            }
            self.start_page();
        }
    }

    /// Print a title line with settings of its own.
    fn man_title(&mut self, left: Vec<Node>, center: Vec<Node>, right: Vec<Node>) {
        let mut env = Env::new();
        env.title_length = self.man_state().title_length;
        let old = std::mem::replace(&mut self.env, env);
        self.title(left, center, right);
        self.env = old;
    }

    /// The page's name and section, with the middle of a long name left out.
    fn label(&mut self) -> Vec<Node> {
        let length = self.man_state().title_length;
        let title = self.man_state().title.clone().unwrap_or_default();
        let room = (length - width(&title.manual)) / 2 / HORIZONTAL * HORIZONTAL;
        let own = width(&title.section);
        let mut name = title.name;
        if width(&name) + own > room {
            let dots = self.nodes_of(&text("\\f[I]..."));
            let half = ((room - own - width(&dots)) / 2 / HORIZONTAL).max(1) as usize;
            if name.len() > 2 * half {
                let end = name.split_off(name.len() - half);
                name.truncate(half);
                name.extend(dots);
                name.extend(end);
            }
        }
        name.extend(title.section);
        name
    }

    fn print_header(&mut self) {
        let label = self.label();
        let manual = self.man_state().title.clone().unwrap_or_default().manual;
        self.man_title(label.clone(), manual, label);
    }

    fn print_footer(&mut self, numbered: bool) {
        let label = self.label();
        let title = self.man_state().title.clone().unwrap_or_default();
        let room = (self.man_state().title_length - width(&title.date)) / 2;
        let room = room / HORIZONTAL * HORIZONTAL;
        let mut source = title.source;
        if width(&source) > room {
            let dots = self.nodes_of(&text("..."));
            while width(&source) + width(&dots) > room && !source.is_empty() {
                source.pop();
            }
            source.extend(dots);
        }
        let right = if numbered {
            self.nodes_of(&text(&self.page_number.to_string()))
        } else {
            label
        };
        self.man_title(source, title.date, right);
    }

    /// The footer that ends a page of a continuous document.
    fn end_page(&mut self) {
        self.break_line(false);
        if self.man_state().title.is_some() {
            if !self.top.no_space {
                self.space(VERTICAL);
            }
            self.print_footer(false);
        }
    }

    /// Finish the document after its last line.
    pub(crate) fn end_man(&mut self) {
        while !self.diversions.is_empty() {
            self.end_diversion();
        }
        if self.man_state().continuous && self.top.started {
            self.end_page();
            self.top.length = self.top.position.max(VERTICAL);
        }
    }
}

/// A link's address: the text without the escapes that say where it may break.
fn target(items: &[Item]) -> String {
    plain(items)
        .replace("\\-", "-")
        .replace("\\:", "")
        .replace("\\%", "")
        .replace("\\&", "")
        .replace("\\/", "")
        .replace("\\,", "")
        .replace("\\[ti]", "~")
        .replace("\\(ti", "~")
        .replace("\\[ha]", "^")
        .replace("\\[aq]", "'")
        .replace("\\[dq]", "\"")
}

/// An argument as source text, for an expression.
fn source(arg: &Text) -> String {
    plain(arg)
}
