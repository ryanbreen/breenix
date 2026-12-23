//! The reader on a terminal: one window, a mode line, and a line for messages
//! and answers. The layout and the messages follow the reference's screens in
//! suite/golden and the notes in suite/README.md.
use crate::{
    keys::{command, unknown, Command, Prefix, Question, KEYS, VI_KEYS},
    library::{entry, index, invocation, Library, Place, Source},
    manual::{Manual, Page, Reference},
    view::{clipped, layout, shown, Subject, View},
};
use bu_regex::{Options, Regex};
use bu_screen::{Decoder, Input, InputMode, Key, Prompt, Screen, Terminal};
use std::{io, process::ExitCode, rc::Rc, time::Duration};

const WELCOME: &str = "This is Info. Type H for a list of keys, and q to quit.";
const LAST: &str = "No more nodes within this document";
const FIRST: &str = "No 'Prev' or 'Up' for this node within this document";

struct Search {
    text: String,
    pattern: Regex,
}

struct IndexSearch {
    text: String,
    hits: Vec<(Reference, String)>,
    next: usize,
    manual: Rc<Manual>,
}

struct Asking {
    question: Question,
    prompt: Prompt,
    note: String,
}

struct Reader<'a> {
    library: &'a Library,
    view: View,
    history: Vec<View>,
    size: (usize, usize),
    message: String,
    search: Option<Search>,
    literal: bool,
    index: Option<IndexSearch>,
    asking: Option<Asking>,
    /// The column that moves by lines keep, past lines that are shorter.
    column: Option<usize>,
    vi: bool,
}

pub fn run(
    library: &Library,
    places: Vec<Place>,
    error: Option<String>,
    vi: bool,
    index: Option<&str>,
) -> ExitCode {
    match read(library, places, error, vi, index) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            crate::say(e);
            ExitCode::FAILURE
        }
    }
}

fn read(
    library: &Library,
    places: Vec<Place>,
    error: Option<String>,
    vi: bool,
    index: Option<&str>,
) -> io::Result<()> {
    let mut tty = Terminal::open_in(InputMode::Reader)?;
    let mut reader = Reader::new(library, &places, tty.size(), vi);
    reader.message = error.clone().unwrap_or_else(|| WELCOME.into());
    if let (Some(text), None) = (index, error) {
        reader.message.clear();
        reader.find_index(text);
        reader.history.clear();
    }
    let mut screen = Screen::new(bu_sys::Stdout, false)?;
    let mut decoder = Decoder::default();
    let mut prefix = Prefix::None;
    loop {
        let (lines, row, column) = reader.draw();
        screen.draw_at(reader.size.0, reader.size.1, &lines, row + 1, column + 1)?;
        let key = match decoder.read(&mut tty, Duration::MAX)? {
            Input::Key(key) => key,
            Input::Eof | Input::Signal(_) => return Ok(()),
            Input::Suspend => {
                screen.suspend(&tty, true)?;
                continue;
            }
            Input::Resize => {
                reader.resize(tty.size());
                screen.invalidate();
                continue;
            }
            Input::Timeout => continue,
        };
        if reader.asking.is_some() {
            reader.answer(key);
            continue;
        }
        reader.message.clear();
        prefix = match (prefix, &key) {
            (Prefix::None, Key::Escape) => Prefix::Meta,
            (Prefix::None, Key::Byte(24)) => Prefix::Control,
            (Prefix::None, Key::Byte(b':')) if vi => Prefix::Colon,
            (Prefix::None, Key::Byte(b'Z')) if vi => Prefix::Zed,
            _ => {
                match command(prefix, &key, vi) {
                    Some(Command::Quit) => return Ok(()),
                    Some(Command::Redraw) => screen.invalidate(),
                    Some(command) => reader.act(command),
                    None => reader.message = unknown(prefix, &key),
                }
                Prefix::None
            }
        };
    }
}

/// The start of the text that all of the names share, in any case.
fn common<'n>(names: &[&'n str]) -> &'n str {
    let Some(first) = names.first() else {
        return "";
    };
    let mut end = first.len();
    for name in &names[1..] {
        let same = first
            .char_indices()
            .zip(name.chars())
            .find(|((_, a), b)| !a.to_lowercase().eq(b.to_lowercase()))
            .map_or(first.len().min(name.len()), |((at, _), _)| at);
        end = end.min(same);
    }
    while !first.is_char_boundary(end) {
        end -= 1;
    }
    &first[..end]
}

impl<'a> Reader<'a> {
    fn new(library: &'a Library, places: &[Place], size: (usize, usize), vi: bool) -> Self {
        let subject = if places.len() > 1 {
            // --all, or several nodes: a menu of them.
            let mut text = b"Several nodes match.\n\n* Menu:\n\n".to_vec();
            for place in places {
                if let Source::Node(manual, node) = &place.source {
                    let name = &manual.nodes[*node].name;
                    let path = manual.path.display();
                    text.extend(format!("* {path} {name}: ({path}){name}.\n").bytes());
                }
            }
            Subject::Made {
                title: "*Matching nodes*".into(),
                text,
                manual: None,
            }
        } else {
            Subject::Place(places[0].source.clone())
        };
        let mut view = View::new(library, subject, size.1);
        if let [place] = places {
            view.point = place.point.min(view.page.text.len().saturating_sub(1));
        }
        let mut reader = Self {
            library,
            view,
            history: Vec::new(),
            size,
            message: String::new(),
            search: None,
            literal: false,
            index: None,
            asking: None,
            column: None,
            vi,
        };
        let height = reader.height();
        reader.view.show_point(height);
        reader
    }

    fn height(&self) -> usize {
        self.size.0.saturating_sub(2).max(1)
    }

    fn resize(&mut self, size: (usize, usize)) {
        self.size = size;
        let height = self.height();
        for view in self.history.iter_mut().chain([&mut self.view]) {
            let start = view.rows[view.top].bytes.start;
            view.rows = layout(&view.page.text, size.1);
            view.top = view.row(start);
            view.show_point(height);
        }
    }

    /// The lines of the screen, and where the cursor is.
    fn draw(&self) -> (Vec<Vec<u8>>, usize, usize) {
        let (rows, width) = self.size;
        let height = self.height();
        let view = &self.view;
        let shown = view.rows.iter().skip(view.top).take(height);
        let mut lines: Vec<Vec<u8>> = shown.map(|row| row.cells.clone()).collect();
        lines.resize(height, Vec::new());
        let total = view.rows.len();
        let place = match (view.top, view.top + height >= total) {
            (0, true) => "All".into(),
            (0, false) => "Top".into(),
            (_, true) => "Bot".into(),
            (top, false) => format!("{}%", 100 * top / (total - height)),
        };
        let mode = format!("-----Info: {}, {total} lines --{place}", view.title());
        let mut mode = clipped(mode.as_bytes(), width);
        let used = bu_screen::columns(&mode);
        mode.resize(mode.len() + width - used, b'-');
        lines.push([b"\x1b[7m", &mode[..], b"\x1b[m"].concat());
        let mut cursor = (view.row(view.point) - view.top, view.column());
        let last = if let Some(asking) = &self.asking {
            let question = self.question(asking.question);
            cursor = (
                height + 1,
                question.chars().count() + asking.prompt.column(),
            );
            [
                question.as_bytes(),
                asking.prompt.line(),
                asking.note.as_bytes(),
            ]
            .concat()
        } else {
            self.message.as_bytes().to_vec()
        };
        lines.push(clipped(&last, width));
        lines.truncate(rows);
        (lines, cursor.0.min(rows - 1), cursor.1.min(width - 1))
    }

    fn question(&self, question: Question) -> String {
        match question {
            Question::Menu => "Menu item: ".into(),
            Question::Reference => "Follow xref: ".into(),
            Question::Node => "Goto node: ".into(),
            Question::Sequence => "Follow menus: ".into(),
            Question::Program => "Program: ".into(),
            Question::Index => "Index entry: ".into(),
            Question::IndexMenu => "Index topic: ".into(),
            Question::Search { back, exact } => {
                let kind = if self.literal {
                    "Search"
                } else {
                    "Regexp search"
                };
                let how = match (exact, back) {
                    (true, _) => " case-sensitively",
                    (false, true) => " backward",
                    (false, false) => "",
                };
                match &self.search {
                    Some(last) => format!("{kind}{how} [{}]: ", last.text),
                    None => format!("{kind}{how}: "),
                }
            }
        }
    }

    /// Show another page, and keep this one for `l`.
    fn show(&mut self, subject: Subject, point: usize) {
        let mut view = View::new(self.library, subject, self.size.1);
        view.point = point.min(view.page.text.len().saturating_sub(1));
        view.show_point(self.height());
        self.history.push(std::mem::replace(&mut self.view, view));
    }

    fn go(&mut self, place: Place) {
        self.show(Subject::Place(place.source), place.point);
    }

    fn follow(&mut self, reference: &Reference) {
        match self.library.follow(reference, self.view.manual()) {
            Some(place) => self.go(place),
            None => {
                let name = if reference.target.is_empty() {
                    &reference.label
                } else {
                    &reference.target
                };
                self.message = crate::no_node(name);
            }
        }
    }

    /// Go to a node that is above this one, with the cursor at its entry.
    fn go_above(&mut self, node: usize) {
        let Some((manual, from)) = self.view.node().map(|(m, n)| (m.clone(), n)) else {
            return;
        };
        self.go(Place::node(&manual, node));
        let name = &manual.nodes[from].name;
        let entry = self.view.page.menu().find(|r| r.target == *name);
        if let Some(start) = entry.map(|r| r.start) {
            self.view.point = start;
            let height = self.height();
            self.view.show_point(height);
        }
    }

    fn pointer(&mut self, kind: &str) {
        let target = self.view.node().and_then(|(manual, node)| {
            let node = &manual.nodes[node];
            match kind {
                "Next" => node.next.clone(),
                "Prev" => node.prev.clone(),
                _ => node.up.clone(),
            }
        });
        let Some(target) = target else {
            self.message = format!("No '{kind}' pointer for this node");
            return;
        };
        let place = self.library.go(&target, self.view.manual());
        match place {
            Some(Place {
                source: Source::Node(manual, node),
                ..
            }) if kind == "Up" && self.view.manual().is_some_and(|m| Rc::ptr_eq(m, &manual)) => {
                self.go_above(node);
            }
            Some(place) => self.go(place),
            None => self.message = crate::no_node(&target),
        }
    }

    /// The node after this one in the order of the manual: into its menu, and
    /// otherwise along, or along from the nearest node above.
    fn after(&self) -> Option<Place> {
        let (manual, mut node) = self.view.node()?;
        let inside = |target: &str| {
            let here = crate::library::split(target).0.is_none();
            here.then(|| manual.locate(target))
                .flatten()
                .map(|(node, _)| node)
        };
        if !self.view.page.index {
            if let Some(first) = self.view.page.menu().find_map(|r| inside(&r.target)) {
                return Some(Place::node(manual, first));
            }
        }
        // A manual with a loop of pointers has an end here all the same.
        for _ in 0..manual.nodes.len() {
            let here = &manual.nodes[node];
            if let Some(next) = here.next.as_deref().and_then(inside) {
                return Some(Place::node(manual, next));
            }
            node = here.up.as_deref().and_then(inside)?;
        }
        None
    }

    /// The node before this one in that order, and whether it is above.
    fn before(&self) -> Option<(usize, bool)> {
        let (manual, node) = self.view.node()?;
        let inside = |target: &str| {
            let here = crate::library::split(target).0.is_none();
            here.then(|| manual.locate(target))
                .flatten()
                .map(|(node, _)| node)
        };
        let here = &manual.nodes[node];
        let up = here.up.as_deref().and_then(inside);
        let prev = here.prev.as_deref().and_then(inside);
        let Some(mut node) = prev.filter(|&prev| Some(prev) != up) else {
            return up.or(prev).map(|node| (node, true));
        };
        // The last node below the one before.
        for _ in 0..manual.nodes.len() {
            let page = manual.page(node);
            let last = page.menu().filter_map(|r| inside(&r.target)).last();
            match last.filter(|_| !page.index) {
                Some(last) if last != node => node = last,
                _ => break,
            }
        }
        Some((node, false))
    }

    fn back(&mut self) -> bool {
        match self.before() {
            Some((node, true)) => self.go_above(node),
            Some((node, false)) => {
                let manual = self
                    .view
                    .manual()
                    .expect("the node before has a manual")
                    .clone();
                self.go(Place::node(&manual, node));
            }
            None => {
                self.message = FIRST.into();
                return false;
            }
        }
        true
    }

    /// Go on to the node after this one. Without one, say so.
    fn leave(&mut self) -> bool {
        match self.after() {
            Some(place) => self.go(place),
            None => {
                self.message = LAST.into();
                return false;
            }
        }
        true
    }

    fn read_on(&mut self, forward: bool) {
        let height = self.height();
        let view = &self.view;
        if forward && view.top + height >= view.rows.len() {
            self.scroll_on(true);
        } else if !forward && view.top == 0 {
            self.scroll_on(false);
        } else {
            self.scroll_screen(forward);
        }
    }

    /// Move the window by a line, or on to the next node or the one before.
    fn scroll_on(&mut self, forward: bool) {
        let height = self.height();
        let view = &mut self.view;
        if forward {
            if view.top + height < view.rows.len() {
                view.top += 1;
                view.keep_point(height);
            } else if !self.leave() {
                self.view.point = self.view.page.text.len().saturating_sub(1);
            }
        } else if view.top > 0 {
            view.top -= 1;
            view.keep_point(height);
        } else if self.back() {
            // The last line is in the middle, and the cursor is at the top.
            let view = &mut self.view;
            let last = view.rows.len() - 1;
            if last >= height {
                view.top = last - (height - 1) / 2;
            }
            view.point = view.rows[view.top].bytes.start;
        }
    }

    /// Move the cursor by a line, and keep its column.
    fn line(&mut self, forward: bool, column: usize) {
        let row = self.view.row(self.view.point);
        let to = if forward && row + 1 < self.view.rows.len() {
            row + 1
        } else if !forward && row > 0 {
            row - 1
        } else if forward && self.leave() {
            0
        } else if !forward && self.back() {
            self.show_end();
            self.view.rows.len() - 1
        } else {
            self.view.point = self.view.rows[row].bytes.start;
            return;
        };
        // The same column, or the end of a shorter row.
        let view = &mut self.view;
        let bytes = view.rows[to].bytes.clone();
        let mut at = 0;
        view.point = bytes.start;
        for (c, unit) in bu_locale::units(&view.page.text[bytes]) {
            let wide = shown(c, unit, at).1;
            if c == '\n' || at + wide > column {
                break;
            }
            at += wide;
            view.point += unit.len();
        }
        self.column = Some(column);
    }

    /// Fill the window with the end of the node.
    fn show_end(&mut self) {
        let height = self.height();
        let view = &mut self.view;
        view.top = view.rows.len().saturating_sub(height);
        view.point = view.page.text.len().saturating_sub(1);
    }

    fn scroll_screen(&mut self, forward: bool) {
        let height = self.height();
        let step = height.saturating_sub(2).max(1);
        let view = &mut self.view;
        if forward {
            if view.top + height < view.rows.len() {
                view.top += step;
                view.point = view.rows[view.top].bytes.start;
            }
        } else {
            view.top = view.top.saturating_sub(step);
            view.keep_point(height);
        }
    }

    fn act(&mut self, command: Command) {
        let height = self.height();
        let column = self.column.take();
        match command {
            Command::Read(forward) => self.read_on(forward),
            Command::Screen(forward) => self.scroll_screen(forward),
            Command::Scroll(forward) => self.scroll_on(forward),
            Command::Half(forward) => {
                let half = (height / 2).max(1);
                let view = &mut self.view;
                if !forward {
                    view.top = view.top.saturating_sub(half);
                } else if view.top + height < view.rows.len() {
                    view.top += half;
                }
                view.keep_point(height);
            }
            Command::Line(forward) => {
                let column = column.unwrap_or_else(|| self.view.column());
                self.line(forward, column);
            }
            Command::Character(forward) => {
                if let Some(point) = self.view.step(self.view.point, forward) {
                    self.view.point = point;
                } else if forward {
                    self.leave();
                } else if self.back() {
                    self.show_end();
                }
            }
            Command::Word(forward) => self.words(forward),
            Command::LineStart | Command::LineEnd => {
                let text = &self.view.page.text;
                let point = self.view.point;
                self.view.point = if command == Command::LineStart {
                    text[..point]
                        .iter()
                        .rposition(|&b| b == b'\n')
                        .map_or(0, |n| n + 1)
                } else {
                    let end = text[point..].iter().position(|&b| b == b'\n');
                    end.map_or(text.len().saturating_sub(1), |n| point + n)
                };
            }
            Command::Start => self.view.point = 0,
            Command::End => self.view.point = self.view.page.text.len().saturating_sub(1),
            Command::Middle => {
                let view = &mut self.view;
                let row = (view.top + height / 2).min(view.rows.len() - 1);
                view.point = view.rows[row].bytes.start;
            }
            Command::Next => self.pointer("Next"),
            Command::Prev => self.pointer("Prev"),
            Command::Up => self.pointer("Up"),
            Command::Forward => {
                self.leave();
            }
            Command::Back => {
                self.back();
            }
            Command::Top | Command::First | Command::Final => {
                if let Some(manual) = self.view.manual().cloned() {
                    let node = match command {
                        Command::Top => manual.top(),
                        Command::First => 0,
                        _ => manual.nodes.len() - 1,
                    };
                    self.go(Place::node(&manual, node));
                }
            }
            Command::Directory => {
                if self.library.has_directory() {
                    self.show(Subject::Place(Source::Directory), 0);
                } else {
                    self.message = crate::no_node("(dir)Top");
                }
            }
            Command::History => match self.history.pop() {
                Some(view) => self.view = view,
                None => self.message = "No earlier node in history".into(),
            },
            Command::Link(forward) => self.link(forward),
            Command::Select => self.select(),
            Command::Digit(n) => {
                let entries: Vec<_> = self.view.page.menu().cloned().collect();
                let chosen = if n == 0 {
                    entries.last()
                } else {
                    entries.get(n - 1)
                };
                match chosen {
                    Some(entry) => self.follow(entry),
                    None if entries.is_empty() => self.message = "No menu in this node".into(),
                    None => self.message = format!("There aren't {n} items in this menu"),
                }
            }
            Command::Match(forward) => self.find(forward),
            Command::Literal => {
                self.literal = !self.literal;
                let kind = if self.literal {
                    "literal strings"
                } else {
                    "regular expressions"
                };
                self.message = format!("Using {kind} for searches.");
            }
            Command::NextEntry => self.next_entry(),
            Command::Help => {
                let mut text = KEYS.as_bytes().to_vec();
                if self.vi {
                    text.extend(VI_KEYS.bytes());
                }
                let title = "*Info Help*".to_string();
                let manual = self.view.manual().cloned();
                self.show(
                    Subject::Made {
                        title,
                        text,
                        manual,
                    },
                    0,
                );
            }
            Command::Abort => self.message = "Quit".into(),
            Command::Ask(question) => self.ask(question),
            Command::Redraw | Command::Quit => {}
        }
        self.view.show_point(height);
    }

    fn words(&mut self, forward: bool) {
        let letter = |at: usize| {
            let text = &self.view.page.text;
            text[at].is_ascii_alphanumeric() || text[at] >= 0x80
        };
        let mut point = self.view.point;
        let mut inside = false;
        while let Some(next) = self.view.step(point, forward) {
            let on = letter(if forward { point } else { next });
            if inside && !on {
                break;
            }
            inside |= on;
            point = next;
        }
        self.view.point = point;
    }

    /// The entry or reference after the cursor, here or in a later node, or
    /// the one before it.
    fn link(&mut self, forward: bool) {
        let point = self.view.point;
        let mut places = self.view.page.references.iter().map(|r| r.start);
        let here = if forward {
            places.find(|&at| at > point)
        } else {
            places.take_while(|&at| at < point).last()
        };
        if let Some(place) = here {
            self.view.point = place;
            return;
        }
        let Some((manual, mut node)) = self.view.node().map(|(m, n)| (m.clone(), n)) else {
            self.message = "No more references here".into();
            return;
        };
        loop {
            let next = if forward {
                node.checked_add(1)
            } else {
                node.checked_sub(1)
            };
            let Some(next) = next.filter(|&n| n < manual.nodes.len()) else {
                self.message = (if forward { LAST } else { FIRST }).into();
                return;
            };
            node = next;
            let page = manual.page(node);
            let found = if forward {
                page.references.first()
            } else {
                page.references.last()
            };
            if let Some(found) = found {
                let point = found.start;
                self.show(Subject::Place(Source::Node(manual, node)), point);
                return;
            }
        }
    }

    /// Follow what is under the cursor, or else on its line.
    fn select(&mut self) {
        let text = &self.view.page.text;
        let point = self.view.point;
        let start = text[..point]
            .iter()
            .rposition(|&b| b == b'\n')
            .map_or(0, |n| n + 1);
        let end = text[point..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(text.len(), |n| point + n);
        let on_line = |r: &&Reference| (start..end.max(start + 1)).contains(&r.start);
        let found: Vec<_> = self
            .view
            .page
            .references
            .iter()
            .filter(on_line)
            .cloned()
            .collect();
        let chosen = found.iter().rfind(|r| r.start <= point).or(found.first());
        if let Some(reference) = chosen {
            self.follow(reference);
        }
    }

    fn ask(&mut self, question: Question) {
        let page = &self.view.page;
        let none = match question {
            Question::Menu if page.menu().next().is_none() => "No menu in this node",
            Question::Reference if page.references.iter().all(|r| r.menu) => {
                "No cross references in this node"
            }
            Question::Index | Question::IndexMenu if self.entries().is_empty() => {
                "No indices found."
            }
            _ => "",
        };
        if none.is_empty() {
            self.asking = Some(Asking {
                question,
                prompt: Prompt::default(),
                note: String::new(),
            });
        } else {
            self.message = none.into();
        }
    }

    /// The names that complete an answer.
    fn names(&self, question: Question) -> Vec<String> {
        let labels = |menu: bool| {
            let page = &self.view.page;
            let chosen = page.references.iter().filter(|r| r.menu == menu);
            chosen.map(|r| r.label.clone()).collect()
        };
        match question {
            Question::Menu => labels(true),
            Question::Reference => labels(false),
            Question::Node => {
                let nodes = self.view.manual().map(|m| m.nodes.iter());
                nodes
                    .into_iter()
                    .flatten()
                    .map(|n| n.name.clone())
                    .collect()
            }
            _ => Vec::new(),
        }
    }

    /// A key while there is a question.
    fn answer(&mut self, key: Key) {
        let mut asking = self.asking.take().expect("a question is open");
        asking.note.clear();
        let question = asking.question;
        let line = String::from_utf8_lossy(asking.prompt.line()).into_owned();
        let names = self.names(question);
        let start = line.to_lowercase();
        let mut matches: Vec<&str> = names
            .iter()
            .map(String::as_str)
            .filter(|name| name.to_lowercase().starts_with(&start))
            .collect();
        matches.sort_unstable();
        matches.dedup();
        match key {
            Key::Escape | Key::Byte(7) => {
                self.message = "Quit".into();
                return;
            }
            Key::Byte(b'\t') => {
                let more = common(&matches);
                if matches.is_empty() {
                    asking.note = " [No completions]".into();
                } else if more.len() > line.len() {
                    // Take the letters as the name has them.
                    asking.prompt.edit(Key::End);
                    asking.prompt.edit(Key::Byte(21));
                    asking.prompt.edit(Key::Paste(more.as_bytes().to_vec()));
                } else if matches.len() > 1 {
                    asking.note =
                        format!(" [{} completions: {}]", matches.len(), matches.join(", "));
                }
            }
            Key::Enter => {
                let mut line = line;
                let must_match = matches!(question, Question::Menu | Question::Reference);
                if must_match && !line.is_empty() {
                    let exact = matches.iter().find(|name| name.to_lowercase() == start);
                    match (exact, matches.as_slice()) {
                        (Some(name), _) | (None, [name]) => line = name.to_string(),
                        (None, []) => asking.note = " [No completions]".into(),
                        (None, _) => asking.note = " [Not complete]".into(),
                    }
                }
                if asking.note.is_empty() {
                    self.message.clear();
                    self.answered(question, &line);
                    let height = self.height();
                    self.view.show_point(height);
                    return;
                }
            }
            key => {
                asking.prompt.edit(key);
            }
        }
        self.asking = Some(asking);
    }

    fn answered(&mut self, question: Question, line: &str) {
        if let Question::Search { back, exact } = question {
            let text = match (&self.search, line) {
                (Some(last), "") => last.text.clone(),
                (None, "") => return,
                _ => line.to_string(),
            };
            self.start_search(text, exact);
            if self.message.is_empty() {
                self.find(!back);
            }
            return;
        }
        if line.is_empty() {
            return;
        }
        match question {
            Question::Menu | Question::Reference => {
                let menu = question == Question::Menu;
                let references = self.view.page.references.iter().filter(|r| r.menu == menu);
                let found = entry(references.collect::<Vec<_>>().into_iter(), line).cloned();
                if let Some(reference) = found {
                    self.follow(&reference);
                }
            }
            Question::Node => match self.library.go(line.trim(), self.view.manual()) {
                Some(place) => self.go(place),
                None => self.message = crate::no_node(line.trim()),
            },
            Question::Sequence => {
                let words: Vec<String> = line.split(',').map(|w| w.trim().to_string()).collect();
                let start = Place {
                    source: Source::Directory,
                    point: 0,
                };
                match self.library.walk(start, &words) {
                    Ok(place) => self.go(place),
                    Err((place, word)) => {
                        self.message = crate::no_item(&word, &place.name());
                        self.go(place);
                    }
                }
            }
            Question::Program => {
                let manual = self.view.manual().cloned();
                let found = manual.and_then(|m| {
                    let node = invocation(&m, line.trim())?;
                    Some(Place::node(&m, node))
                });
                match found {
                    Some(place) => self.go(place),
                    None => self.message = format!("No node on running '{}'", line.trim()),
                }
            }
            Question::Index => self.find_index(line),
            Question::IndexMenu => self.index_menu(line),
            Question::Search { .. } => {}
        }
    }

    fn start_search(&mut self, text: String, exact: bool) {
        let exact = exact || text.chars().any(char::is_uppercase);
        let source = if self.literal {
            let special = |c: char| r"\.[]{}()*+?^$|".contains(c);
            text.chars()
                .flat_map(|c| special(c).then_some('\\').into_iter().chain([c]))
                .collect()
        } else {
            text.clone()
        };
        let options = Options {
            icase: !exact,
            newline: true,
            ..Options::default()
        };
        match Regex::new(&source, options) {
            Ok(pattern) => {
                self.search = Some(Search { text, pattern });
            }
            Err(e) => self.message = format!("regexp error: {e}"),
        }
    }

    /// Go to the next match, or the one before, in this node and then the
    /// others in the file. Header lines are not searched.
    fn find(&mut self, forward: bool) {
        let Some(search) = &self.search else {
            self.message = "No previous search string".into();
            return;
        };
        let after = self.view.step(self.view.point, true);
        let here = if forward {
            after.and_then(|from| first(&search.pattern, &self.view.page, from))
        } else {
            last(&search.pattern, &self.view.page, self.view.point)
        };
        if let Some(point) = here {
            self.view.point = point;
            return;
        }
        let elsewhere = self.view.node().and_then(|(manual, node)| {
            let look = |n: usize| {
                let page = manual.page(n);
                let found = if forward {
                    first(&search.pattern, &page, 0)
                } else {
                    last(&search.pattern, &page, page.text.len())
                };
                found.map(|point| (n, point))
            };
            let found = if forward {
                (node + 1..manual.nodes.len()).find_map(look)
            } else {
                (0..node).rev().find_map(look)
            };
            found.map(|(n, point)| (manual.clone(), n, point))
        });
        match elsewhere {
            Some((manual, node, point)) => {
                self.show(Subject::Place(Source::Node(manual, node)), point);
            }
            None => self.message = "Search failed".into(),
        }
    }

    fn entries(&self) -> Vec<(Reference, String)> {
        self.view.manual().map(|m| index(m)).unwrap_or_default()
    }

    fn matching(&self, text: &str) -> Vec<(Reference, String)> {
        let wanted = text.to_lowercase();
        let mut entries = self.entries();
        entries.retain(|(r, _)| r.label.to_lowercase().contains(&wanted));
        entries
    }

    fn find_index(&mut self, text: &str) {
        let Some(manual) = self.view.manual().cloned() else {
            return;
        };
        self.index = Some(IndexSearch {
            text: text.to_string(),
            hits: self.matching(text),
            next: 0,
            manual,
        });
        self.next_entry();
    }

    fn next_entry(&mut self) {
        let Some(search) = &mut self.index else {
            self.message = "No previous index search string".into();
            return;
        };
        if search.hits.is_empty() {
            self.message = format!("No index entries containing '{}'", search.text);
            return;
        }
        let Some((reference, name)) = search.hits.get(search.next).cloned() else {
            search.next = 0;
            self.message = format!("No more index entries containing '{}'", search.text);
            return;
        };
        search.next += 1;
        let label = raised(&reference.label, &search.text);
        let place = self.library.follow(&reference, Some(&search.manual));
        self.message = match place {
            Some(place) => {
                self.go(place);
                format!("Found '{label}' in {name}. (',' tries to find next.)")
            }
            None => crate::no_node(&reference.target),
        };
    }

    fn index_menu(&mut self, text: &str) {
        let hits = self.matching(text);
        let Some(manual) = self.view.manual().cloned().filter(|_| !hits.is_empty()) else {
            self.message = format!("No index entries containing '{text}'");
            return;
        };
        let title = format!("Index for '{text}'");
        let short = manual.short_name();
        let mut page =
            format!("File: {short},  Node: {title}\n\nIndex entries with '{text}'\n\n* Menu:\n\n");
        for (r, _) in &hits {
            let line = r
                .line
                .map(|n| format!("  (line {n:4})"))
                .unwrap_or_default();
            page += &format!("* {:<38} {}.{line}\n", format!("{}:", r.label), r.target);
        }
        let title = format!("({short}){title}");
        let manual = Some(manual);
        self.show(
            Subject::Made {
                title,
                text: page.into_bytes(),
                manual,
            },
            0,
        );
    }
}

/// An index entry with the text that was looked up in capitals.
fn raised(label: &str, text: &str) -> String {
    let lower = label.to_lowercase();
    match lower.find(&text.to_lowercase()) {
        // A letter whose small form has another length moves the rest.
        Some(at) if lower.len() == label.len() => {
            let end = at + text.to_lowercase().len();
            match (label.get(..at), label.get(at..end), label.get(end..)) {
                (Some(a), Some(b), Some(c)) => format!("{a}{}{c}", b.to_uppercase()),
                _ => label.into(),
            }
        }
        _ => label.into(),
    }
}

fn first(pattern: &Regex, page: &Page, from: usize) -> Option<usize> {
    let from = from.max(page.body).min(page.text.len());
    let found = pattern.find_at_bytes(&page.text, from).ok()??;
    (found.start < page.text.len()).then_some(found.start)
}

fn last(pattern: &Regex, page: &Page, before: usize) -> Option<usize> {
    let mut found = None;
    let mut from = 0;
    while let Some(at) = first(pattern, page, from).filter(|&at| at < before) {
        found = Some(at);
        let width = bu_locale::units(&page.text[at..]).next()?.1.len();
        from = at + width;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(text: &str, width: usize) -> Vec<String> {
        let rows = layout(text.as_bytes(), width).into_iter();
        rows.map(|row| String::from_utf8(row.cells).unwrap())
            .collect()
    }

    #[test]
    fn long_lines_go_on_after_a_backslash() {
        // From the reference in a window 60 columns wide, scaled to 10.
        assert_eq!(
            rows("123456789\n1234567890\n\n", 10),
            ["123456789", "123456789\\", "0", ""]
        );
        assert_eq!(rows("1234567\ty\n", 10), ["1234567 y"]);
        assert_eq!(rows("12345678\ty\n", 10), ["12345678 \\", "        y"]);
        assert_eq!(rows("中中中中中\n", 10), ["中中中中 \\", "中"]);
        assert_eq!(rows("ctl \u{1} \u{1b} e\n", 20), ["ctl ^A ^[ e"]);
        assert_eq!(rows("", 10), [""]);
    }

    #[test]
    fn names_share_their_start() {
        assert_eq!(common(&["Black", "blue"]), "Bl");
        assert_eq!(common(&["Green"]), "Green");
        assert_eq!(common(&["éa", "èb"]), "");
        assert_eq!(common(&[]), "");
    }

    #[test]
    fn a_match_in_an_entry_is_in_capitals() {
        assert_eq!(raised("water, boiling", "Boil"), "water, BOILing");
        assert_eq!(raised("ẞ boil", "x"), "ẞ boil");
    }

    /// Manuals in a directory of their own, and keys pressed in the reader.
    struct Desk {
        folder: std::path::PathBuf,
        library: Library,
    }

    impl Desk {
        fn new(name: &str, manual: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("info-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("m.info"), manual).unwrap();
            let library = Library::new(&[folder.as_os_str()], Some("/nonexistent".as_ref()));
            Self { folder, library }
        }

        fn open(&self, node: &str, rows: usize, vi: bool) -> Reader<'_> {
            let place = self.library.go(&format!("(m){node}"), None).unwrap();
            Reader::new(&self.library, &[place], (rows, 60), vi)
        }
    }

    impl Drop for Desk {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.folder);
        }
    }

    /// Press a key, and give the cursor, the node, and the place in it.
    fn press(reader: &mut Reader, key: Key) -> String {
        reader.message.clear();
        reader.act(command(Prefix::None, &key, reader.vi).unwrap());
        let (lines, row, column) = reader.draw();
        let mode = String::from_utf8_lossy(&lines[lines.len() - 2]).into_owned();
        let node = mode.split(')').nth(1).unwrap().split(',').next().unwrap();
        let place = mode
            .split(" lines --")
            .nth(1)
            .unwrap()
            .split('-')
            .next()
            .unwrap();
        format!("{row},{column} {node} {place}")
    }

    fn numbered(count: usize) -> String {
        let lines: String = (1..count).map(|n| format!("Line {n}.\n")).collect();
        format!("x\n\n\x1f\nFile: m.info,  Node: Top,  Up: (dir)\n{lines}")
    }

    const THREE: &str = "\n\x1f\nFile: m.info,  Node: One,  Next: Two\n\n1 One\n=====\n\n\
        Use it.(1)\n\n   ---------\n\n   (1) A long last line.\n\
        \x1f\nFile: m.info,  Node: Two,  Next: Three,  Prev: One\n\n2 Two\n=====\n\n\
        Fresh.\nSee *note One::.\n\
        \x1f\nFile: m.info,  Node: Three,  Prev: Two,  Up: (dir)\n\n3 Three\n=======\n\nWarm it.\n";

    // The rows and places in the next three tests are those that the reference
    // showed for nodes with these numbers of lines.
    #[test]
    fn screens_overlap_and_stop_at_the_ends() {
        let desk = Desk::new("screens", &numbered(30));
        let mut reader = desk.open("Top", 14, false);
        let space = || Key::Byte(b' ');
        assert_eq!(press(&mut reader, space()), "0,0 Top 55%");
        assert_eq!(press(&mut reader, space()), "0,0 Top Bot");
        assert_eq!(press(&mut reader, space()), "9,8 Top Bot");
        assert_eq!(reader.message, LAST);
        assert_eq!(press(&mut reader, Key::Backspace), "11,0 Top 55%");
        assert_eq!(press(&mut reader, Key::Backspace), "11,0 Top Top");
        assert_eq!(press(&mut reader, Key::Byte(b'e')), "5,8 Top Bot");
        assert_eq!(press(&mut reader, Key::Down), "5,0 Top Bot");
        assert_eq!(reader.message, LAST);
    }

    #[test]
    fn half_screens_and_lines_with_vi_keys() {
        let desk = Desk::new("half", &numbered(30));
        let mut reader = desk.open("Top", 14, true);
        for place in ["0,0 Top 33%", "0,0 Top 66%", "0,0 Top Bot", "0,0 Top Bot"] {
            assert_eq!(press(&mut reader, Key::Byte(b'd')), place);
        }
        assert_eq!(press(&mut reader, Key::Byte(b'e')), "11,8 Top Bot");
        assert_eq!(reader.message, LAST);
        for place in [
            "11,0 Top 66%",
            "11,0 Top 33%",
            "11,0 Top Top",
            "11,0 Top Top",
        ] {
            assert_eq!(press(&mut reader, Key::Byte(b'u')), place);
        }
        press(&mut reader, Key::Home);
        assert_eq!(press(&mut reader, Key::Byte(b'y')), "0,0 Top Top");
        assert_eq!(reader.message, FIRST);
    }

    #[test]
    fn lines_and_characters_go_on_to_other_nodes() {
        let desk = Desk::new("cross", THREE);
        let mut reader = desk.open("Two", 8, false);
        assert_eq!(press(&mut reader, Key::Up), "5,0 One Bot");
        assert_eq!(press(&mut reader, Key::Up), "4,0 One Bot");
        assert_eq!(press(&mut reader, Key::Byte(b'l')), "0,0 Two Top");
        assert_eq!(press(&mut reader, Key::Left), "5,24 One Bot");
        assert_eq!(press(&mut reader, Key::Right), "0,0 Two Top");

        let mut reader = desk.open("Two", 14, false);
        assert_eq!(press(&mut reader, Key::End), "6,16 Two All");
        // The column stays through the lines that do not have it.
        assert_eq!(press(&mut reader, Key::Down), "0,16 Three All");
        assert_eq!(press(&mut reader, Key::Down), "1,0 Three All");
        assert_eq!(press(&mut reader, Key::Down), "2,7 Three All");

        let mut reader = desk.open("Two", 8, true);
        let (up, down) = (|| Key::Byte(25), || Key::Byte(5));
        assert_eq!(press(&mut reader, up()), "0,0 One Bot");
        assert_eq!(press(&mut reader, up()), "1,0 One Bot");
        for place in ["0,0 Two Top", "0,0 Two Bot", "0,0 Three All"] {
            assert_eq!(press(&mut reader, down()), place);
        }
    }

    #[test]
    fn keys_depend_on_the_prefix_and_the_style() {
        let quit = Some(Command::Quit);
        for vi in [false, true] {
            assert_eq!(command(Prefix::None, &Key::Byte(b'q'), vi), quit);
            assert_eq!(command(Prefix::Control, &Key::Byte(3), vi), quit);
            assert_eq!(command(Prefix::None, &Key::Home, vi), Some(Command::Start));
            assert_eq!(command(Prefix::Meta, &Key::Up, vi), None);
        }
        let find = |prefix, byte, vi| command(prefix, &Key::Byte(byte), vi);
        assert_eq!(find(Prefix::None, b'n', false), Some(Command::Next));
        assert_eq!(find(Prefix::None, b'n', true), Some(Command::Match(true)));
        assert_eq!(
            find(Prefix::Control, b'n', false),
            Some(Command::Match(true))
        );
        assert_eq!(find(Prefix::Control, b'n', true), Some(Command::Next));
        assert_eq!(find(Prefix::Meta, b'3', true), Some(Command::Digit(3)));
        assert_eq!(find(Prefix::Colon, b'q', true), quit);
        assert_eq!(find(Prefix::Zed, b'Z', true), quit);
        assert_eq!(find(Prefix::None, b'Z', false), None);
        assert_eq!(
            unknown(Prefix::Meta, &Key::Byte(1)),
            "Unknown command (M-C-a)"
        );
    }
}
