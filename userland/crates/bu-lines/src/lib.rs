//! Byte-oriented line editing for ed, ex and the visual editor.
//! Commands and addresses follow POSIX.1-2024 ed/ex. GNU ed(1) and the
//! Linux captures in the command suites specify the extra switches.
#![forbid(unsafe_code)]
mod address;
mod buffer;
pub mod command_line;
mod commands;
pub mod display;
mod extended;
mod file;
mod files;
mod recovery;
mod settings;
mod substitute;
#[cfg(test)]
mod tests;

use bu_screen::{InputMode, Terminal};
use bu_sys::signal::{SIGHUP, SIGINT, SIGTERM};
pub use buffer::Buffer;
use std::{
    io::{self, BufRead, BufReader, IsTerminal, Write},
    rc::Rc,
};

type Result<T> = std::result::Result<T, &'static str>;
const ADDRESS: &str = "Invalid address";
const MODIFIED: &str = "Warning: buffer modified";
pub const FILTER_FAILED: &str = "Filter failed";
const WRITE: &str = "Write error";
const UNKNOWN: &str = "Unknown command";

#[derive(Default)]
pub struct Options {
    /// The command's release, for the ex version command.
    pub version: &'static str,
    pub ex: bool,
    /// GNU ed toggles the last change and shares one cut/yank buffer.
    /// The engine normally retains multiple changes and a separate yank.
    pub ed_compat: bool,
    pub extended: bool,
    pub traditional: bool,
    pub quiet: bool,
    pub loose: bool,
    pub script: bool,
    pub restricted: bool,
    pub strip_cr: bool,
    pub unsafe_names: bool,
    pub verbose: bool,
    pub readonly: bool,
    pub prompt: Option<Vec<u8>>,
    pub window: Option<usize>,
    pub initial_address: Option<Vec<u8>>,
}

#[derive(Default)]
pub struct Editor {
    pub buffer: Buffer,
    terminal: Option<Rc<Terminal>>,
    options: Options,
    name: Vec<u8>,
    alternate: Vec<u8>,
    arguments: Vec<Vec<u8>>,
    index: usize,
    settings: settings::Settings,
    recovery: recovery::Recovery,
    maps: extended::Maps,
    last_macro: Option<u8>,
    recovering: bool,
    open_mode: bool,
    renamed: bool,
    last_pattern: Vec<u8>,
    last_sub: Option<substitute::Substitution>,
    last_shell: Vec<u8>,
    last_error: Option<&'static str>,
    prompt: bool,
    numbered: bool,
    ignore_case: bool,
    in_global: bool,
    toggle: bool,
    warned: bool,
    depth: usize,
    quit: bool,
    visual: bool,
    failed: bool,
    /// Vim's script output: the input bytes as the session consumes them.
    record: Option<std::fs::File>,
    /// The input lines ed has read from a script, when standard input is a
    /// regular file.
    script_lines: Option<Rc<LineCount>>,
}

/// Lines consumed from a reader: the newlines, and one more for a last line
/// without one.
#[derive(Default)]
struct LineCount {
    newlines: std::cell::Cell<usize>,
    partial: std::cell::Cell<bool>,
}
impl LineCount {
    fn lines(&self) -> usize {
        self.newlines.get() + usize::from(self.partial.get())
    }
}

/// Count the lines the session consumes.
struct Counter<'a, R> {
    inner: R,
    count: &'a LineCount,
}
impl<R: BufRead> io::Read for Counter<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}
impl<R: BufRead> BufRead for Counter<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }
    fn consume(&mut self, amt: usize) {
        if let Ok(bytes) = self.inner.fill_buf() {
            let bytes = &bytes[..amt.min(bytes.len())];
            let newlines = bytes.iter().filter(|&&b| b == b'\n').count();
            self.count.newlines.set(self.count.newlines.get() + newlines);
            if let Some(&last) = bytes.last() {
                self.count.partial.set(last != b'\n');
            }
        }
        self.inner.consume(amt)
    }
}

/// Whether standard input is a regular file, which GNU ed reads as a script:
/// measured, it names the script line in explained errors.
fn stdin_is_regular() -> bool {
    use std::os::fd::AsFd;
    io::stdin()
        .as_fd()
        .try_clone_to_owned()
        .map(std::fs::File::from)
        .and_then(|f| f.metadata())
        .is_ok_and(|m| m.is_file())
}

/// Copy the bytes the session consumes to the script output. A failed write
/// to the script is dropped so that the edit goes on.
struct Recorder<'a, R> {
    inner: R,
    file: &'a std::fs::File,
}
impl<R: BufRead> io::Read for Recorder<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let available = self.fill_buf()?;
        let n = available.len().min(buf.len());
        buf[..n].copy_from_slice(&available[..n]);
        self.consume(n);
        Ok(n)
    }
}
impl<R: BufRead> BufRead for Recorder<'_, R> {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        self.inner.fill_buf()
    }
    fn consume(&mut self, amt: usize) {
        if let Ok(bytes) = self.inner.fill_buf() {
            let _ = self.file.write_all(&bytes[..amt.min(bytes.len())]);
        }
        self.inner.consume(amt)
    }
}

fn read_line(input: &mut dyn BufRead) -> Result<Option<Vec<u8>>> {
    let mut line = Vec::new();
    if input
        .read_until(b'\n', &mut line)
        .map_err(|_| "Read error")?
        == 0
    {
        return Ok(None);
    }
    if line.last() == Some(&b'\n') {
        line.pop();
    }
    Ok(Some(line))
}
fn command_line(input: &mut dyn BufRead) -> Result<Option<Vec<u8>>> {
    let Some(mut line) = read_line(input)? else {
        return Ok(None);
    };
    while line.iter().rev().take_while(|&&b| b == b'\\').count() % 2 == 1 {
        line.pop();
        line.push(b'\n');
        line.extend(read_line(input)?.ok_or("Unexpected end of file")?);
    }
    Ok(Some(line))
}

impl Editor {
    pub fn new(options: Options) -> Self {
        Self {
            prompt: options.prompt.is_some(),
            options,
            ..Default::default()
        }
    }
    /// Append the bytes that line sessions read to `file` (vim's -w and -W).
    pub fn record_input(&mut self, file: std::fs::File) {
        self.record = Some(file);
    }
    fn diagnose(&mut self, error: &'static str, out: &mut dyn Write) -> Result<()> {
        self.failed = true;
        self.last_error = Some(error);
        if !self.options.ex {
            writeln!(out, "?").map_err(|_| WRITE)?;
            if self.options.verbose {
                if let Some(count) = &self.script_lines {
                    write!(out, "script, line {}: ", count.lines()).map_err(|_| WRITE)?
                }
                writeln!(out, "{error}").map_err(|_| WRITE)?
            }
        } else if !self.options.script {
            if self.flag("errorbells") {
                out.write_all(b"\x07").map_err(|_| WRITE)?;
            }
            writeln!(out, "{}", if self.flag("terse") { "?" } else { error }).map_err(|_| WRITE)?
        }
        Ok(())
    }
    /// Execute one logical command, grouping the complete global list for undo.
    pub fn command(
        &mut self,
        line: &[u8],
        input: &mut dyn BufRead,
        out: &mut dyn Write,
    ) -> Result<()> {
        let before = self.buffer.len();
        let revision = self.buffer.revision();
        let result = self.execute(line, input, out);
        if self.buffer.finish() {
            self.toggle = false
        }
        if self.options.ex
            && !self.options.script
            && result.is_ok()
            && revision != self.buffer.revision()
        {
            let changed = before.abs_diff(self.buffer.len());
            if changed > 0 && changed >= self.num("report") {
                writeln!(out, "{changed} lines changed").map_err(|_| WRITE)?;
            }
        }
        self.warned = matches!(result, Err(MODIFIED));
        result
    }
    pub fn numbered(&self) -> bool {
        self.numbered
    }
    pub fn readonly(&self) -> bool {
        self.options.readonly
    }
    pub fn done(&self) -> bool {
        self.quit
    }
    pub fn take_visual(&mut self) -> bool {
        std::mem::take(&mut self.visual)
    }
    fn interrupted(&self) -> bool {
        self.terminal.as_ref().is_some_and(|tty| tty.stopping())
    }
    fn checkpoint(&self) -> Result<()> {
        if self.interrupted() {
            return Err("Interrupted");
        }
        Ok(())
    }
    pub fn run(&mut self, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<()> {
        while !self.quit && !self.visual {
            self.checkpoint()?;
            if self.prompt {
                out.write_all(self.options.prompt.as_deref().unwrap_or(b"*"))
                    .map_err(|_| WRITE)?;
            }
            out.flush().map_err(|_| WRITE)?;
            let line = command_line(input)?;
            self.checkpoint()?;
            let Some(line) = line else {
                if !self.options.ex && self.buffer.modified() && !self.warned {
                    self.diagnose(MODIFIED, out)?;
                    return Err("Unexpected end of file");
                }
                if self.options.ex && self.buffer.modified() {
                    self.preserve()?;
                    return Err("Unexpected end of file");
                }
                break;
            };
            let previous = self.buffer.revision();
            if let Err(err) = self.command(&line, input, out) {
                self.checkpoint()?;
                self.diagnose(err, out)?;
                // A script stops at its first error even under -l, which
                // then only keeps the exit status at 0 (measured).
                let script = self.script_lines.is_some();
                if !self.options.ex
                    && (script || !self.options.loose)
                    && !io::stdin().is_terminal()
                {
                    return Err(err);
                }
            } else if self.options.ex
                && !self.options.script
                && previous != self.buffer.revision()
                && self.buffer.modified()
            {
                self.checkpoint_recovery()?;
                if self.flag("autoprint") && self.buffer.current() != 0 {
                    let row = self.buffer.current();
                    self.print(row, row, b'p', out)?;
                }
            }
        }
        Ok(())
    }
    /// Run a command-line editor. GNU ed(1) distinguishes command errors
    /// (1) from an unexpected end of input on a modified buffer (2).
    pub fn session(&mut self, file: Option<&[u8]>, initial: &[Vec<u8>]) -> u8 {
        let Ok(tty) = Terminal::open_input(InputMode::Line {
            catch_term: self.options.ex,
        }) else {
            return 1;
        };
        let tty = Rc::new(tty);
        self.terminal = Some(tty.clone());
        let mut reader = BufReader::new(tty.as_ref());
        let status = match self.record.take() {
            Some(record) => {
                let status = self.line_session(
                    file,
                    initial,
                    &mut Recorder {
                        inner: &mut reader,
                        file: &record,
                    },
                );
                self.record = Some(record);
                status
            }
            None if !self.options.ex && stdin_is_regular() => {
                let count = Rc::new(LineCount::default());
                self.script_lines = Some(count.clone());
                let mut input = Counter {
                    inner: &mut reader,
                    count: &count,
                };
                self.line_session(file, initial, &mut input)
            }
            None => self.line_session(file, initial, &mut reader),
        };
        // Release the signal actions before vi acquires the same terminal.
        self.terminal = None;
        status
    }
    fn line_session(
        &mut self,
        file: Option<&[u8]>,
        initial: &[Vec<u8>],
        input: &mut dyn BufRead,
    ) -> u8 {
        let mut out = io::stdout().lock();
        if let Some(name) = file {
            if let Err(err) = self.open(name, &mut out) {
                // Measured: GNU ed ends a script whose file it cannot open
                // with status 2, after the system error alone.
                if self.script_lines.is_some() {
                    return 2;
                }
                if !self.options.quiet && !self.options.ex {
                    let _ = diagnostic(name, err);
                }
                return 1;
            }
        }
        if let Some(address) = self.options.initial_address.take() {
            let mut rest = address.as_slice();
            self.buffer.dot = if rest.starts_with(b"?") {
                1.min(self.buffer.len())
            } else {
                self.buffer.len()
            };
            match self.address(&mut rest) {
                Ok(Some(n)) if rest.is_empty() => self.buffer.dot = n,
                Ok(None) if address.is_empty() => {}
                _ => {
                    let _ = self.diagnose(ADDRESS, &mut out);
                    return 1;
                }
            }
        }
        for cmd in initial {
            if self.quit || self.interrupted() {
                break;
            }
            if let Err(err) = self.command(cmd, input, &mut out) {
                if self.interrupted() {
                    break;
                }
                if self.diagnose(err, &mut out).is_err() {
                    return 1;
                }
                if !self.options.ex && !self.options.loose {
                    return 1;
                }
            }
        }
        let result = loop {
            let result = self.run(input, &mut out);
            let Some(tty) = &self.terminal else {
                break result;
            };
            match tty.take_signal() {
                Some(SIGHUP | SIGTERM) => return self.hangup(&mut out),
                Some(SIGINT) => {
                    // POSIX ex exits for non-terminal input. In command mode
                    // discard the unfinished line, including any tty typeahead.
                    if self.options.ex && !io::stdin().is_terminal() {
                        return 1;
                    }
                    // A disconnect can race the interrupt. Preserve the
                    // buffer if the tty can no longer accept commands.
                    if tty.discard_input().is_err() {
                        return self.hangup(&mut out);
                    }
                    self.warned = false;
                    let message: &[u8] = if self.options.ex { b"\n" } else { b"\n?\n" };
                    if out.write_all(message).is_err() {
                        return self.hangup(&mut out);
                    }
                }
                _ => break result,
            }
        };
        if out.flush().is_err() {
            return 1;
        }
        if self.script_lines.is_some() && self.options.loose {
            return 0;
        }
        if result == Err("Unexpected end of file") && !self.options.ex {
            return 2;
        }
        u8::from(result.is_err() || self.failed && !self.options.loose)
    }
}

fn diagnostic(name: &[u8], error: &str) -> io::Result<()> {
    let mut err = io::stderr().lock();
    err.write_all(name)?;
    writeln!(err, ": {error}")
}
