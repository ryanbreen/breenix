//! Shared less(1) and more(1) pager. Positions pair byte offsets with wrapped rows.
//! Keys, options and prompts follow the manuals and the adjacent captures.
mod display;
mod input;
mod layout;
mod options;

use bu_bytes::ByteSlice;
use bu_regex::Regex;
use bu_screen::{Decoder, Input, Key, Prompt};
use bu_sys::signals::{SIGHUP, SIGINT};
use display::Display;
use input::{InputFile, Source};
use layout::{Layout, Position};
use options::Options;
use std::{
    io::{self, Write},
    os::{fd::AsFd, unix::ffi::OsStrExt},
    process::ExitCode,
    time::Duration,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Less,
    More,
}
impl Mode {
    fn name(self) -> &'static str {
        match self {
            Self::Less => "less",
            Self::More => "more",
        }
    }
}

struct Search {
    re: Regex,
    backwards: bool,
    more: bool,
}
impl Search {
    fn new(pattern: &[u8], backwards: bool, opt: &Options) -> io::Result<Self> {
        let icase = opt.smart
            && !pattern
                .units()
                .any(|u| u.scalar().is_some_and(char::is_uppercase));
        let re = Regex::new_bytes(
            pattern,
            bu_regex::Options {
                icase,
                extended: !opt.more,
                ..Default::default()
            },
        )
        .map_err(io::Error::other)?;
        Ok(Self {
            re,
            backwards,
            more: opt.more,
        })
    }
    fn find(
        &self,
        src: &mut Source,
        mut at: usize,
        reverse: bool,
        display: &Display,
    ) -> io::Result<Option<usize>> {
        let backwards = self.backwards ^ reverse;
        while !display.tty.stopping() && if backwards { at > 0 } else { at < src.len } {
            let (start, end) = if backwards {
                (src.prev(at, false)?, at)
            } else {
                (at, src.next(at, false)?)
            };
            if self
                .re
                .is_match_bytes(&src.text(start, end)?)
                .map_err(io::Error::other)?
            {
                // more shows two preceding lines (pattern capture).
                let mut pos = start;
                if self.more {
                    for _ in 0..2 {
                        pos = src.prev(pos, false)?;
                    }
                }
                return Ok(Some(pos));
            }
            at = if backwards { start } else { end };
        }
        Ok(None)
    }
}

enum Action {
    Quit,
    Next,
    Previous,
    Signal(i32),
}

fn page_file(opt: &Options, index: usize, mut src: Source) -> io::Result<Action> {
    let name = &opt.files[index];
    let mut display = Display::new(opt.more)?;
    let mut decoder = Decoder::default();
    let mut editor = Prompt::default();
    let mut editing = None;
    let mut search = None;
    let mut first = true;
    let mut following = opt.follow;
    let mut shift = 0usize;
    let mut top = Position::default();
    let mut skip = opt.start;
    let mut initial_pattern = opt.pattern.as_deref();
    let mut message = None;
    let mut prefix = false;
    let mut waiting_end = opt.end;
    let mut advance = 0;
    let mut changed = true;
    let mut page_size = opt.lines;
    let mut once = None;
    let mut count = 0usize;
    loop {
        let (rows, width) = display.tty.size();
        let height = once
            .or(page_size)
            .unwrap_or_else(|| rows.saturating_sub(1))
            .max(1);
        // Keep stdin responsive while monitoring a live writer. Yield to
        // key handling between blocks even on a continuously busy pipe.
        let arrived = if src.pipe || following {
            src.update()?
        } else {
            false
        };
        if arrived && (following || waiting_end || !opt.more || first || advance > 0) {
            changed = true;
        }
        if first && (src.len != 0 || src.eof) {
            while skip > 0 && top.byte < src.len {
                let end = src.next(top.byte, false)?;
                if end == src.len && !src.eof {
                    break;
                }
                top = Position::at(end);
                skip -= 1;
            }
            if let Some(pattern) = initial_pattern {
                let query = Search::new(pattern, false, opt)?;
                if let Some(found) = query.find(&mut src, top.byte, false, &display)? {
                    top = Position::at(found);
                    search = Some(query);
                    initial_pattern = None;
                } else if src.eof {
                    return Err(io::Error::other("pattern not found"));
                }
            }
        }
        let layout = Layout {
            opt,
            width,
            height,
            shift,
            highlight: search
                .as_ref()
                .filter(|_| !opt.more)
                .map(|s: &Search| &s.re),
        };
        if waiting_end || (following && arrived) {
            top = layout.last(&mut src)?;
            waiting_end = !src.eof;
        }
        if advance > 0 {
            let next = layout.page(&mut src, top, advance)?.next;
            if next.byte < src.len || src.eof {
                if next.byte < src.len || opt.more {
                    top = next;
                } else {
                    top = layout.last(&mut src)?;
                }
                advance = 0;
                changed = true;
            }
        }
        let mut page = layout.page(&mut src, top, height)?;
        let pending = (!src.eof
            && (src.len == 0
                || skip > 0
                || initial_pattern.is_some()
                || (opt.more && page.rows.len() < height && !page.pause)
                || (!opt.more && opt.quit && first && page.next.byte == src.len)))
            || advance > 0;
        if !pending && changed {
            if first && !opt.more && opt.quit && page.end && !following && opt.files.len() == 1 {
                let mut out = io::stdout().lock();
                for row in &page.rows {
                    out.write_all(row)?;
                    out.write_all(b"\r\n")?;
                }
                out.flush()?;
                return Ok(Action::Next);
            }
            let mut label = Vec::new();
            if let Some(mark) = editing {
                label.push(mark);
                label.extend_from_slice(editor.line());
            } else if let Some(msg) = message {
                label.extend_from_slice(msg);
            } else if following {
                label.extend_from_slice(b"Waiting for data... (^X or interrupt to abort)");
            } else {
                if first && name != "-" {
                    label.extend_from_slice(name.as_bytes());
                }
                if page.end {
                    if !label.is_empty() {
                        label.push(b' ');
                    }
                    label.extend_from_slice(b"(END)");
                }
                if label.is_empty() {
                    label.push(b':');
                }
            }
            display.show(opt, &src, &page, &label, editing.is_some())?;
            if opt.more && opt.quit && page.end && !page.pause {
                return Ok(Action::Next);
            }
            first = false;
            once = None;
            changed = false;
        }
        // Local latency budget matches bu-screen's signal poll bound.
        let timeout = if arrived && !src.eof {
            Duration::ZERO
        } else if !src.eof || following {
            Duration::from_millis(100)
        } else {
            Duration::MAX
        };
        let input = decoder.read(&mut display.tty, timeout)?;
        // The file can be truncated while we wait for a command. Refresh
        // both ends of the displayed page before using its offsets again.
        if !src.pipe && !following && src.update()? {
            if top.byte >= src.len {
                top = layout.last(&mut src)?;
            }
            page = layout.page(&mut src, top, height)?;
            changed = true;
        }
        let key = match input {
            Input::Key(key) => key,
            Input::Eof => return Ok(Action::Quit),
            Input::Signal(SIGINT) if !opt.more => {
                following = false;
                waiting_end = false;
                editing = None;
                editor = Prompt::default();
                display.resume()?;
                changed = true;
                continue;
            }
            Input::Signal(SIGINT) => return Ok(Action::Quit),
            Input::Signal(sig) => return Ok(Action::Signal(sig)),
            Input::Timeout => continue,
            Input::Suspend => {
                display.suspend()?;
                changed = true;
                continue;
            }
            Input::Resize => {
                changed = true;
                continue;
            }
        };
        if following {
            // less(1) F: ^X also interrupts following.
            if key == Key::Byte(24) {
                following = false;
                waiting_end = false;
                changed = true;
            }
            continue;
        }
        if message.take().is_some() && key == Key::Enter {
            changed = true;
            continue;
        }
        if prefix {
            prefix = false;
            let notice: &[u8] = match key {
                Key::Byte(b'n') if index + 1 == opt.files.len() => b"No next file  (press RETURN)",
                Key::Byte(b'p') if index == 0 => b"No previous file  (press RETURN)",
                Key::Byte(b'n') => return Ok(Action::Next),
                Key::Byte(b'p') => return Ok(Action::Previous),
                Key::Byte(b'q') => return Ok(Action::Quit),
                _ => continue,
            };
            message = Some(notice);
            if opt.more {
                display.prompt(notice)?;
            } else {
                changed = true;
            }
            continue;
        }
        let new_search = editing.is_some();
        let mut repeat = None;
        if let Some(mark) = editing {
            if key == Key::Escape || (key == Key::Backspace && editor.line().is_empty()) {
                editing = None;
                editor = Prompt::default();
                changed = true;
                continue;
            }
            if let Some(pattern) = editor.edit(key) {
                editing = None;
                if pattern.is_empty() {
                    if let Some(query) = &mut search {
                        query.backwards = mark == b'?';
                    }
                } else {
                    match Search::new(&pattern, mark == b'?', opt) {
                        Ok(query) => search = Some(query),
                        Err(_) => {
                            display.prompt(b"Invalid regular expression")?;
                            continue;
                        }
                    }
                }
                repeat = Some(false);
            } else {
                display.prompt(&[&[mark][..], editor.line()].concat())?;
                continue;
            }
        } else {
            if let Key::Byte(d @ b'0'..=b'9') = key {
                count = count.saturating_mul(10).saturating_add((d - b'0') as usize);
                continue;
            }
            let n = std::mem::take(&mut count);
            let default = |v| if n == 0 { v } else { n };
            // less(1): with a count, G addresses the same line as g.
            let key = if !opt.more && n != 0 && key == Key::Byte(b'G') {
                Key::Byte(b'g')
            } else {
                key
            };
            match key {
                Key::Byte(b'q' | b'Q') => return Ok(Action::Quit),
                Key::Byte(b':') => {
                    prefix = true;
                    continue;
                }
                Key::Byte(mark @ (b'/' | b'?')) => {
                    editing = Some(mark);
                    display.prompt(&[mark])?;
                    continue;
                }
                Key::Byte(b'n' | b'N') => repeat = Some(key == Key::Byte(b'N')),
                Key::Byte(b'g') | Key::Home => {
                    top = Position::default();
                    for _ in 1..n {
                        if top.byte >= src.len {
                            break;
                        }
                        top = Position::at(src.next(top.byte, false)?);
                    }
                    waiting_end = false;
                }
                Key::Byte(b'G' | b'F') | Key::End => {
                    waiting_end = true;
                    following = key == Key::Byte(b'F');
                }
                Key::Right => shift = shift.saturating_add(default(width.div_ceil(2))),
                Key::Left => shift = shift.saturating_sub(default(width.div_ceil(2))),
                Key::Byte(b'k' | b'y') | Key::Up => top = layout.back(&mut src, top, default(1))?,
                Key::Byte(b'u' | 21) => {
                    top = layout.back(&mut src, top, default(height.div_ceil(2)))?
                }
                Key::Byte(b'b' | 2) | Key::PageUp | Key::Backspace => {
                    top = layout.back(&mut src, top, default(height))?
                }
                Key::Byte(b' ' | b'z' | b'f' | b'd' | b'j' | b'e' | b's' | 4 | 6)
                | Key::Down
                | Key::Enter
                | Key::PageDown => {
                    if page.end && opt.more {
                        return Ok(Action::Next);
                    }
                    if key == Key::Byte(b'z') && n != 0 {
                        page_size = Some(n);
                    }
                    let lines = match key {
                        Key::Byte(b'j' | b'e') | Key::Down | Key::Enter => default(1),
                        Key::Byte(b'd' | 4) => default(height.div_ceil(2)),
                        Key::Byte(b's') if opt.more => height.saturating_add(default(1)),
                        Key::Byte(b'f') if opt.more => {
                            height.saturating_mul(default(1).saturating_add(1))
                        }
                        _ => default(height),
                    };
                    if opt.more && !matches!(key, Key::Byte(b's' | b'f')) {
                        top = page.next;
                        once = Some(lines);
                    } else if !page.end {
                        advance = lines;
                    } else {
                        continue;
                    }
                }
                Key::Byte(12) => (),
                _ if opt.hint => {
                    display.prompt(b"[Press 'h' for instructions.]")?;
                    continue;
                }
                _ => continue,
            }
        }
        if let Some(reverse) = repeat {
            if let Some(query) = &search {
                // less(1): / and ? include the visible lines. Only n and N
                // skip the target line. A wrapped bottom line is still visible.
                let start = if new_search && !opt.more {
                    if !query.backwards {
                        top.byte
                    } else if page.next.row == 0 {
                        page.next.byte
                    } else {
                        src.next(page.next.byte, false)?
                    }
                } else if query.backwards ^ reverse {
                    top.byte
                } else if opt.more {
                    page.next.byte
                } else {
                    src.next(top.byte, false)?
                };
                if let Some(pos) = query.find(&mut src, start, reverse, &display)? {
                    top = Position::at(pos);
                } else {
                    message = Some(&b"Pattern not found"[..]);
                }
            } else {
                message = Some(&b"No previous regular expression"[..]);
            }
        }
        changed = true;
    }
}

fn execute(mode: Mode) -> io::Result<u8> {
    let Some(opt) = Options::parse(mode)? else {
        return Ok(0);
    };
    let interactive = bu_sys::isatty(io::stdout().as_fd());
    if interactive {
        if let Some(term) = std::env::var_os("TERM") {
            if term
                .to_str()
                .and_then(bu_screen::entry)
                .is_none_or(|e| e.init.is_empty())
            {
                let mut err = io::stderr().lock();
                write!(err, "{}: unsupported terminal: ", mode.name())?;
                err.write_all(term.as_bytes())?;
                writeln!(err)?;
                return Ok(1);
            }
        }
        if opt.files.len() == 1 && opt.files[0] == "-" && bu_sys::isatty(io::stdin().as_fd()) {
            return Err(io::Error::other("supply a file or pipe standard input"));
        }
    }
    let mut i = 0usize;
    let mut status = 0;
    while let Some(name) = opt.files.get(i) {
        let mut input = match InputFile::open(name, opt.more) {
            Ok(file) => file,
            Err(e) => {
                let mut err = io::stderr().lock();
                err.write_all(name.as_bytes())?;
                if !opt.more && e.kind() == io::ErrorKind::IsADirectory {
                    writeln!(err, " is a directory")?;
                } else {
                    writeln!(err, ": {}", bu_diag::file_error(&e))?;
                }
                if interactive || opt.more {
                    status = 1;
                }
                i += 1;
                continue;
            }
        };
        if !interactive {
            let mut out = io::stdout().lock();
            if opt.more && opt.files.len() > 1 {
                writeln!(out, "::::::::::::::")?;
                out.write_all(name.as_bytes())?;
                writeln!(out, "\n::::::::::::::")?;
            }
            input.copy(&mut out)?;
            out.flush()?;
            i += 1;
            continue;
        }
        match page_file(&opt, i, Source::new(input)?)? {
            Action::Quit => break,
            Action::Next => i += 1,
            Action::Previous => i -= 1,
            Action::Signal(sig) => {
                if sig == SIGHUP {
                    bu_sys::process::kill(std::process::id() as i32, sig)?;
                }
                return Ok(sig as u8);
            }
        }
    }
    Ok(status)
}

pub fn run(mode: Mode) -> ExitCode {
    match execute(mode) {
        Ok(status) => ExitCode::from(status),
        Err(e) => {
            eprintln!("{}: {}", mode.name(), bu_diag::file_error(&e));
            ExitCode::FAILURE
        }
    }
}
