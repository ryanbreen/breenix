//! Byte-oriented line editing for ed, ex and the visual editor.
//! Commands and addresses follow POSIX.1-2024 ed/ex. GNU ed(1) and the
//! Linux captures in the command suites specify the extra switches.
mod address;
mod buffer;
mod commands;
mod file;
mod files;
mod substitute;
#[cfg(test)]
mod tests;

pub use buffer::Buffer;
use std::io::{self, BufRead, IsTerminal, Write};

type Result<T> = std::result::Result<T, &'static str>;
const ADDRESS: &str = "Invalid address";
const MODIFIED: &str = "Warning: buffer modified";
const WRITE: &str = "Write error";
const UNKNOWN: &str = "Unknown command";

#[derive(Default)]
pub struct Options {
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
    options: Options,
    name: Vec<u8>,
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
    fn diagnose(&mut self, error: &'static str, out: &mut dyn Write) -> Result<()> {
        self.failed = true;
        self.last_error = Some(error);
        if !self.options.ex {
            writeln!(out, "?").map_err(|_| WRITE)?;
            if self.options.verbose {
                writeln!(out, "{error}").map_err(|_| WRITE)?
            }
        } else if !self.options.script {
            writeln!(out, "{error}").map_err(|_| WRITE)?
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
        let result = self.execute(line, input, out);
        if self.buffer.finish() {
            self.toggle = false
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
    pub fn run(&mut self, input: &mut dyn BufRead, out: &mut dyn Write) -> Result<()> {
        while !self.quit && !self.visual {
            if self.prompt {
                out.write_all(self.options.prompt.as_deref().unwrap_or(b"*"))
                    .map_err(|_| WRITE)?;
            }
            out.flush().map_err(|_| WRITE)?;
            let Some(line) = command_line(input)? else {
                if !self.options.ex && self.buffer.modified() && !self.warned {
                    self.diagnose(MODIFIED, out)?;
                    return Err("Unexpected end of file");
                }
                break;
            };
            if let Err(err) = self.command(&line, input, out) {
                self.diagnose(err, out)?;
                if !self.options.ex && !self.options.loose && !io::stdin().is_terminal() {
                    return Err(err);
                }
            }
        }
        Ok(())
    }
    /// Run a command-line editor. GNU ed(1) distinguishes command errors
    /// (1) from an unexpected end of input on a modified buffer (2).
    pub fn session(&mut self, file: Option<&[u8]>, initial: &[Vec<u8>]) -> u8 {
        let mut input = io::stdin().lock();
        let mut out = io::stdout().lock();
        if let Some(name) = file {
            if let Err(err) = self.open(name, &mut out) {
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
            if self.quit {
                break;
            }
            if let Err(err) = self.command(cmd, &mut input, &mut out) {
                if self.diagnose(err, &mut out).is_err() {
                    return 1;
                }
                if !self.options.ex && !self.options.loose {
                    return 1;
                }
            }
        }
        let result = self.run(&mut input, &mut out);
        if out.flush().is_err() {
            return 1;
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
