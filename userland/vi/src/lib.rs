//! POSIX.1-2024 vi and ex. view starts vi with the readonly option set.
//! Vim reference manual visual.txt and undo.txt define the extensions.
#![forbid(unsafe_code)]
mod display;
mod edit;
mod motion;
#[cfg(test)]
mod tests;
use bu_diag::Diagnostics;
use bu_lines::{Editor, Options};
use bu_opt::{Arg, Spec};
use bu_screen::{Decoder, Event, Input, InputMode, Key, Screen, Terminal};
use bu_sys::signal::{SIGINT, SIGQUIT};
use edit::Visual;
use std::{
    io::{self, IsTerminal, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    time::Duration,
};

const HELP: &str = "Use i to type, Escape to finish, :w to save and :q to quit.
In ex, enter line commands or type visual to start screen editing.
view starts read-only. Use :w! for an explicit write.
  -c COMMAND   run COMMAND before reading standard input
  -r           recover saved edits, or list available recovery files
  -t TAG       open the definition named by TAG
  -R           require an explicit override to write the current file
  -s           suppress prompts and notices (ex)
  -s SCRIPT    read typed keys from SCRIPT first (vi, view)
  -v           start in screen mode (ex)
  -w ROWS      set the scrolling window
  -w FILE      append typed keys to FILE
  -W FILE      write typed keys to FILE
  --help       show this guide
  --version    identify this build
";
// Vim reads -s as a script of typed keys in screen mode and as silent mode in ex.
macro_rules! options {
    ($s:expr) => {
        &[
            Spec::short_only("readonly", 'R'),
            $s,
            Spec::short_value("scriptout", 'W'),
            Spec::new("", Some('c'), Arg::Required),
            // Vim has no long spelling for -w.
            Spec::short_value("window", 'w'),
            Spec::short_only("visual", 'v'),
            Spec::short_only("recover", 'r'),
            Spec::new("tag", Some('t'), Arg::Required),
            Spec::new("help", None, Arg::Flag),
            Spec::new("version", None, Arg::Flag),
        ]
    };
}
const EX_OPTIONS: &[Spec] = options!(Spec::short_only("silent", 's'));
const VI_OPTIONS: &[Spec] = options!(Spec::short_value("scriptin", 's'));
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("vi", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &'static str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    let mut visual = name != "ex";
    let mut silent = false;
    let mut recover = false;
    let mut tag = None;
    let mut keys = Vec::new();
    let mut record = None;
    let args: Vec<_> = argv.skip(1).collect();
    let table = if name == "ex" { EX_OPTIONS } else { VI_OPTIONS };
    let parsed = match bu_opt::getopt_native(table, &args) {
        Ok(p) => p,
        Err(err) => return diag.usage_os(&err, 1),
    };
    let mut opts = Options {
        version,
        ex: true,
        readonly: name == "view",
        ..Default::default()
    };
    let mut initial = Vec::new();
    for opt in parsed.options {
        // A script file name must be its own argument, and a session records
        // to one script output: vim refuses the second before opening it.
        // Digits joined to -w still set the window.
        let script = match (opt.name, opt.value) {
            ("scriptin" | "scriptout", Some(value)) => Some(value),
            ("window", Some(value)) if !value.as_bytes().iter().all(u8::is_ascii_digit) => {
                Some(value)
            }
            _ => None,
        };
        if let Some(value) = script {
            if let Some(word) = joined(&args, value) {
                let mut reason = b"garbage after option argument: \"".to_vec();
                reason.extend_from_slice(word.as_bytes());
                reason.push(b'"');
                return diag.usage_os(std::ffi::OsStr::from_bytes(&reason), 1);
            }
            if opt.name != "scriptin" && record.is_some() {
                let letter = if opt.name == "scriptout" {
                    b"W "
                } else {
                    b"w "
                };
                let prefix = [b"Attempt to open script file again: \"-", &letter[..]].concat();
                return refuse(&prefix, value);
            }
        }
        match opt.name {
            "help" => {
                let flags = if name == "ex" {
                    "[-s|-v] "
                } else {
                    "[-s SCRIPT] "
                };
                return diag.help(
                    &format!("Usage: {name} [-rR] {flags}[-c COMMAND] [-t TAG] [-w ROWS|-w FILE] [-W FILE] [FILE ...]\n{HELP}"),
                    0,
                );
            }
            "version" => return diag.version(version, 0),
            "readonly" => opts.readonly = true,
            "silent" => silent = true,
            "scriptin" => {
                let path = opt.value.unwrap();
                match std::fs::read(path) {
                    Ok(bytes) => keys.extend(bytes),
                    Err(_) => return refuse(b"Cannot open for reading: \"", path),
                }
            }
            // Vim takes -w with digits as the window, and otherwise as a
            // script output that it appends to, where -W replaces it.
            "window" if !opt.value.unwrap().as_bytes().iter().all(u8::is_ascii_digit) => {
                let path = opt.value.unwrap();
                match std::fs::File::options()
                    .append(true)
                    .create(true)
                    .open(path)
                {
                    Ok(file) => record = Some(file),
                    Err(_) => return refuse(b"Cannot open for script output: \"", path),
                }
            }
            "scriptout" => {
                let path = opt.value.unwrap();
                match std::fs::File::create(path) {
                    Ok(file) => record = Some(file),
                    Err(_) => return refuse(b"Cannot open for script output: \"", path),
                }
            }
            "window" => {
                opts.window = opt
                    .value
                    .and_then(|s| s.to_str()?.parse().ok())
                    .filter(|&n| n > 0);
                if opts.window.is_none() {
                    return diag.error("-w requires a positive window size", 1);
                }
            }
            "" => initial.push(opt.value.unwrap().as_bytes().to_vec()),
            "visual" if name == "ex" => visual = true,
            "visual" => return diag.error("-v is an ex option", 1),
            "recover" => recover = true,
            "tag" if tag.is_none() => tag = opt.value,
            "tag" => return diag.error("Only one -t tag is allowed", 1),
            _ => unreachable!(),
        }
    }

    opts.script = silent || (!visual && !io::stdin().is_terminal());
    if !opts.script {
        opts.prompt = Some(b":".to_vec())
    }
    let mut files = parsed.operands.as_slice();
    if let Some(cmd) = files.first().and_then(|s| s.as_bytes().strip_prefix(b"+")) {
        initial.push(if cmd.is_empty() {
            b"$".to_vec()
        } else {
            cmd.to_vec()
        });
        files = &files[1..]
    }
    let script = opts.script;
    let window = opts.window;
    let mut editor = Editor::new(opts);
    if let Some(file) = &record {
        match file.try_clone() {
            Ok(copy) => editor.record_input(copy),
            Err(e) => return diag.error(bu_diag::file_error(&e), 1),
        }
    }
    if recover && files.is_empty() && tag.is_none() {
        return match editor.list_recovery(&mut io::stdout()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => diag.error(e, 1),
        };
    }
    if silent && visual {
        return diag.error("-s and -v cannot be combined", 1);
    }
    if let Err(e) = editor.initialize(&mut io::stdout()) {
        return diag.error(e, 1);
    }
    if editor.done() {
        return ExitCode::SUCCESS;
    }
    editor.arguments(
        files.iter().map(|s| s.as_bytes().to_vec()).collect(),
        recover,
    );
    if let Some(tag) = tag {
        if let Err(e) = editor.tag(tag.as_bytes(), false) {
            return diag.error(e, 1);
        }
    } else if let Some(file) = files.first() {
        let result = if recover {
            editor.recover(file.as_bytes(), true)
        } else {
            editor.open(file.as_bytes(), &mut io::sink())
        };
        if let Err(e) = result {
            return diag.operand(file, e);
        }
        if visual {
            editor.buffer.focus(1);
        }
    }
    if script {
        return editor.session(None, &initial).into();
    }
    if visual {
        if files.len() > 1 {
            if let Err(e) = writeln!(io::stdout(), "{} files to edit", files.len()) {
                return diag.error(format_args!("write error: {}", bu_diag::file_error(&e)), 1);
            }
        }
        for line in initial.drain(..) {
            if let Err(e) = editor.command(&line, &mut io::empty(), &mut io::sink()) {
                return diag.error(e, 1);
            }
            if editor.done() {
                return ExitCode::SUCCESS;
            }
        }
    }
    let mut vi = Visual::new(editor);
    while !vi.editor.done() {
        if !visual {
            let status = vi.editor.session(None, &initial);
            initial.clear();
            if !vi.editor.take_visual() {
                return status.into();
            }
            vi.sync();
        }
        let result = screen(&mut vi, window, &mut keys, record.as_ref());
        if !matches!(result, Ok(None)) && vi.editor.buffer.modified() {
            if let Err(e) = vi.editor.preserve() {
                let _ = writeln!(io::stderr(), "{e}");
            }
        }
        match result {
            Ok(Some(sig)) => {
                // Both RAII guards have restored the tty and signal actions.
                let _ = io::stderr().write_all(b"\r\n");
                if let Err(e) = bu_sys::process::kill(std::process::id() as i32, sig) {
                    return diag.error(e, 1);
                }
                return ExitCode::FAILURE;
            }
            Ok(None) => visual = false,
            Err(e) => return diag.error(e, 1),
        }
    }
    ExitCode::SUCCESS
}

// bu-lines flushes ex output before starting a shell, including read and
// write pipes. Drop the alternate screen at that boundary and retain the
// signal handlers while the child uses the original terminal settings.
type Display = Screen<io::BufWriter<io::StdoutLock<'static>>>;
struct ExOutput<'a> {
    text: Vec<u8>,
    screen: &'a mut Option<Display>,
    tty: &'a Terminal,
}

impl Write for ExOutput<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.text.write(bytes)
    }
    fn flush(&mut self) -> io::Result<()> {
        if self.screen.take().is_some() {
            self.tty.restore()?;
        }
        Ok(())
    }
}

fn enter() -> io::Result<Display> {
    let mut screen = Screen::new(io::BufWriter::new(io::stdout().lock()), false)?;
    screen.bracketed_paste(true)?;
    Ok(screen)
}

fn resume() -> io::Result<Display> {
    // The primary screen remembers its cursor across alternate-screen visits.
    io::stdout().write_all(b"\r\n")?;
    enter()
}

fn screen(
    vi: &mut Visual,
    window: Option<usize>,
    keys: &mut Vec<u8>,
    record: Option<&std::fs::File>,
) -> io::Result<Option<i32>> {
    let mut tty = Terminal::open_in(InputMode::Editor)?;
    let mut screen = Some(enter()?);
    let mut decoder = Decoder::default();
    // Keys read from a -s script come before the terminal's.
    if !keys.is_empty() {
        decoder.push(&std::mem::take(keys));
    }
    let mut previous = Vec::<Vec<u8>>::new();
    vi.line_mode = false;
    while !vi.editor.done() && !vi.line_mode {
        if let Some(active) = &mut screen {
            let (rows, cols) = tty.size();
            let (mut lines, row, col) = vi.frame(rows, cols, window);
            if vi.inserting && vi.editor.flag("slowopen") && previous.len() == lines.len() {
                for (i, line) in lines.iter_mut().enumerate() {
                    if i + 1 != row && i + 1 != rows {
                        line.clone_from(&previous[i]);
                    }
                }
            }
            if vi.editor.flag("slowopen") {
                previous.clone_from(&lines);
            } else {
                previous.clear();
            }
            if std::mem::take(&mut vi.alert) {
                active.bell();
            }
            active.draw_at(rows, cols, &lines, row, col)?;
        }
        match read_input(&mut decoder, &mut tty, record)? {
            Input::Key(_) if screen.is_none() => screen = Some(resume()?),
            Input::Key(key) => {
                let mut out = ExOutput {
                    text: Vec::new(),
                    screen: &mut screen,
                    tty: &tty,
                };
                vi.key(key, &mut out);
                if let Err(e) = vi.editor.checkpoint_recovery() {
                    vi.message = e.as_bytes().to_vec();
                }
                if vi.redraw || vi.editor.flag("redraw") {
                    if let Some(active) = &mut out.screen {
                        active.invalidate();
                    }
                    vi.redraw = false;
                }
                if vi.message == bu_lines::FILTER_FAILED.as_bytes() {
                    if let Some(line) = out.text.split(|&b| b == b'\n').find(|s| !s.is_empty()) {
                        vi.message.extend_from_slice(b": ");
                        vi.message.extend_from_slice(line);
                    }
                } else if vi.message.is_empty() && !out.text.is_empty() {
                    vi.message = out.text.trim_ascii_end().to_vec();
                }
                if screen.is_none() {
                    // POSIX vi: leave child output visible until acknowledged.
                    tty.raw()?;
                    let mut stdout = io::stdout().lock();
                    stdout.write_all(b"Press RETURN or enter a key to continue")?;
                    stdout.flush()?;
                }
            }
            Input::Signal(SIGINT | SIGQUIT) => {
                // POSIX ex Asynchronous Events. Finish text input like Escape,
                // otherwise alert and abandon the partially entered command.
                tty.raw()?;
                decoder = Decoder::default();
                if let Some(active) = &mut screen {
                    if !vi.inserting {
                        active.bell();
                    }
                    vi.key(Key::Escape, &mut io::sink());
                } else {
                    screen = Some(resume()?);
                }
            }
            Input::Signal(sig) => return Ok(Some(sig)),
            Input::Resize => {
                if let Some(active) = &mut screen {
                    active.invalidate();
                }
            }
            Input::Suspend => match &mut screen {
                Some(active) => active.suspend(&tty, true)?,
                None => tty.suspend()?,
            },
            Input::Eof => return Err(io::Error::other("terminal input closed")),
            Input::Timeout => (),
        }
    }
    Ok(None)
}

// bu_opt returns each value as a slice of argv, so a value that is part of a
// longer word was joined to its option letter. Returns that word.
fn joined<'a>(
    args: &'a [std::ffi::OsString],
    value: &std::ffi::OsStr,
) -> Option<&'a std::ffi::OsStr> {
    let value = value.as_bytes();
    args.iter().map(|word| word.as_os_str()).find(|word| {
        let bytes = word.as_bytes();
        bytes.as_ptr_range().contains(&value.as_ptr()) && !std::ptr::eq(bytes, value)
    })
}

// Vim names a script file it cannot open in the quoted form, with status 2.
fn refuse(prefix: &[u8], path: &std::ffi::OsStr) -> ExitCode {
    let mut text = prefix.to_vec();
    text.extend_from_slice(path.as_bytes());
    text.extend_from_slice(b"\"\n");
    let _ = io::stderr().write_all(&text);
    ExitCode::from(2)
}

// With -w FILE or -W FILE, each byte read from the terminal is also written
// to the script output before it is decoded. The 50 ms Escape wait matches
// Decoder::read.
fn read_input(
    decoder: &mut Decoder,
    tty: &mut Terminal,
    record: Option<&std::fs::File>,
) -> io::Result<Input> {
    let Some(mut file) = record else {
        return decoder.read(tty, Duration::MAX);
    };
    let mut expired = false;
    loop {
        if let Some(key) = decoder.take(expired) {
            return Ok(Input::Key(key));
        }
        let wait = if decoder.is_waiting() {
            Duration::from_millis(50)
        } else {
            Duration::MAX
        };
        match tty.wait(wait)? {
            Event::Key(b) => {
                file.write_all(&[b])?;
                decoder.push(&[b]);
                expired = false;
            }
            Event::Timeout => expired = true,
            Event::Resize => return Ok(Input::Resize),
            Event::Suspend => return Ok(Input::Suspend),
            Event::Signal(n) => return Ok(Input::Signal(n)),
            Event::Eof => return Ok(decoder.take(true).map_or(Input::Eof, Input::Key)),
        }
    }
}
