//! Byte-oriented editor with character movement and cell-based display.
#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use bu_screen::{Decoder, Input, Key, Screen, Terminal};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
    process::ExitCode,
    time::Duration,
};
mod buffer;
use buffer::{Buffer, Saved};
#[cfg(test)]
mod tests;
#[derive(Default)]
struct Config {
    restricted: bool,
    backup: bool,
    view: bool,
    indent: bool,
    spaces: bool,
    numbers: bool,
    constant: bool,
    tab: usize,
    noeol: bool,
    raw: bool,
    unix: bool,
    cut: bool,
    save: bool,
    smart: bool,
    hide: bool,
    wrap: bool,
    empty: bool,
}
const HELP: &str = "Usage: nano [options] [+line[,column]] [file ...]
  -B  back up before writing     -I  ignore configuration
  -E  insert spaces for Tab      -T N  set the tab width
  -i  inherit indentation        -l  number lines
  -c  show the cursor position   -S  wrap long display lines
  -R  restrict file access       -v  open for viewing
  -L  preserve a missing final newline
Ctrl+O writes, Ctrl+W searches, and Ctrl+X closes the buffer.";
fn config(
    args: &[OsString],
    restricted: bool,
    version: &str,
) -> io::Result<Option<(Config, Vec<Buffer>)>> {
    use bu_opt::{Arg::*, Spec};
    let specs = [
        Spec::new("backup", Some('B'), Flag),
        Spec::new("ignorercfiles", Some('I'), Flag),
        Spec::new("tabstospaces", Some('E'), Flag),
        Spec::new("tabsize", Some('T'), Required),
        Spec::new("autoindent", Some('i'), Flag),
        Spec::new("linenumbers", Some('l'), Flag),
        Spec::new("constantshow", Some('c'), Flag),
        Spec::new("restricted", Some('R'), Flag),
        Spec::new("view", Some('v'), Flag),
        Spec::new("nonewlines", Some('L'), Flag),
        Spec::new("noconvert", Some('N'), Flag),
        Spec::new("unix", Some('u'), Flag),
        Spec::new("cutfromcursor", Some('k'), Flag),
        Spec::new("saveonexit", Some('t'), Flag),
        Spec::new("smarthome", Some('A'), Flag),
        Spec::new("nohelp", Some('x'), Flag),
        Spec::new("nowrap", Some('w'), Flag),
        Spec::new("softwrap", Some('S'), Flag),
        Spec::new("emptyline", Some('e'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let p = bu_opt::getopt_native(&specs, args)
        .map_err(|reason| io::Error::other(Startup::Option(reason.as_bytes().to_vec())))?;
    let mut o = Config {
        restricted,
        tab: 8,
        ..Config::default()
    };
    if !p.options.iter().any(|a| a.name == "ignorercfiles") {
        if let Some(home) = env::var_os("HOME") {
            if let Ok(rc) = fs::read(PathBuf::from(home).join(".nanorc")) {
                for line in rc.split(|&c| c == 10) {
                    let mut words = line
                        .split(u8::is_ascii_whitespace)
                        .filter(|w| !w.is_empty());
                    let enabled = match words.next() {
                        Some(b"set") => true,
                        Some(b"unset") => false,
                        _ => continue,
                    };
                    match words.next() {
                        Some(b"autoindent") => o.indent = enabled,
                        Some(b"linenumbers") => o.numbers = enabled,
                        Some(b"constantshow") => o.constant = enabled,
                        Some(b"tabstospaces") => o.spaces = enabled,
                        Some(b"softwrap") => o.wrap = enabled,
                        Some(b"backup") => o.backup = enabled,
                        Some(b"nohelp") => o.hide = enabled,
                        Some(b"nonewlines") => o.noeol = enabled,
                        Some(b"tabsize") if enabled => {
                            if let Some(n) = words
                                .next()
                                .and_then(|s| std::str::from_utf8(s).ok())
                                .and_then(|s| s.parse().ok())
                                .filter(|n| (1..=10000).contains(n))
                            {
                                o.tab = n
                            }
                        }
                        _ => (),
                    }
                }
            }
        }
    }
    for a in p.options {
        match a.name {
            "backup" => o.backup = true,
            "tabstospaces" => o.spaces = true,
            "tabsize" => {
                let value = a.value.unwrap_or_default();
                o.tab = value
                    .to_str()
                    .and_then(|s| s.parse().ok())
                    .filter(|n| (1..=10000).contains(n))
                    .ok_or_else(|| io::Error::other(Startup::TabSize(value.as_bytes().to_vec())))?
            }
            "autoindent" => o.indent = true,
            "linenumbers" => o.numbers = true,
            "constantshow" => o.constant = true,
            "restricted" => o.restricted = true,
            "view" => o.view = true,
            "nonewlines" => o.noeol = true,
            "noconvert" => o.raw = true,
            "unix" => o.unix = true,
            "cutfromcursor" => o.cut = true,
            "saveonexit" => o.save = true,
            "smarthome" => o.smart = true,
            "nohelp" => o.hide = true,
            "softwrap" => o.wrap = true,
            "emptyline" => o.empty = true,
            "version" => {
                let name = if restricted { "rnano" } else { "nano" };
                writeln!(io::stdout(), "{}", bu_diag::version_line(name, version))?;
                return Ok(None);
            }
            "help" => {
                writeln!(io::stdout(), "{HELP}")?;
                return Ok(None);
            }
            _ => (),
        }
    }
    let mut buffers = Vec::new();
    let mut position = None;
    let mut query = None;
    for path in p.operands {
        if let Some(q) = path.as_bytes().strip_prefix(b"+/") {
            query = Some(q.to_vec());
            continue;
        }
        if let Some(pos) = path
            .to_str()
            .and_then(|s| s.strip_prefix('+'))
            .and_then(location)
        {
            position = Some(pos);
            continue;
        }
        let mut b = Buffer::open(path.into(), &o)?;
        if let Some((row, col)) = position.take() {
            b.goto(row, col)
        }
        if let Some(q) = query.take() {
            b.find_from(&q, false, false, 0, false);
        }
        buffers.push(b)
    }
    if buffers.is_empty() {
        buffers.push(Buffer::open(PathBuf::new(), &o)?)
    }
    Ok(Some((o, buffers)))
}
fn location(s: &str) -> Option<(usize, usize)> {
    let (row, col) = s.split_once(',').unwrap_or((s, "1"));
    Some((
        if row.is_empty() && s.starts_with(',') {
            0
        } else {
            row.parse::<usize>().ok()?.saturating_sub(1)
        },
        col.parse::<usize>().ok()?.saturating_sub(1),
    ))
}
fn display(data: &[u8], tab: usize) -> Vec<u8> {
    let mut out = vec![];
    let mut x = 0;
    for (i, u) in data.unit_indices() {
        match data[i] {
            9 => {
                let n = tab - x % tab;
                out.resize(out.len() + n, b' ');
                x += n
            }
            c @ (0..=31 | 127) => {
                out.extend([b'^', c ^ 64]);
                x += 2
            }
            _ => {
                out.extend(&data[i..i + u.width()]);
                x += u
                    .scalar()
                    .map_or(1, |c| bu_locale::wcwidth(c).max(0) as usize)
            }
        }
    }
    out
}
fn cells(data: &[u8], offset: usize, width: usize) -> Vec<u8> {
    let mut x = 0;
    let mut out = vec![];
    for (i, u) in data.unit_indices() {
        let start = x;
        x += u
            .scalar()
            .map_or(1, |c| bu_locale::wcwidth(c).max(0) as usize);
        if x > offset + width {
            break;
        }
        if start >= offset {
            out.extend(&data[i..i + u.width()])
        }
    }
    out
}
enum Mode {
    Edit,
    Write(bool),
    Read,
    Find(bool, bool),
    Replace(Option<(std::ops::Range<usize>, Sweep)>),
    Go,
    Exit,
    Overwrite(bool),
    Help,
}
/// One Replace session: the start of the first match it offered before
/// wrapping to the top, which is where the swept text begins, and whether it
/// has wrapped.
#[derive(Clone, Copy)]
struct Sweep {
    first: Option<usize>,
    wrapped: bool,
}
#[derive(Default)]
struct Shared {
    paste: Vec<u8>,
    query: Vec<u8>,
    case: bool,
    regex: bool,
}
struct Editor<'a> {
    o: &'a Config,
    b: &'a mut Buffer,
    shared: &'a mut Shared,
    mode: Mode,
    prompt: Vec<u8>,
    status: Vec<u8>,
    meta: bool,
    chain: bool,
    typing: bool,
}
impl Editor<'_> {
    fn draw(
        &mut self,
        screen: &mut Screen<impl Write>,
        rows: usize,
        cols: usize,
    ) -> io::Result<()> {
        let o = self.o;
        let b = &mut self.b;
        let mut lines = vec![vec![]; rows];
        lines[0] = b"  nano    ".to_vec();
        lines[0].extend(display(b.path.as_os_str().as_bytes(), o.tab));
        if b.dirty() {
            lines[0].extend(b" *")
        }
        if o.view {
            lines[0].extend(b" [View]")
        }
        let first = 1 + usize::from(o.empty);
        let bottom = rows - if o.hide { 1 } else { 3 };
        let height = bottom - first;
        let row = b.row();
        let margin = if o.numbers {
            (b.data.iter().filter(|&&c| c == 10).count() + 1)
                .to_string()
                .len()
                + 2
        } else {
            0
        };
        let width = cols.saturating_sub(margin).max(1);
        let x = bu_screen::columns(&display(&b.data[b.start()..b.pos], o.tab));
        let horizontal = x / width * width;
        let mut cursor = (first + 1, margin + x % width + 1);
        if row < b.top {
            b.top = row
        }
        if row >= b.top + height {
            b.top = row + 1 - height
        }
        let mut y = first;
        for (i, line) in b.data.split(|&c| c == 10).enumerate().skip(b.top) {
            if y >= bottom && i > row {
                break;
            }
            let data = display(line, o.tab);
            let parts = if o.wrap {
                bu_screen::columns(&data) / width + 1
            } else {
                1
            };
            for part in 0..parts {
                if y >= bottom {
                    if i > row || i == row && part > x / width {
                        break;
                    }
                    lines[first..bottom].rotate_left(1);
                    y -= 1;
                }
                let offset = if o.wrap {
                    part * width
                } else if i == row {
                    horizontal
                } else {
                    0
                };
                if i == row && offset == horizontal {
                    cursor.0 = y + 1
                }
                lines[y] = if o.numbers && part == 0 {
                    format!("\x1b[7m{:>margin$}\x1b[m", i + 1).into_bytes()
                } else {
                    vec![b' '; margin]
                };
                lines[y].extend(cells(&data, offset, width));
                y += 1;
            }
        }
        if !o.hide {
            lines[rows - 2] = b"^G Help   ^O Write Out   ^W Search   ^K Cut     M-U Undo".to_vec();
            lines[rows - 1] = b"^X Exit   ^R Read File   ^\\ Replace  ^U Paste   M-E Redo".to_vec();
        }
        let label = match self.mode {
            Mode::Edit => "",
            Mode::Write(_) => "File Name to Write: ",
            Mode::Read => "File to insert: ",
            Mode::Find(_, true) => "Search backwards: ",
            Mode::Find(_, false) => "Search: ",
            Mode::Replace(None) => "Replace with: ",
            Mode::Replace(Some(_)) => "Replace this instance? Y/N/All or ^C ",
            Mode::Go => "Enter line,column: ",
            Mode::Exit => "Save modified buffer? Y/N or ^C",
            Mode::Overwrite(_) if self.prompt == b.path.as_os_str().as_bytes() => {
                "File on disk has changed. Overwrite? Y/N "
            }
            Mode::Overwrite(_) => "Overwrite file? Y/N",
            Mode::Help => {
                for (slot, line) in lines[first..bottom].iter_mut().zip(HELP.lines()) {
                    *slot = line.as_bytes().to_vec()
                }
                "Press ^X to return"
            }
        };
        if !label.is_empty() {
            let mut msg = label.as_bytes().to_vec();
            msg.extend(display(&self.prompt, o.tab));
            let len = bu_screen::columns(&msg);
            lines[bottom] = cells(&msg, len.saturating_sub(cols - 1), cols);
            cursor = (bottom + 1, (len + 1).min(cols))
        } else if !self.status.is_empty() {
            lines[bottom] = self.status.clone()
        } else if o.constant {
            lines[bottom] = format!("line {}, col {}", row + 1, x + 1).into_bytes()
        }
        for line in &mut lines {
            if bu_screen::columns(line) > cols && !line.starts_with(b"\x1b[7m") {
                *line = cells(line, 0, cols)
            }
        }
        screen.draw_at(rows, cols, &lines, cursor.0, cursor.1.min(cols))
    }
    fn save(&mut self, path: PathBuf, exit: bool) -> bool {
        if self.b.changed(&path) {
            self.prompt = path.as_os_str().as_bytes().to_vec();
            self.mode = Mode::Overwrite(exit);
            return false;
        }
        self.confirmed_save(path, exit)
    }
    fn confirmed_save(&mut self, path: PathBuf, exit: bool) -> bool {
        match self.b.save(&path, self.o) {
            Ok(Saved::Replaced) => {
                self.status = "Wrote file".into();
                exit
            }
            Ok(Saved::InPlace) => {
                self.status = "Wrote file in place".into();
                exit
            }
            Err(e) => {
                self.status = save_failure(&e);
                false
            }
        }
    }
    fn write(&mut self, exit: bool) -> bool {
        self.prompt = self.b.path.as_os_str().as_bytes().to_vec();
        if !self.prompt.is_empty() && (self.o.restricted || self.o.save && exit) {
            self.save(self.b.path.clone(), exit)
        } else {
            self.mode = Mode::Write(exit);
            false
        }
    }
    /// Offer the next match from `start`, or from the top once the end is
    /// reached. After that wrap, only matches that end by the start of the
    /// first match offered before it, as the text from there on was already
    /// swept; with no such match, the sweep runs on to the end, as no text
    /// was swept before the wrap. A match that spans the starting cursor begins before it, so
    /// it is reached after the wrap.
    fn next_replacement(&mut self, start: Option<usize>, mut sweep: Sweep) {
        let s = &self.shared;
        let pos = self.b.pos;
        let mut found = start.and_then(|i| self.b.find_from(&s.query, s.regex, s.case, i, false));
        if found.is_none() && !sweep.wrapped {
            sweep.wrapped = true;
            found = self.b.find_from(&s.query, s.regex, s.case, 0, false);
        }
        if let (true, Some(first)) = (sweep.wrapped, sweep.first) {
            // A wrapped match that starts before the swept text and ends in
            // it is passed over; a later one may still end before it.
            while let Some(r) = &found {
                if r.start >= first {
                    found = None;
                } else if r.end > first {
                    let next = self.b.next();
                    found = self.b.find_from(&s.query, s.regex, s.case, next, false);
                    continue;
                }
                break;
            }
        }
        match found {
            Some(r) => {
                if !sweep.wrapped {
                    sweep.first.get_or_insert(r.start);
                }
                self.mode = Mode::Replace(Some((r, sweep)))
            }
            None => {
                self.b.pos = pos;
                self.mode = Mode::Edit;
                self.prompt.clear();
                self.status = "No more matches".into();
            }
        }
    }
    fn prompt_key(&mut self, key: Key) -> bool {
        if key == Key::Byte(3) {
            self.prompt.clear();
            self.mode = Mode::Edit;
            return false;
        }
        if matches!(self.mode, Mode::Replace(Some(_))) {
            let Key::Byte(answer) = key else { return false };
            let answer = answer.to_ascii_lowercase();
            if !matches!(answer, b'y' | b'n' | b'a') {
                return false;
            }
            while let Mode::Replace(Some((range, sweep))) = &self.mode {
                let (range, mut sweep) = (range.clone(), *sweep);
                if answer != b'n' {
                    self.b.replace(range.clone(), &self.prompt);
                    // A wrapped match ends before the swept text, which moves
                    // by the change in length.
                    if let (true, Some(first)) = (sweep.wrapped, &mut sweep.first) {
                        *first = *first - range.len() + self.prompt.len();
                    }
                } else {
                    self.b.pos = range.end;
                }
                // An empty match moves on by one character before the next search.
                let start = if !range.is_empty() {
                    Some(self.b.pos)
                } else if self.b.pos < self.b.data.len() {
                    Some(self.b.next())
                } else {
                    None
                };
                self.next_replacement(start, sweep);
                if answer != b'a' {
                    break;
                }
            }
            return false;
        }
        if matches!(self.mode, Mode::Help) {
            self.mode = Mode::Edit;
            return false;
        }
        if matches!(self.mode, Mode::Exit | Mode::Overwrite(_)) {
            match key {
                Key::Byte(b'y' | b'Y') => {
                    let mode = std::mem::replace(&mut self.mode, Mode::Edit);
                    if let Mode::Overwrite(exit) = mode {
                        let p = std::mem::take(&mut self.prompt);
                        return self.confirmed_save(OsStr::from_bytes(&p).into(), exit);
                    }
                    return self.write(true);
                }
                Key::Byte(b'n' | b'N') => {
                    if matches!(self.mode, Mode::Exit) {
                        return true;
                    }
                    self.mode = Mode::Edit;
                    self.prompt.clear();
                }
                _ => (),
            }
            return false;
        }
        match key {
            Key::Escape => self.meta = true,
            Key::Byte(c) if self.meta => {
                self.meta = false;
                match c {
                    b'c' => self.shared.case ^= true,
                    b'r' => self.shared.regex ^= true,
                    _ => (),
                }
            }
            Key::Byte(c) => self.prompt.push(c),
            Key::Paste(v) => self.prompt.extend(v),
            Key::Backspace => {
                if let Some(u) = self.prompt.units().next_back() {
                    self.prompt.truncate(self.prompt.len() - u.width())
                }
            }
            Key::Enter => {
                let text = std::mem::take(&mut self.prompt);
                let path = PathBuf::from(OsStr::from_bytes(&text));
                let s = &mut self.shared;
                match std::mem::replace(&mut self.mode, Mode::Edit) {
                    Mode::Write(exit) => {
                        if self.b.path != path && path.exists() {
                            self.mode = Mode::Overwrite(exit);
                            self.prompt = text
                        } else {
                            return self.save(path, exit);
                        }
                    }
                    Mode::Read => match fs::read(path) {
                        Ok(data) => self.b.insert(&data),
                        Err(e) => self.status = e.to_string().into_bytes(),
                    },
                    Mode::Go => {
                        if let Some((r, c)) = std::str::from_utf8(&text).ok().and_then(location) {
                            self.b.goto(r, c)
                        }
                    }
                    Mode::Find(replace, backward) => {
                        if !text.is_empty() {
                            s.query = text
                        }
                        if replace {
                            self.mode = Mode::Replace(None)
                        } else if backward {
                            let stop = self.b.pos;
                            let mut start = 0;
                            let mut before = None;
                            let mut last = None;
                            while let Some(r) =
                                self.b.find_from(&s.query, s.regex, s.case, start, false)
                            {
                                if r.start < stop {
                                    before = Some(r.start)
                                }
                                last = Some(r.start);
                                if r.start == self.b.data.len() {
                                    break;
                                }
                                start = self.b.next();
                            }
                            if let Some(pos) = before.or(last) {
                                self.b.pos = pos
                            } else {
                                self.status = "No match".into()
                            }
                        } else if self.b.search(&s.query, s.regex, s.case).is_none() {
                            self.status = "No match".into()
                        }
                    }
                    Mode::Replace(None) => {
                        self.prompt = text;
                        let sweep = Sweep {
                            first: None,
                            wrapped: false,
                        };
                        self.next_replacement(Some(self.b.pos), sweep);
                    }
                    _ => (),
                }
            }
            _ => (),
        }
        false
    }
    fn key(&mut self, k: Key, height: usize, cols: usize) -> bool {
        use Key::*;
        let continued = std::mem::replace(
            &mut self.typing,
            !self.meta && matches!(self.mode, Mode::Edit) && matches!(k, Byte(32..=255)),
        );
        if !matches!(self.mode, Mode::Edit) {
            return self.prompt_key(k);
        }
        self.status.clear();
        let b = &mut self.b;
        let o = self.o;
        let chain = std::mem::replace(&mut self.chain, k == Byte(11));
        if std::mem::take(&mut self.meta) {
            match k {
                Byte(b'u') if !o.view => b.undo(false),
                Byte(b'e') if !o.view => b.undo(true),
                Byte(b'a') => b.mark = if b.mark.is_none() { Some(b.pos) } else { None },
                Byte(b'6') => {
                    let r = selection(b, false);
                    self.shared.paste = b.data[r].to_vec();
                    b.mark = None
                }
                Byte(b'\\') => b.pos = 0,
                Byte(b'/') => b.pos = b.data.len(),
                Byte(b'w') => {
                    let s = &self.shared;
                    b.search(&s.query, s.regex, s.case);
                }
                _ => (),
            }
            return false;
        }
        match k {
            Escape => self.meta = true,
            Byte(24) | Function(2) => {
                if !b.dirty() || o.view {
                    return true;
                }
                if o.save {
                    return self.write(true);
                }
                self.mode = Mode::Exit;
            }
            Byte(7) | Function(1) => self.mode = Mode::Help,
            Byte(1) | Home => {
                let start = b.start();
                let first = start
                    + b.data[start..b.end()]
                        .iter()
                        .take_while(|c| c.is_ascii_whitespace())
                        .count();
                b.pos = if o.smart && b.pos != first {
                    first
                } else {
                    start
                }
            }
            Byte(5) | End => b.pos = b.end(),
            Byte(2) | Left => b.pos = b.prev(),
            Byte(6) | Right => b.pos = b.next(),
            Byte(16) | Up => b.vertical(-1),
            Byte(14) | Down => b.vertical(1),
            Byte(22) | PageDown => b.vertical(height as isize),
            Byte(25) | PageUp => b.vertical(-(height as isize)),
            Byte(3) => {
                self.status = format!(
                    "line {}, col {}",
                    b.row() + 1,
                    b.data[b.start()..b.pos].units().count() + 1
                )
                .into_bytes()
            }
            Byte(23) | Function(6) => self.mode = Mode::Find(false, false),
            Byte(17) => self.mode = Mode::Find(false, true),
            Modified(key, 4) if *key == Right => {
                while b.pos < b.data.len() && !b.data[b.pos].is_ascii_whitespace() {
                    b.pos = b.next()
                }
                while b.pos < b.data.len() && b.data[b.pos].is_ascii_whitespace() {
                    b.pos = b.next()
                }
            }
            Byte(31) => self.mode = Mode::Go,
            Byte(0) => b.mark = Some(b.pos),
            _ if o.view => self.status = "View mode".into(),
            Byte(15) | Function(3) => return self.write(false),
            Byte(19) => {
                if b.path.as_os_str().is_empty() {
                    return self.write(false);
                }
                let path = b.path.clone();
                return self.save(path, false);
            }
            Byte(18) if o.restricted => {
                self.status = "This function is disabled in restricted mode".into()
            }
            Byte(18) => self.mode = Mode::Read,
            Byte(28) => self.mode = Mode::Find(true, false),
            Byte(10) => b.justify(cols.saturating_sub(8).max(1)),
            Byte(11) => {
                let r = selection(b, o.cut);
                if !chain {
                    self.shared.paste.clear()
                }
                self.shared.paste.extend(&b.data[r.clone()]);
                b.replace(r, b"")
            }
            Byte(21) => b.insert(&self.shared.paste),
            Backspace if b.pos > 0 => b.replace(b.prev()..b.pos, b""),
            Delete | Byte(4) if b.pos < b.data.len() => b.replace(b.pos..b.next(), b""),
            Enter => {
                let mut text = vec![10];
                if o.indent {
                    text.extend(
                        b.data[b.start()..b.pos]
                            .iter()
                            .take_while(|c| c.is_ascii_whitespace()),
                    )
                }
                b.insert(&text)
            }
            Byte(9) if o.spaces => {
                let x = bu_screen::columns(&display(&b.data[b.start()..b.pos], o.tab));
                b.insert(&vec![b' '; o.tab - x % o.tab])
            }
            Byte(9) => b.insert(&[9]),
            Byte(c @ 32..=255) => b.type_byte(c, continued),
            Paste(text) => b.insert(&text),
            _ => (),
        }
        false
    }
}
/// The status line for a failed save, naming any kept copy of the new text.
fn save_failure(e: &io::Error) -> Vec<u8> {
    let mut status = e.to_string().into_bytes();
    if let Some(kept) = e.get_ref().and_then(|e| e.downcast_ref::<buffer::Kept>()) {
        status.extend(b"; the new text is in ");
        status.extend(kept.copy.as_os_str().as_bytes());
    }
    status
}
fn selection(b: &Buffer, cut: bool) -> std::ops::Range<usize> {
    if let Some(mark) = b.mark {
        return mark.min(b.pos)..mark.max(b.pos);
    }
    let start = if cut { b.pos } else { b.start() };
    let end = b.end();
    start..if cut && start < end {
        end
    } else {
        (end + 1).min(b.data.len())
    }
}
fn run(argv: impl Iterator<Item = OsString>, restricted: bool, version: &str) -> io::Result<()> {
    let args = argv.skip(1).collect::<Vec<_>>();
    let Some((o, mut buffers)) = config(&args, restricted, version)? else {
        return Ok(());
    };
    let mut tty = Terminal::open()?;
    // nano's PTY profile clears the output newline mapping as well as OPOST.
    use std::os::fd::AsFd;
    let stdin = io::stdin();
    if bu_sys::isatty(stdin.as_fd()) {
        let mut raw = bu_sys::terminal_attributes(stdin.as_fd())?;
        raw.c_oflag &= !bu_sys::screen::ONLCR;
        bu_sys::set_terminal_attributes(stdin.as_fd(), bu_sys::terminal::TCSANOW, &raw)?;
    }
    let mut decoder = Decoder::default();
    let mut screen = Screen::new(io::stdout().lock(), false)?;
    screen.bracketed_paste(true)?;
    let mut shared = Shared::default();
    for b in &mut buffers {
        let mut editor = Editor {
            o: &o,
            b,
            shared: &mut shared,
            mode: Mode::Edit,
            prompt: vec![],
            status: Vec::new(),
            meta: false,
            chain: false,
            typing: false,
        };
        let result = (|| -> io::Result<()> {
            loop {
                let (rows, cols) = tty.window();
                if rows >= 5 + usize::from(o.empty) && cols >= 4 {
                    editor.draw(&mut screen, rows, cols)?;
                } else {
                    screen.invalidate();
                }
                match decoder.read_distinct_lf(&mut tty, Duration::from_secs(3600))? {
                    Input::Key(k) => {
                        if editor.key(k, rows.saturating_sub(4).max(1), cols) {
                            break;
                        }
                    }
                    Input::Resize => screen.invalidate(),
                    Input::Suspend if !o.restricted => screen.suspend(&tty, false)?,
                    Input::Eof | Input::Signal(_) => {
                        return Err(io::Error::other("terminal disconnected"))
                    }
                    _ => (),
                }
            }
            Ok(())
        })();
        if let Err(error) = result {
            if editor.b.dirty() {
                editor.b.recover(&o)?;
            }
            return Err(error);
        }
    }
    Ok(())
}
/// Run nano, or rnano when `restricted`; `version` is the command's own.
/// Command-line refusals, which the reference words in the argument's own bytes.
#[derive(Debug)]
enum Startup {
    /// getopt's reason for an unknown option or a missing argument.
    Option(Vec<u8>),
    /// The value given to -T.
    TabSize(Vec<u8>),
}
impl std::fmt::Display for Startup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Startup::Option(reason) => write!(f, "{}", reason.diagnostic()),
            Startup::TabSize(value) => {
                write!(
                    f,
                    "Requested tab size \"{}\" is invalid",
                    value.diagnostic()
                )
            }
        }
    }
}
impl std::error::Error for Startup {}
pub fn entry(argv: impl Iterator<Item = OsString>, restricted: bool, version: &str) -> ExitCode {
    let argv: Vec<OsString> = argv.collect();
    let program = argv.first().cloned().unwrap_or_default();
    let Err(e) = run(argv.into_iter(), restricted, version) else {
        return ExitCode::SUCCESS;
    };
    let name = if restricted { "rnano" } else { "nano" };
    let mut err = io::stderr().lock();
    let _ = match e.get_ref().and_then(|e| e.downcast_ref::<Startup>()) {
        // nano 8.4 names the program on stderr and points to -h on stdout.
        Some(Startup::Option(reason)) => write!(err, "{name}: ")
            .and_then(|_| err.write_all(reason))
            .and_then(|_| writeln!(err))
            .and_then(|_| {
                let mut out = io::stdout().lock();
                out.write_all(b"Type '")
                    .and_then(|_| out.write_all(program.as_bytes()))
                    .and_then(|_| writeln!(out, " -h' for a list of available options."))
                    .and_then(|_| out.flush())
            }),
        Some(Startup::TabSize(value)) => err
            .write_all(b"Requested tab size \"")
            .and_then(|_| err.write_all(value))
            .and_then(|_| writeln!(err, "\" is invalid")),
        None => writeln!(err, "{name}: {e}"),
    };
    ExitCode::FAILURE
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    entry(
        argv,
        env::args_os()
            .next()
            .and_then(|p| {
                PathBuf::from(p)
                    .file_name()
                    .map(|n| n.as_bytes().starts_with(b"r"))
            })
            .unwrap_or(false),
        env!("CARGO_PKG_VERSION"),
    )
}
