//! Shared less(1) and more(1) pager. Positions pair byte offsets with wrapped rows.
//! Keys, options and prompts follow the manuals and the adjacent captures.
#![forbid(unsafe_code)]
mod display;
mod files;
mod input;
mod keys;
mod layout;
mod options;
mod prompt;
mod search;
mod style;

use bu_screen::{Decoder, Input, Key, Prompt};
use bu_sys::signal::{SIGHUP, SIGINT};
use display::Display;
use input::{InputFile, Source};
use layout::{Layout, Position};
use options::Options;
use prompt::PromptInfo;
use search::Search;
use std::collections::BTreeMap;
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

enum Action {
    Quit,
    Next,
    Previous,
    Signal(i32),
    Status(u8),
    Examine(Vec<std::ffi::OsString>, InputFile),
    Tag(Vec<files::Address>),
    Found(usize, usize, Search),
}

#[derive(Default)]
struct Visit {
    later: bool,
    found: Option<(usize, Search)>,
}

fn open_notice(name: &std::ffi::OsStr, error: &io::Error) -> Vec<u8> {
    let mut msg = name.as_bytes().to_vec();
    if error.kind() == io::ErrorKind::IsADirectory {
        msg.extend_from_slice(b" is a directory");
    } else {
        msg.extend_from_slice(b": ");
        msg.extend_from_slice(bu_diag::file_error(error).as_bytes());
    }
    msg.extend_from_slice(b"  (press RETURN)");
    msg
}

/// Report a file that cannot be opened and move on. Writing to a pipe or a
/// file, less reports on stdout in sequence with the text, as the reference
/// does (suite cases `missing` and `directory`). more names itself on stderr.
fn report_open(
    mode: Mode,
    interactive: bool,
    name: &std::ffi::OsStr,
    error: &io::Error,
) -> io::Result<()> {
    let more = mode == Mode::More;
    let mut msg = Vec::new();
    if more {
        // util-linux more names itself, and a pipe's reader sees status 0.
        msg.extend_from_slice(mode.name().as_bytes());
        msg.extend_from_slice(b": cannot open ");
    }
    msg.extend_from_slice(name.as_bytes());
    if !more && error.kind() == io::ErrorKind::IsADirectory {
        msg.extend_from_slice(b" is a directory\n");
    } else {
        msg.extend_from_slice(b": ");
        msg.extend_from_slice(bu_diag::file_error(error).as_bytes());
        msg.push(b'\n');
    }
    if more || interactive {
        io::stderr().lock().write_all(&msg)
    } else {
        let mut out = io::stdout().lock();
        out.write_all(&msg)?;
        out.flush()
    }
}

fn page_file(
    opt: &mut Options,
    index: usize,
    mut src: Source,
    visit: &mut Visit,
    tag: Option<&files::Address>,
) -> io::Result<Action> {
    let mut display = Display::new(opt.more)?;
    let mut decoder = Decoder::default();
    let mut editor = Prompt::default();
    let mut editing = None;
    let mut search = None;
    let mut first = true;
    let startup = !visit.later || opt.all_files || opt.more;
    let mut following = startup && opt.follow;
    let mut shift = 0usize;
    let mut top = Position::default();
    let mut skip = if startup { opt.start } else { 0 };
    let mut initial_pattern = startup && opt.pattern.is_some();
    let mut message: Option<Vec<u8>> = None;
    let mut prefix = false;
    let mut waiting_end = startup && opt.end;
    let mut advance = 0;
    let mut changed = true;
    let mut page_size = opt.lines;
    let mut once = None;
    let mut count = 0usize;
    let mut pending_keys = keys::Pending::default();
    let mut pending_input = None;
    if startup {
        decoder.push(&opt.initial)
    }
    let mut header_start = 0;
    let mut body = 0;
    let mut tabs = opt.tabs.clone();
    let mut unread = None;
    let mut marks = BTreeMap::new();
    let mut mark_command = None;
    let mut search_origin = top;
    let mut modifiers = Vec::new();
    let mut history = Vec::<Vec<u8>>::new();
    let mut hist_index = 0usize;
    let mut status = false;
    let mut filename = true;
    let mut partial = true;
    let mut setup = false;
    let mut initial_target = None;
    let mut bottom_align = false;
    let mut window = opt.window;
    let mut help = false;
    loop {
        let name = &opt.files[index];
        let (rows, width) = display.tty.size();
        let full = once
            .or(page_size)
            .unwrap_or_else(|| rows.saturating_sub(1))
            .max(1);
        let header_rows = opt.header.min(full.saturating_sub(1));
        let height = full - header_rows;
        let step = window.size(rows, height).max(1);
        if following && opt.follow_name && src.rotated(name) {
            src = Source::new(InputFile::open(name, opt)?, opt)?;
            // A new descriptor already has its current size. An equal-length
            // rotation needs a redraw even when update sees no growth.
            changed = true;
            setup = false;
            waiting_end = true;
            top = Position::default();
        }
        let arrived = if src.pipe || following {
            src.update()?
        } else {
            false
        };
        // Data beyond a full page leaves the page and its prompt as they are.
        if arrived && (following || waiting_end || partial || advance > 0) {
            changed = true
        }
        if following && opt.close && src.pipe && src.eof {
            following = false;
            changed = true
        }
        if !setup && (src.len != 0 || src.eof) {
            if opt.header != 0 {
                header_start = src.line(0, opt.header_start)?;
                body = src.line(header_start, opt.header.min(full.saturating_sub(1)))?;
                top = Position::at(body);
            }
            let mut at = 0;
            for _ in 0..opt.modelines {
                if at >= src.len {
                    break;
                }
                let end = src.next(at, false)?;
                if let Some(stops) = files::modeline(&src.text(at, end)?) {
                    tabs = stops;
                    break;
                }
                at = end;
            }
            if let Some(address) = tag {
                initial_target = Some(address.locate(&mut src)?)
            }
            if let Some((pos, q)) = visit.found.take() {
                initial_target = Some(pos);
                search = Some(q)
            }
            setup = true;
        }
        if first && (src.len != 0 || src.eof) {
            while skip > 0 && top.byte < src.len {
                let end = src.next(top.byte, false)?;
                if end == src.len && !src.eof {
                    break;
                }
                top = Position::at(end);
                skip -= 1;
                if skip == 0 {
                    initial_target = Some(end)
                }
            }
            if let Some(pattern) = opt.pattern.as_deref().filter(|_| initial_pattern) {
                let mut query = Search::new(pattern, false, opt, &opt.modifiers)?;
                if let Some(found) = query.find(&mut src, top.byte, false, &display, opt)? {
                    if !query.keep {
                        initial_target = Some(found)
                    }
                    query.hit = Some(found);
                    search = Some(query);
                    initial_pattern = false;
                } else if src.eof {
                    return Err(io::Error::other("pattern not found"));
                }
            }
        }
        if let (Some(pos), Some(query)) = (initial_target, search.as_ref()) {
            shift = query.visible_shift(&mut src, pos, opt, width, shift)?;
        }
        if opt.file_size && src.eof {
            src.count_lines()?
        }
        let layout = Layout {
            opt,
            width,
            height,
            shift,
            tabs: &tabs,
            header_start,
            header_rows,
            body,
            unread,
            marks: &marks,
            highlight: search.as_ref().filter(|_| !opt.more),
        };
        if let Some(at) = initial_target.take() {
            top = layout.place(&mut src, at)?
        }
        if waiting_end || (following && arrived) {
            top = layout.last(&mut src)?;
            waiting_end = !src.eof;
        }
        if advance > 0 {
            let next = layout.page(&mut src, top, advance)?.next;
            if next.byte < src.len || src.eof {
                if next.byte < src.len || opt.more {
                    top = next
                } else {
                    top = layout.last(&mut src)?
                }
                advance = 0;
                changed = true;
            }
        }
        let mut page = layout.frame(&mut src, top)?;
        let pending = (!src.eof
            && (src.len == 0
                || skip > 0
                || initial_pattern
                || opt.file_size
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
            if !following && page.end && opt.quit_eof {
                return Ok(Action::Next);
            }
            if first {
                // The first short input scrolls up from the bottom. A jump,
                // a header or a subsequent file paints from row one.
                bottom_align = !visit.later
                    && !opt.more
                    && page.end
                    && top.byte == 0
                    && search.is_none()
                    && opt.header == 0
                    && opt.columns == 0
                    && !opt.clear;
            }
            let info = PromptInfo {
                opt,
                page: &page,
                index,
                first: filename,
                shift,
                height: full,
            };
            let mut label = if let Some(mark) = editing {
                search::edit_label(mark, &modifiers, editor.line())
            } else if let Some(msg) = &message {
                msg.clone()
            } else if help {
                opt.prompts
                    .get(&b'h')
                    .cloned()
                    .unwrap_or_else(|| b"Help (q to return)".to_vec())
            } else if status {
                let mut v = info.label(&mut src, b'=')?;
                v.extend_from_slice(b"  (press RETURN)");
                v
            } else if following {
                info.label(&mut src, b'w')?
            } else {
                info.label(&mut src, opt.style)?
            };
            if label.is_empty() {
                label.push(b':')
            }
            // Until the page fills or the input ends, the next paint is still
            // the first one.
            partial = !src.eof && page.next.byte >= src.len && (!opt.more || first);
            if !following && !partial {
                filename = false
            }
            if bottom_align && page.rows.len() < full {
                page.rows.splice(
                    0..0,
                    std::iter::repeat_n(Vec::new(), full - page.rows.len()),
                );
            }
            if help {
                page.rows = options::LESS
                    .lines()
                    .take(full)
                    .map(|s| s.as_bytes().to_vec())
                    .collect()
            }
            display.show(opt, &src, &page, &label, editing.is_some())?;
            if opt.more && opt.quit && page.end && !page.pause {
                return Ok(Action::Next);
            }
            first = partial && !opt.more;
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
        let mapped = pending_input.is_none() && !pending_keys.queue.is_empty();
        let input = if let Some(input) = pending_input.take() {
            input
        } else if let Some(key) = pending_keys.queue.pop_front() {
            Input::Key(key)
        } else {
            decoder.read(&mut display.tty, timeout)?
        };
        // The file can be truncated while we wait for a command. Refresh
        // both ends of the displayed page before using its offsets again.
        if !src.pipe && !following && src.update()? {
            if top.byte >= src.len {
                top = layout.last(&mut src)?;
            }
            page = layout.frame(&mut src, top)?;
            changed = true;
        }
        let layout = Layout {
            highlight: None,
            ..layout
        };
        let key = match input {
            Input::Key(key) => key,
            Input::Eof => return Ok(Action::Quit),
            Input::Signal(SIGINT) if opt.quit_intr => return Ok(Action::Status(2)),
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
                if opt.header > 0 {
                    body = src.line(
                        header_start,
                        opt.header.min(display.tty.size().0.saturating_sub(2)),
                    )?;
                    if top.byte < body {
                        top = Position::at(body)
                    }
                }
                changed = true;
                continue;
            }
        };

        if following {
            if key == keys::byte(opt.intr) {
                following = false;
                waiting_end = false;
                changed = true;
            }
            continue;
        }
        let key = if mapped {
            key
        } else {
            let Some(k) = opt
                .keys
                .translate(editing.is_some(), &mut pending_keys, key)
            else {
                continue;
            };
            k
        };
        if help {
            help = false;
            changed = true;
            continue;
        }
        if (message.take().is_some() || std::mem::take(&mut status)) && key == Key::Enter {
            changed = true;
            continue;
        }
        if let Some(cmd) = mark_command.take() {
            if let Key::Byte(id @ (b'a'..=b'z' | b'A'..=b'Z')) = key {
                if cmd == b'm' {
                    marks.retain(|_, at| *at != top.byte);
                    marks.insert(id, top.byte);
                } else if let Some(at) = marks.get(&id) {
                    top = Position::at(*at)
                }
            }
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
                Key::Byte(cmd @ (b'e' | b't')) if !opt.secure => {
                    editing = Some(cmd);
                    display.prompt(if cmd == b'e' { b"Examine: " } else { b"Tag: " })?;
                    continue;
                }
                _ => continue,
            };
            message = Some(notice.to_vec());
            if opt.more {
                display.prompt(notice)?
            } else {
                changed = true
            }
            continue;
        }
        let new_search = editing.is_some();
        let mut repeat = None;
        if let Some(mark) = editing {
            if key == Key::Escape || (key == Key::Backspace && editor.line().is_empty()) {
                if opt.incremental && matches!(mark, b'/' | b'?') {
                    top = search_origin;
                    search = None
                }
                editing = None;
                editor = Prompt::default();
                changed = true;
                continue;
            }
            // Only a leading control key is a less search modifier. Once
            // there is text, leave movement and kill keys to the editor.
            if !opt.more && matches!(mark, b'/' | b'?') && editor.line().is_empty() {
                if let Key::Byte(c @ (5 | 6 | 11 | 14 | 18 | 23)) = key {
                    let flag = c + 64;
                    if modifiers.contains(&flag) {
                        modifiers.retain(|&f| f != flag);
                    } else {
                        modifiers.push(flag);
                    }
                    display.prompt(&search::edit_label(mark, &modifiers, editor.line()))?;
                    continue;
                }
            }
            if opt.no_duplicates && matches!(key, Key::Up | Key::Down) {
                hist_index = if key == Key::Up {
                    hist_index.saturating_sub(1)
                } else {
                    (hist_index + 1).min(history.len())
                };
                editor = Prompt::default();
                if let Some(line) = history.get(hist_index) {
                    editor.edit(Key::Paste(line.clone()));
                }
                display.prompt(&search::edit_label(mark, &modifiers, editor.line()))?;
                continue;
            }
            if let Some(pattern) = editor.edit(key) {
                editing = None;
                if mark == b'e' {
                    let files = opt.examine(&pattern);
                    if let Some(path) = files.first() {
                        match InputFile::open(path, opt) {
                            Ok(input) => return Ok(Action::Examine(files, input)),
                            Err(e) => message = Some(open_notice(path, &e)),
                        }
                    }
                    changed = true;
                    continue;
                }
                if mark == b't' {
                    // tags replaces the file list only on a successful lookup.
                    match opt.tags(&pattern) {
                        Ok(addresses) => return Ok(Action::Tag(addresses)),
                        Err(e) => {
                            message = Some(if e.kind() == io::ErrorKind::Other {
                                b"No such tag in tags file  (press RETURN)".to_vec()
                            } else {
                                open_notice(&opt.tags, &e)
                            });
                            changed = true;
                            continue;
                        }
                    }
                }
                if opt.incremental {
                    top = search_origin
                }
                if pattern.is_empty() {
                    if let Some(query) = &mut search {
                        query.backwards = mark == b'?'
                    }
                } else {
                    if opt.no_duplicates {
                        history.retain(|s| *s != pattern);
                        history.push(pattern.clone());
                    }
                    match Search::new(&pattern, mark == b'?', opt, &modifiers) {
                        Ok(query) => search = Some(query),
                        Err(_) => {
                            display.prompt(b"Invalid regular expression")?;
                            continue;
                        }
                    }
                }
                repeat = Some(false);
            } else if opt.incremental && matches!(mark, b'/' | b'?') {
                top = search_origin;
                search = if editor.line().is_empty() {
                    None
                } else {
                    Search::new(editor.line(), mark == b'?', opt, &modifiers).ok()
                };
                if search.is_some() {
                    repeat = Some(false)
                }
            } else {
                display.prompt(&search::edit_label(mark, &modifiers, editor.line()))?;
                continue;
            }
        } else {
            if let Key::Byte(d @ b'0'..=b'9') = key {
                count = count.saturating_mul(10).saturating_add((d - b'0') as usize);
                continue;
            }
            let n = std::mem::take(&mut count);
            let default = |v| if n == 0 { v } else { n };
            let key = if !opt.more && n != 0 && key == Key::Byte(b'G') {
                Key::Byte(b'g')
            } else {
                key
            };
            match key {
                Key::Byte(b'q' | b'Q') => {
                    return Ok(if pending_keys.status == 0 {
                        Action::Quit
                    } else {
                        Action::Status(pending_keys.status)
                    })
                }
                Key::Byte(b':') => {
                    prefix = true;
                    continue;
                }
                Key::Byte(b'h') if !opt.more => help = true,
                Key::Byte(b'=') if !opt.more => status = true,
                Key::Byte(cmd @ (b'm' | b'\'')) if !opt.more => {
                    mark_command = Some(cmd);
                    continue;
                }
                Key::Byte(mark @ (b'/' | b'?')) => {
                    editing = Some(mark);
                    hist_index = history.len();
                    search_origin = top;
                    modifiers.clone_from(&opt.modifiers);
                    display.prompt(&search::edit_label(mark, &modifiers, editor.line()))?;
                    continue;
                }
                Key::Byte(b'n' | b'N') => repeat = Some(key == Key::Byte(b'N')),
                Key::Byte(b'g') | Key::Home => {
                    let at = src.line(0, n.saturating_sub(1))?;
                    top = layout.place(&mut src, at)?;
                    unread = opt.unread.then_some(at);
                    waiting_end = false;
                }
                Key::Byte(b'G' | b'F') | Key::End => {
                    waiting_end = true;
                    following = key == Key::Byte(b'F');
                    unread = None;
                }
                Key::Right | Key::Left => {
                    let amount = default(opt.shift.size(width, width.div_ceil(2)));
                    shift = if key == Key::Right {
                        shift.saturating_add(amount)
                    } else {
                        shift.saturating_sub(amount)
                    };
                }
                Key::Byte(b'k' | b'y' | b'u' | 21 | b'b' | 2)
                | Key::PageUp
                | Key::Backspace
                | Key::Up => {
                    let delta = default(match key {
                        Key::Byte(b'k' | b'y') | Key::Up => 1,
                        Key::Byte(b'u' | 21) => height.div_ceil(2),
                        _ => step,
                    });
                    if opt.back_limit.is_some_and(|n| delta > n) {
                        display.repaint()
                    }
                    let before = layout.back(&mut src, top, delta)?;
                    if before == top {
                        display.bell(opt, true)?;
                        continue;
                    }
                    top = before;
                    unread = None;
                }
                Key::Byte(b' ' | b'z' | b'f' | b'd' | b'j' | b'e' | b's' | 4 | 6)
                | Key::Down
                | Key::Enter
                | Key::PageDown => {
                    if page.end && (opt.more || opt.quit_again) {
                        return Ok(Action::Next);
                    }
                    if key == Key::Byte(b'z') && n != 0 {
                        if opt.more {
                            page_size = Some(n)
                        } else {
                            window = options::Amount::Fixed(n.min(isize::MAX as usize) as isize)
                        }
                    }
                    let lines = match key {
                        Key::Byte(b'j' | b'e') | Key::Down | Key::Enter => default(1),
                        Key::Byte(b'd' | 4) => default(height.div_ceil(2)),
                        Key::Byte(b's') if opt.more => height.saturating_add(default(1)),
                        Key::Byte(b'f') if opt.more => {
                            height.saturating_mul(default(1).saturating_add(1))
                        }
                        _ => default(step),
                    };
                    if opt.more && !matches!(key, Key::Byte(b's' | b'f')) {
                        top = page.next;
                        once = Some(lines)
                    } else if !page.end {
                        advance = lines;
                        unread = (opt.unread && (lines >= step || opt.any_unread && lines > 1))
                            .then_some(page.next.byte);
                        if opt.forward_limit.is_some_and(|n| lines > n) {
                            display.repaint()
                        }
                    } else {
                        display.bell(opt, true)?;
                        continue;
                    }
                }
                Key::Byte(12) => display.repaint(),
                Key::Byte(b'U') if !opt.more => search = None,
                _ if opt.hint => {
                    display.prompt(b"[Press 'h' for instructions.]")?;
                    continue;
                }
                _ => {
                    display.bell(opt, false)?;
                    continue;
                }
            }
        }
        if let Some(reverse) = repeat {
            if let Some(mut query) = search.take() {
                let view = search::View {
                    index,
                    top: top.byte,
                    page: &page,
                    layout: &layout,
                    display: &mut display,
                };
                let found = query.navigate(&mut src, view, new_search, reverse, |display| {
                    // Let the normal key loop handle signals and commands such as q.
                    match decoder.read(&mut display.tty, Duration::MAX)? {
                        Input::Key(Key::Enter) => Ok(true),
                        input => {
                            pending_input = Some(input);
                            Ok(false)
                        }
                    }
                })?;
                if let Some((file, pos)) = found {
                    query.hit = Some(pos);
                    if file != index {
                        return Ok(Action::Found(file, pos, query));
                    }
                    if !query.keep {
                        top = layout.place(&mut src, pos)?;
                        shift = query.visible_shift(&mut src, pos, opt, width, shift)?;
                    }
                } else if editing.is_none() && pending_input.is_none() {
                    message = Some(b"Pattern not found  (press RETURN)".to_vec())
                }
                search = Some(query);
            } else {
                message = Some(b"No previous regular expression  (press RETURN)".to_vec())
            }
        }
        bottom_align = false;
        changed = true;
    }
}

fn execute(
    mode: Mode,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> io::Result<u8> {
    let Some(mut opt) = Options::parse(mode, version, argv)? else {
        return Ok(0);
    };
    let mut addresses = if let Some(tag) = opt.tag.clone() {
        opt.tags(&tag)?
    } else {
        Vec::new()
    };
    let mut visit = Visit::default();
    let interactive = bu_sys::isatty(io::stdout().as_fd());
    if interactive {
        if let Some(term) = std::env::var_os("TERM").filter(|_| !opt.dumb) {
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
    let mut examined = None;
    while let Some(name) = opt.files.get(i) {
        let mut input = match examined
            .take()
            .map_or_else(|| InputFile::open(name, &opt), Ok)
        {
            Ok(file) => file,
            Err(e) => {
                report_open(mode, interactive, name, &e)?;
                if interactive {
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
            if let Err(e) = input.copy(&mut out) {
                // The preprocessor wrote no data and the file itself would not
                // open: report it as any other open failure (zstdless `missing`).
                let Some(input::Fallback(cause)) = e.get_ref().and_then(|x| x.downcast_ref())
                else {
                    return Err(e);
                };
                report_open(mode, interactive, name, cause)?;
            }
            out.flush()?;
            i += 1;
            continue;
        }
        if !opt.more && !opt.force && name != "-" && input.special()? {
            return Err(io::Error::other("non-regular file (use -f to open)"));
        }
        let src = Source::new(input, &opt)?;
        let action = page_file(&mut opt, i, src, &mut visit, addresses.get(i))?;
        visit.later = true;
        match action {
            Action::Status(code) => return Ok(code),
            Action::Examine(files, input) => {
                // Reuse the successful open, including any LESSOPEN child.
                examined = Some(input);
                i += 1;
                opt.files.splice(i..i, files);
                addresses.clear();
                opt.tag = None
            }
            Action::Tag(found) => {
                addresses = found;
                i = 0
            }
            Action::Found(index, at, q) => {
                visit.found = Some((at, q));
                i = index
            }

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

pub fn run_with_args(
    mode: Mode,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    match execute(mode, version, argv) {
        Ok(status) => ExitCode::from(status),
        Err(e) => match e.get_ref().and_then(|e| e.downcast_ref::<options::Usage>()) {
            Some(usage) => {
                let name = mode.name();
                let mut err = io::stderr().lock();
                let _ = write!(err, "{name}: ")
                    .and_then(|_| err.write_all(&usage.text))
                    .and_then(|_| writeln!(err))
                    .and_then(|_| match usage.hint {
                        true => writeln!(err, "Try '{name} --help' for more information."),
                        false => Ok(()),
                    });
                ExitCode::FAILURE
            }
            None => {
                bu_diag::Diagnostics(mode.name()).error(bu_diag::file_error(&e), bu_diag::FAILURE)
            }
        },
    }
}
