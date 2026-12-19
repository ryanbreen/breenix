//! Command lines in vi mode and the command history, POSIX.1-2024 XCU sh.
use crate::{
    ast::{Bytes, Name, Op, Part},
    input::Input,
    parser::Parser,
    pattern::{self, Charset, Pattern},
    quote,
    shell::{write_all, Flow, Opt, Shell},
};
use bu_diag::{file_error, FAILURE};
use bu_lines::{
    command_line::{CommandLine, Host, Specials, Step},
    display::Display,
};
use bu_sys::{
    screen::{poll_input, DISABLED},
    set_terminal_attributes, shell as sys,
    signal::SIGINT,
    terminal::{cc, lflag, window_size, TCSADRAIN},
    terminal_attributes, Termios,
};
use std::{
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io::{self, Read, Seek, SeekFrom, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::OpenOptionsExt},
    },
    path::PathBuf,
    time::Duration,
};

/// How many commands the history keeps unless `HISTSIZE` says.
const HISTORY: usize = 500;
/// The shell reads this much of the end of the history file. A command that
/// comes back from the vi editor is no longer either.
const MOST_TEXT: u64 = 1 << 20;
/// How long the rest of a key can take after Escape.
const ESCAPE: Duration = Duration::from_millis(50);

/// The history, and the editor that uses it.
#[derive(Default)]
pub struct Editing {
    line: CommandLine,
    file: Option<PathBuf>,
    open: bool,
    /// Whether the newest command in the history is the one that runs.
    pub current: bool,
}

/// The terminal while the editor has it. The old modes come back with the
/// end of this value.
struct Raw(Termios);

impl Raw {
    /// Turn some of the local modes off.
    fn new(normal: Termios, off: u32) -> io::Result<Self> {
        let mut modes = normal;
        modes.c_lflag &= !off;
        // A carriage return still becomes a newline. Typed ahead, it can be
        // for a command that reads lines.
        if off & lflag::ICANON != 0 {
            (modes.c_cc[cc::VMIN], modes.c_cc[cc::VTIME]) = (1, 0);
        }
        set_terminal_attributes(io::stdin().as_fd(), TCSADRAIN, &modes)?;
        Ok(Self(normal))
    }

    /// The same from the modes of now. tcsetattr(3) succeeds if it can make
    /// any one of its changes, so look at the result.
    fn checked(off: u32) -> io::Result<Self> {
        let modes = || terminal_attributes(io::stdin().as_fd());
        let raw = Self::new(modes()?, off)?;
        if modes()?.c_lflag & off != 0 {
            return Err(io::Error::other("the terminal kept its modes"));
        }
        Ok(raw)
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        // If the terminal is gone, the next read says so.
        let _ = set_terminal_attributes(io::stdin().as_fd(), TCSADRAIN, &self.0);
    }
}

/// Why the editor stopped.
enum End {
    Line,
    Input,
    Signal,
    /// Other text came after the line, so the prompt is needed again.
    Moved,
    Visual(Bytes),
}

fn size() -> (usize, usize) {
    let size = window_size(io::stdin().as_fd()).unwrap_or_default();
    (size.ws_row.into(), size.ws_col.into())
}

impl Shell {
    /// Run something with some of the terminal's local modes off, but not if
    /// they stay on. A signal that ends the shell waits until the old modes
    /// are back.
    pub fn with_modes<T>(&mut self, off: u32, run: impl FnOnce(&Self) -> T) -> io::Result<T> {
        self.traps.hold();
        let raw = loop {
            match Raw::checked(off) {
                Err(error)
                    if error.kind() == io::ErrorKind::Interrupted
                        && self.traps.interrupting().is_none() => {}
                raw => break raw,
            }
        };
        let result = raw.map(|_raw| run(self));
        if let Some(number) = self.traps.let_go() {
            self.die(number);
        }
        result
    }

    /// Whether this shell edits its command lines.
    pub fn edits(&self) -> bool {
        let terminal = self.value(b"TERM").unwrap_or_default();
        self.option(Opt::Vi)
            && bu_sys::isatty_fd(0)
            && bu_sys::isatty_fd(2)
            && !matches!(&terminal[..], b"" | b"dumb")
    }

    /// Read a line with the editor.
    pub fn edit_line(&mut self, first: bool) -> io::Result<Option<Bytes>> {
        self.open_history();
        let normal = terminal_attributes(io::stdin().as_fd())?;
        let special = |index: usize| Some(normal.c_cc[index]).filter(|&b| b != DISABLED);
        let specials = Specials {
            erase: special(cc::VERASE),
            kill: special(cc::VKILL),
            eof: special(cc::VEOF),
        };
        let bytewise = self.charset() == Charset::Bytes;
        self.editing.line.start(specials, bytewise);
        let notify = first && self.notifies();
        if notify {
            self.traps.watch_children();
        }
        loop {
            if first {
                self.notify();
            }
            let prompt = self.prompt(first);
            let raw = Raw::new(normal, lflag::ICANON | lflag::ECHO | lflag::IEXTEN)?;
            let mut out = Vec::new();
            let mut display = Display::new(&prompt, size(), &mut out);
            // A prompt or a trap can use the history, but not a key.
            let mut editor = std::mem::take(&mut self.editing.line);
            let end = self.edit_until(&mut editor, &mut display, &prompt, notify, &mut out);
            self.editing.line = editor;
            let end = end?;
            let line = self.editing.line.line();
            // Keys that came at once can have outrun the drawing.
            if !matches!(end, End::Moved) {
                display.draw(line, line.len(), bytewise, &mut out);
            }
            match end {
                // The shell writes the newline itself after these two.
                End::Signal if self.traps.interrupting() == Some(SIGINT) => {
                    display.leave(&mut out);
                }
                End::Input => display.leave(&mut out),
                End::Moved => {}
                _ => display.finish(&mut out),
            }
            self.error_text(&out);
            drop(raw);
            match end {
                End::Line => return Ok(Some([self.editing.line.line(), b"\n"].concat())),
                End::Input => return Ok(None),
                End::Moved => {}
                End::Signal => self.attend()?,
                End::Visual(text) => {
                    if let Some(text) = self.edit_file(&text)? {
                        return Ok(Some([&text[..], b"\n"].concat()));
                    }
                }
            }
        }
    }

    fn edit_until(
        &mut self,
        editor: &mut CommandLine,
        display: &mut Display,
        prompt: &[u8],
        notify: bool,
        out: &mut Bytes,
    ) -> io::Result<End> {
        let bytewise = self.charset() == Charset::Bytes;
        let stdin = io::stdin();
        loop {
            loop {
                match editor.step(&mut Helper(self)) {
                    Step::More => break,
                    Step::Execute => return Ok(End::Line),
                    Step::End => return Ok(End::Input),
                    Step::Redraw => self.redraw(display, prompt, out),
                    Step::List(names) => {
                        let (line, cursor) = editor.view();
                        display.draw(&line, cursor, bytewise, out);
                        display.finish(out);
                        out.extend(columns(&names, display.size().1));
                        return Ok(End::Moved);
                    }
                    Step::Visual(text) => return Ok(End::Visual(text)),
                }
            }
            if editor.take_bell() {
                out.push(7);
            }
            let ready = |timeout| match poll_input(Some(stdin.as_fd()), timeout) {
                // The shell looks for signals before it reads.
                Err(error) if error.kind() == io::ErrorKind::Interrupted => Ok(false),
                result => result,
            };
            // Text that arrives at once is drawn at once.
            if !ready(Duration::ZERO)? {
                if size() != display.size() && size() != (0, 0) {
                    self.redraw(display, prompt, out);
                }
                let (line, cursor) = editor.view();
                display.draw(&line, cursor, bytewise, out);
                write_all(2, &std::mem::take(out))?;
                let interrupted = self.traps.interrupting().is_some();
                if editor.waits() && !interrupted && !ready(ESCAPE)? {
                    editor.expire();
                    continue;
                }
            }
            if self.traps.interrupting().is_some() {
                return Ok(End::Signal);
            }
            let mut byte = [0];
            match sys::read(0, &mut byte) {
                Ok(0) => return Ok(End::Input),
                Ok(_) => editor.push(byte[0]),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {
                    let news = if notify { self.news() } else { Bytes::new() };
                    if !news.is_empty() {
                        display.finish(out);
                        out.extend(news);
                        return Ok(End::Moved);
                    }
                }
                Err(error) => return Err(error),
            }
        }
    }

    /// Draw the last line of the prompt and the edit line again.
    fn redraw(&self, display: &mut Display, prompt: &[u8], out: &mut Bytes) {
        let last = prompt.iter().rposition(|&b| b == b'\n');
        let last = &prompt[last.map_or(0, |i| i + 1)..];
        display.clear(out);
        *display = Display::new(last, size(), out);
    }

    /// Edit commands with vi(1). Without a result, that failed.
    fn edit_file(&mut self, text: &[u8]) -> io::Result<Option<Bytes>> {
        let status = self.status;
        // The backslash keeps an alias from taking part.
        let edited = self.edit_text(b"\\command vi", b"vi", text);
        self.status = status;
        let mut text = match edited {
            Ok(Some(text)) => text,
            Ok(None) => return Ok(None),
            Err(unwind) => {
                self.unwind = Some(unwind);
                return Err(io::ErrorKind::Interrupted.into());
            }
        };
        // Only the newline that ends the file is not the user's.
        if text.ends_with(b"\n") {
            text.pop();
        }
        self.error_text(&[&text[..], b"\n"].concat());
        Ok(Some(text))
    }

    /// Let an editor command change some text. Without a result, the status
    /// is that of the failure, which a message about `subject` can explain.
    pub fn edit_text(&mut self, editor: &[u8], subject: &[u8], text: &[u8]) -> Flow<Option<Bytes>> {
        let (status, line) = (self.status, self.line);
        let fail = |shell: &mut Self, error: &io::Error| {
            shell.error_about(subject, &file_error(error));
            shell.status = FAILURE.into();
            Ok(None)
        };
        let path = match write_temporary(self.value(b"TMPDIR"), text) {
            Ok(path) => path,
            Err(error) => return fail(self, &error),
        };
        let name = quote::word(path.as_os_str().as_bytes());
        let command = [editor, b" ", &name].concat();
        let result = self.run(&mut Input::text(command, 1), "");
        self.line = line;
        let text = read_text(&path);
        // Another process can have removed it.
        let _ = fs::remove_file(&path);
        result?;
        if self.status != 0 {
            return Ok(None);
        }
        match text {
            Ok(text) => {
                self.status = status;
                Ok(Some(text))
            }
            Err(error) => fail(self, &error),
        }
    }
}

/// Write commands to a file that only this user can read.
fn write_temporary(directory: Option<Bytes>, text: &[u8]) -> io::Result<PathBuf> {
    let directory = directory.filter(|name| !name.is_empty());
    let directory = directory.unwrap_or_else(|| b"/tmp".to_vec());
    for n in 0.. {
        let name = format!("psh-{}-{n}", std::process::id());
        let path = PathBuf::from(OsStr::from_bytes(&directory)).join(name);
        let new = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path);
        match new {
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
            Ok(mut file) => {
                file.write_all(&[text, b"\n"].concat())?;
                return Ok(path);
            }
        }
    }
    Err(io::ErrorKind::AlreadyExists.into())
}

fn read_text(path: &PathBuf) -> io::Result<Bytes> {
    let mut text = Vec::new();
    File::open(path)?
        .take(MOST_TEXT + 1)
        .read_to_end(&mut text)?;
    if text.len() as u64 > MOST_TEXT {
        return Err(io::ErrorKind::FileTooLarge.into());
    }
    Ok(text)
}

/// Names in columns, sorted down each one.
fn columns(names: &[Bytes], width: usize) -> Bytes {
    let shown: Vec<_> = names.iter().map(|name| quote::word(name)).collect();
    let widths = shown.iter().map(|name| bu_screen::columns(name));
    let each = widths.max().unwrap_or(0) + 2;
    let rows = shown.len().div_ceil((width / each).max(1));
    let mut out = Vec::new();
    for row in 0..rows {
        for (i, name) in shown.iter().enumerate().skip(row).step_by(rows) {
            out.extend(name);
            if i + rows < shown.len() {
                let blanks = each - bu_screen::columns(name);
                out.extend(std::iter::repeat_n(b' ', blanks));
            }
        }
        out.push(b'\n');
    }
    out
}

// The history.

impl Shell {
    /// Put the command that was read in the history. `set -o nolog` keeps
    /// function definitions out.
    pub fn record(&mut self, entry: &[u8], function: bool) {
        // The shell does not read a NUL, and the file has a use for it.
        let entry: Bytes = entry.iter().copied().filter(|&b| b != 0).collect();
        let text = entry.strip_suffix(b"\n").unwrap_or(&entry);
        if !self.interactive || text.is_empty() || function && self.option(Opt::NoLog) {
            return;
        }
        self.open_history();
        // The command that runs does not take the place of a previous one.
        let limit = self.history_limit().saturating_add(1);
        self.editing.line.remember(text, limit);
        self.editing.current = true;
        if let Some(path) = &self.editing.file {
            let file = OpenOptions::new()
                .append(true)
                .create(true)
                .mode(0o600)
                .open(path);
            // Without a file that it can use, the history is in memory.
            if file
                .and_then(|mut file| file.write_all(&to_file(text)))
                .is_err()
            {
                self.editing.file = None;
            }
        }
    }

    /// The command that ran is a previous one now, which `HISTSIZE` counts.
    pub fn settle_history(&mut self) {
        if std::mem::take(&mut self.editing.current) {
            let limit = self.history_limit();
            self.editing.line.shorten(limit);
        }
    }

    /// Take the command that runs out of the history, as `fc` does with
    /// itself.
    pub fn forget_current(&mut self) {
        if !self.interactive || !std::mem::take(&mut self.editing.current) {
            return;
        }
        let Some(command) = self.editing.line.forget() else {
            return;
        };
        if let Some(path) = &self.editing.file {
            // If that fails, the file has one command more.
            let _ = remove_end(path, &to_file(&command));
        }
    }

    pub fn history(&self) -> &CommandLine {
        &self.editing.line
    }

    fn history_limit(&self) -> usize {
        let size = self.value(b"HISTSIZE").unwrap_or_default();
        let size = std::str::from_utf8(&size).ok();
        size.and_then(|size| size.parse().ok()).unwrap_or(HISTORY)
    }

    /// Read the history file before the first command that needs it.
    pub fn open_history(&mut self) {
        if std::mem::replace(&mut self.editing.open, true) || raised() {
            return;
        }
        let name = match (self.value(b"HISTFILE"), self.value(b"HOME")) {
            (Some(name), _) => name,
            (None, Some(home)) if !home.is_empty() => [&home[..], b"/.sh_history"].concat(),
            _ => return,
        };
        let path = PathBuf::from(OsStr::from_bytes(&name));
        let text = match fs::metadata(&path) {
            Ok(found) if found.is_file() => end_of_file(&path),
            Ok(_) => return,
            Err(_) => Ok(Vec::new()),
        };
        let limit = self.history_limit();
        for command in from_file(&text.unwrap_or_default()) {
            self.editing.line.remember(&command, limit);
        }
        // `cd` must not change which file this is. Without a name, or without
        // a directory to start from, the history is in memory.
        self.editing.file = std::path::absolute(path).ok();
    }
}

/// Whether the user of the shell is not the one that started it.
pub fn raised() -> bool {
    let (real, effective) = bu_sys::user_ids();
    real != effective || bu_sys::real_gid() != bu_sys::effective_gid()
}

/// A command as the history file has it. Each of its lines after the first
/// starts with a NUL, which the text of a command does not have.
fn to_file(command: &[u8]) -> Bytes {
    let lines: Vec<_> = command.split(|&b| b == b'\n').collect();
    [&lines.join(&b"\n\0"[..])[..], b"\n"].concat()
}

/// The commands in the text of a history file.
fn from_file(text: &[u8]) -> Vec<Bytes> {
    let mut commands: Vec<Bytes> = Vec::new();
    for line in text.split(|&b| b == b'\n') {
        if let Some(rest) = line.strip_prefix(b"\0") {
            // Without its start, a command is not whole.
            if let Some(command) = commands.last_mut() {
                command.push(b'\n');
                command.extend(rest);
            }
        } else if !line.is_empty() {
            commands.push(line.to_vec());
        }
    }
    commands
}

/// Remove text from the end of a file, unless another shell has added to it.
fn remove_end(path: &PathBuf, text: &[u8]) -> io::Result<()> {
    let mut file = OpenOptions::new().read(true).write(true).open(path)?;
    let Some(start) = file.metadata()?.len().checked_sub(text.len() as u64) else {
        return Ok(());
    };
    file.seek(SeekFrom::Start(start))?;
    let mut end = vec![0; text.len()];
    file.read_exact(&mut end)?;
    if end == text {
        file.set_len(start)?;
    }
    Ok(())
}

/// The last whole lines of a file.
fn end_of_file(path: &PathBuf) -> io::Result<Bytes> {
    let mut file = File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(MOST_TEXT);
    file.seek(SeekFrom::Start(start))?;
    let mut text = Vec::new();
    file.take(MOST_TEXT).read_to_end(&mut text)?;
    if start > 0 {
        let whole = text.iter().position(|&b| b == b'\n');
        text.drain(..whole.map_or(text.len(), |i| i + 1));
    }
    Ok(text)
}

/// The shell's part in the editor's commands.
struct Helper<'a>(&'a mut Shell);

impl Helper<'_> {
    /// Whether a word expands without running a command or writing an error.
    fn is_quiet(&self, parts: &[Part]) -> bool {
        parts.iter().all(|part| match part {
            Part::Lit(_) | Part::Quoted(_) | Part::Tilde(_) => true,
            Part::Double(parts) => self.is_quiet(parts),
            Part::Param(param) => match (&param.name, &param.op) {
                (Name::Var(name), Op::Value) => self.0.value(name).is_some(),
                _ => false,
            },
            Part::Command(_) | Part::Arith(_) => false,
        })
    }
}

impl Host for Helper<'_> {
    fn matches(&mut self, pattern: &[u8], command: &[u8]) -> bool {
        // `^` ties the pattern to the start, and it is free everywhere else.
        let anchored = pattern.strip_prefix(b"^");
        let start: &[u8] = if anchored.is_some() { b"" } else { b"*" };
        let pattern = [start, anchored.unwrap_or(pattern), b"*"].concat();
        Pattern::plain(&pattern, self.0.charset()).matches(command)
    }

    fn paths(&mut self, word: &[u8]) -> Vec<(Bytes, bool)> {
        let mut input = Input::fragment(word.to_vec(), self.0.line);
        let Some(word) = Parser::new(&mut input, self.0).whole_word() else {
            return Vec::new();
        };
        if !self.is_quiet(&word.0) {
            return Vec::new();
        }
        let Ok(text) = self.0.expand_path(&word) else {
            return Vec::new();
        };
        let found = pattern::glob(&text, self.0.charset());
        let directory = |path: &Bytes| fs::metadata(OsStr::from_bytes(path)).map(|m| m.is_dir());
        let mark = |path: Bytes| (directory(&path).unwrap_or(false), path);
        let marked = found.into_iter().map(mark);
        marked.map(|(directory, path)| (path, directory)).collect()
    }

    fn quote(&self, path: &[u8]) -> Bytes {
        quote::word(path)
    }

    fn alias(&mut self, name: &[u8]) -> Option<Bytes> {
        self.0.aliases.get(name).cloned()
    }
}
