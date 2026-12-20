//! The shell execution environment, POSIX.1-2024 XCU 2.13.
use crate::{
    ast::{Bytes, Command},
    edit::Editing,
    input::Host,
    jobs::{Jobs, Terminal},
    parser::is_name,
    pattern::Charset,
    quote,
    script::Script,
    traps::Traps,
};
use bu_sys::{
    handlers::time_limit::TimeLimit,
    screen::poll_input,
    shell::{self as sys, Limit},
    signal::SIGINT,
};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::CString,
    io::{self, Write},
    os::fd::AsFd,
    rc::Rc,
    time::{Duration, Instant},
};

/// A transfer of control out of the current command. `Shell::status` holds
/// the exit status.
#[derive(Debug)]
pub enum Unwind {
    /// The number of loops to leave, counting the one that continues.
    Break(usize),
    Continue(usize),
    Return,
    Exit,
    /// An error that ends a script but not an interactive shell.
    Abort,
    /// The same from inside `eval` or a file, where `command` cannot stop it.
    Fatal,
    /// The user interrupted a command of an interactive shell, or a command
    /// stopped. The shell goes back to its prompt, or to the next line.
    Interrupt,
}

pub type Flow<T = ()> = Result<T, Unwind>;

#[derive(Clone, Debug, Default)]
pub struct Variable {
    pub value: Option<Bytes>,
    pub export: bool,
    pub readonly: bool,
}

/// What a function call puts back when it ends.
#[derive(Default)]
pub struct Frame {
    /// Variables that only this command has, as in `x=1 function`.
    pub given: Vec<Bytes>,
    /// What each `local` name was before.
    pub outer: Vec<(Bytes, Option<Variable>)>,
    /// The place of `getopts`, when `OPTIND` is local.
    pub getopts: Option<(Bytes, usize)>,
    /// The settings from before `local -`.
    pub options: Option<Options>,
    /// Where this call's part of `Shell::temporary` begins.
    pub temporary: usize,
}

/// Whether each of `OPTIONS` is on.
pub type Options = [bool; OPTIONS.len()];

/// Option letters, with the names `set -o` uses.
pub const OPTIONS: [(u8, &str); 15] = [
    (b'a', "allexport"),
    (b'e', "errexit"),
    (b'h', "hashall"),
    (0, "ignoreeof"),
    (b'm', "monitor"),
    (b'C', "noclobber"),
    (b'n', "noexec"),
    (b'f', "noglob"),
    (0, "nolog"),
    (b'b', "notify"),
    (b'u', "nounset"),
    (0, "pipefail"),
    (b'v', "verbose"),
    (b'x', "xtrace"),
    (0, "vi"),
];

/// Places in `OPTIONS` of the settings that change what the shell does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Opt {
    AllExport = 0,
    ErrExit = 1,
    HashAll = 2,
    IgnoreEof = 3,
    Monitor = 4,
    NoClobber = 5,
    NoExec = 6,
    NoGlob = 7,
    NoLog = 8,
    Notify = 9,
    NoUnset = 10,
    PipeFail = 11,
    Verbose = 12,
    XTrace = 13,
    Vi = 14,
}

/// A descriptor to restore. It has no copy if the number was closed.
pub struct Saved {
    pub fd: i32,
    pub copy: Option<i32>,
}

pub struct Shell {
    /// `$0`.
    pub name: Bytes,
    /// What a message names: the script, or the file that `.` reads.
    pub source: Bytes,
    pub line: usize,
    pub parameters: Vec<Bytes>,
    pub variables: HashMap<Bytes, Variable>,
    /// Environment entries that are not variables, which pass through.
    pub foreign: Vec<CString>,
    pub functions: HashMap<Bytes, Rc<Command>>,
    pub aliases: BTreeMap<Bytes, Bytes>,
    pub options: Options,
    pub status: i32,
    pub pid: u32,
    pub background: Option<i32>,
    pub jobs: Jobs,
    /// Whether this process gives each job a group. `set -m` stays on in a
    /// subshell, which does not.
    pub control: bool,
    pub terminal: Terminal,
    /// The source of the pipeline that runs, which names its job.
    pub text: Rc<[u8]>,
    pub traps: Traps,
    /// Inside a trap's action, the status from before it and the value that
    /// `returns` had.
    pub trapped: Option<(i32, usize)>,
    /// What a signal asked for while the shell read a line.
    pub unwind: Option<Unwind>,
    pub editing: Editing,
    /// What the groups of the last `=~` matched, after the whole match.
    pub matches: Vec<Bytes>,
    /// The status of the last command substitution in this command.
    pub substituted: Option<i32>,
    /// Remembered command paths and their use counts.
    pub hashed: BTreeMap<Bytes, (Bytes, usize)>,
    pub saved: Vec<Saved>,
    /// The files that commands come from, the innermost last.
    pub scripts: Vec<Script>,
    /// Where in `saved` a command's own redirections start, while its
    /// assignments are traced to the standard error from before them.
    pub trace_scope: Option<usize>,
    /// `exec` without a command makes its redirections permanent.
    pub keeps_redirects: bool,
    pub loops: usize,
    /// Functions and `.` scripts, where `return` works.
    pub returns: usize,
    /// The functions that run, the innermost last.
    pub frames: Vec<Frame>,
    /// What to put back after the commands that run with assignments of their
    /// own. `local` takes the entries whose names it makes local.
    pub temporary: Vec<Option<(Bytes, Option<Variable>)>>,
    /// Whether `set -e` is ignored, as in a condition.
    pub guarded: bool,
    pub interactive: bool,
    /// Still true in an interactive shell's children, whose messages name no
    /// line.
    pub session: bool,
    /// `-c`, for the `$-` flags and the trace depth.
    pub from_string: bool,
    pub from_stdin: bool,
    pub substitutions: usize,
    /// The `OPTIND` that `getopts` left, and its place within a word.
    pub getopts: (Bytes, usize),
    stack: (usize, usize),
}

/// The address of a local variable, for the depth of the stack.
#[inline(never)]
fn stack_address() -> usize {
    let local = 0_u8;
    std::hint::black_box(&local) as *const u8 as usize
}

impl Shell {
    pub fn new(name: Bytes, parameters: Vec<Bytes>) -> Self {
        // Leave room below the deepest level for the system calls it makes.
        let stack = sys::limit(Limit::Stack)
            .ok()
            .and_then(|[soft, _]| soft)
            .map_or(8 << 20, |soft| soft.min(8 << 20)) as usize;
        let mut options = [false; OPTIONS.len()];
        options[Opt::HashAll as usize] = true;
        Self {
            source: name.clone(),
            name,
            line: 0,
            parameters,
            variables: HashMap::new(),
            foreign: Vec::new(),
            functions: HashMap::new(),
            aliases: BTreeMap::new(),
            options,
            status: 0,
            pid: std::process::id(),
            background: None,
            jobs: Jobs::default(),
            control: false,
            terminal: Terminal::default(),
            text: Rc::default(),
            traps: Traps::default(),
            trapped: None,
            unwind: None,
            editing: Editing::default(),
            matches: Vec::new(),
            substituted: None,
            hashed: BTreeMap::new(),
            saved: Vec::new(),
            scripts: Vec::new(),
            trace_scope: None,
            keeps_redirects: false,
            loops: 0,
            returns: 0,
            frames: Vec::new(),
            temporary: Vec::new(),
            guarded: false,
            interactive: false,
            session: false,
            from_string: false,
            from_stdin: false,
            substitutions: 0,
            getopts: (Vec::new(), 0),
            stack: (stack_address(), stack / 4 * 3),
        }
    }

    pub fn option(&self, option: Opt) -> bool {
        self.options[option as usize]
    }
    pub fn is_set(&self, index: usize) -> bool {
        self.options[index]
    }
    pub fn set_option(&mut self, index: usize, on: bool) {
        self.options[index] = on;
    }

    /// The value of `$-`.
    pub fn flags(&self) -> Bytes {
        let mut flags: Bytes = OPTIONS
            .iter()
            .zip(self.options)
            .filter(|((letter, _), on)| *on && *letter != 0)
            .map(|((letter, _), _)| *letter)
            .collect();
        flags.extend(self.interactive.then_some(b'i'));
        flags.sort_unstable_by_key(|letter| (letter.is_ascii_uppercase(), *letter));
        flags.extend(self.from_string.then_some(b'c'));
        flags.extend(self.from_stdin.then_some(b's'));
        flags
    }

    /// Import the environment and set the variables a shell starts with.
    pub fn start_environment(&mut self) {
        use std::os::unix::ffi::OsStringExt;
        for (name, value) in std::env::vars_os() {
            let (name, value) = (name.into_vec(), value.into_vec());
            if is_name(&name) {
                let variable = Variable {
                    value: Some(value),
                    export: true,
                    readonly: false,
                };
                self.variables.insert(name, variable);
            } else {
                self.foreign
                    .extend(CString::new([&name[..], b"=", &value].concat()));
            }
        }
        self.set_startup_variables();
    }

    /// Set the variables that a shell starts with.
    pub fn set_startup_variables(&mut self) {
        let (real, effective) = bu_sys::user_ids();
        let prompt: &[u8] = if effective == 0 { b"# " } else { b"$ " };
        self.set_default("IFS", b" \t\n");
        self.set_default("OPTIND", b"1");
        if !self.variables.contains_key(&b"PATH"[..]) {
            self.set_default("PATH", crate::builtins::STANDARD_PATH);
        }
        self.set_default("PPID", sys::parent_id().to_string().as_bytes());
        // Scripts test PS1 to see whether a user is there.
        let prompts = [("PS4", &b"+ "[..]), ("PS1", prompt), ("PS2", b"> ")];
        let count = if self.interactive { prompts.len() } else { 1 };
        for (name, value) in &prompts[..count] {
            // A raised privilege must not run text from the environment.
            if real != effective || self.value(name.as_bytes()).is_none() {
                self.set_default(name, value);
            }
        }
        // Keep an inherited PWD that names this directory without dots.
        let inherited = self.value(b"PWD").filter(|pwd| is_current(pwd));
        let pwd = inherited.or_else(|| {
            use std::os::unix::ffi::OsStringExt;
            Some(std::env::current_dir().ok()?.into_os_string().into_vec())
        });
        match pwd {
            Some(pwd) => {
                let variable = self.variable(b"PWD");
                variable.value = Some(pwd);
                variable.export = true;
            }
            None => drop(self.variables.remove(&b"PWD"[..])),
        }
    }

    fn set_default(&mut self, name: &str, value: &[u8]) {
        let variable = Variable {
            value: Some(value.to_vec()),
            ..Default::default()
        };
        self.variables.insert(name.into(), variable);
    }

    pub fn variable(&mut self, name: &[u8]) -> &mut Variable {
        self.variables.entry(name.to_vec()).or_default()
    }

    pub fn value(&self, name: &[u8]) -> Option<Bytes> {
        if name == b"LINENO" {
            return Some(self.line.to_string().into());
        }
        self.variables.get(name)?.value.clone()
    }

    /// What a character is. The only other locale here is POSIX's own,
    /// where each byte is one.
    pub fn charset(&self) -> Charset {
        let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
            .into_iter()
            .filter_map(|name| self.variables.get(name.as_bytes())?.value.as_ref())
            .find(|value| !value.is_empty());
        match locale.map(Vec::as_slice) {
            Some(b"C" | b"POSIX") => Charset::Bytes,
            _ => Charset::Utf8,
        }
    }

    /// Set a variable. An assignment to a read-only one ends a script.
    pub fn assign(&mut self, name: &[u8], value: Bytes) -> Flow {
        if !self.try_assign(name, value) {
            return Err(self.abort());
        }
        Ok(())
    }

    pub fn try_assign(&mut self, name: &[u8], value: Bytes) -> bool {
        let all = self.option(Opt::AllExport);
        if self.variables.get(name).is_some_and(|v| v.readonly) {
            self.error_about(name, "readonly variable");
            return false;
        }
        let variable = self.variable(name);
        variable.value = Some(value);
        variable.export |= all;
        if name == b"PATH" {
            self.hashed.clear();
        }
        if name == b"OPTIND" {
            // The next `getopts` starts over, even at the same number.
            self.getopts.1 = 0;
        }
        true
    }

    /// The status of an error that ends the shell.
    pub fn abort(&mut self) -> Unwind {
        // The reference reports 127 for `-c`, which here means only that a
        // command was not found.
        self.status = 1;
        Unwind::Abort
    }

    /// The exported variables as environment entries.
    pub fn environment(&self) -> Vec<CString> {
        let exported = self.variables.iter().filter_map(|(name, variable)| {
            let value = variable.value.as_ref().filter(|_| variable.export)?;
            CString::new([&name[..], b"=", value].concat()).ok()
        });
        let mut entries: Vec<_> = exported.chain(self.foreign.iter().cloned()).collect();
        entries.sort_unstable();
        entries
    }

    /// Write a message to standard error, naming the script and line.
    pub fn error(&self, message: &[u8]) {
        let mut text = self.source.clone();
        if !self.session {
            text.extend(format!(": line {}", self.line).as_bytes());
        }
        text.extend(b": ");
        text.extend(message);
        text.push(b'\n');
        self.error_text(&text);
    }

    pub fn error_text(&self, text: &[u8]) {
        // A failure of standard error itself cannot be reported there.
        let _ = write_all(2, text);
    }

    pub fn error_about(&self, subject: &[u8], reason: &str) {
        self.error(&[subject, b": ", reason.as_bytes()].concat());
    }

    /// Show a command for `set -x`, after the expanded `PS4`.
    pub fn trace(&mut self, words: &[u8]) -> Flow {
        let status = self.status;
        self.set_option(Opt::XTrace as usize, false);
        let prompt = self.value(b"PS4").unwrap_or_default();
        let prompt = self.expand_prompt(prompt);
        self.set_option(Opt::XTrace as usize, true);
        self.status = status;
        let mut text = prompt?;
        // The reference repeats the first character for each substitution.
        if let Some(&first) = text.first() {
            text.splice(0..0, std::iter::repeat_n(first, self.substitutions));
        }
        text.extend(words);
        text.push(b'\n');
        let own = self.trace_scope.and_then(|scope| self.saved.get(scope..));
        match own.and_then(|own| own.iter().find(|saved| saved.fd == 2)) {
            // As in `error_text`, a failure cannot be reported.
            Some(Saved { copy, .. }) => drop(copy.map(|copy| write_all(copy, &text))),
            None => self.error_text(&text),
        }
        Ok(())
    }

    pub fn trace_words(&mut self, words: &[Bytes]) -> Flow {
        let mut text = Vec::new();
        for (i, word) in words.iter().enumerate() {
            if i > 0 {
                text.push(b' ');
            }
            text.extend(quote::word(word));
        }
        self.trace(&text)
    }

    /// Close the shell's own descriptors, which only this process needs.
    pub fn close_own(&mut self) {
        for saved in std::mem::take(&mut self.saved) {
            if let Some(copy) = saved.copy {
                sys::close(copy);
            }
        }
        self.scripts.clear();
    }

    /// Become the copy that runs a subshell. With `muted`, the keyboard does
    /// not reach it.
    pub fn enter_child(&mut self, muted: bool) {
        // A copy of a pipe's end would keep its reader waiting.
        self.close_own();
        self.trace_scope = None;
        self.traps.enter_child(muted);
        self.interactive = false;
        self.control = false;
        self.terminal = Terminal::default();
        self.jobs.inherited = true;
        self.loops = 0;
        self.trapped = None;
    }
}

/// Whether an absolute path without dot components is the current directory.
pub fn is_current(pwd: &[u8]) -> bool {
    use std::os::unix::{ffi::OsStrExt, fs::MetadataExt};
    let path = std::path::Path::new(std::ffi::OsStr::from_bytes(pwd));
    let plain = pwd.starts_with(b"/")
        && !pwd
            .split(|&b| b == b'/')
            .any(|part| part == b"." || part == b"..");
    let id = |path| std::fs::metadata(path).map(|m| (m.dev(), m.ino())).ok();
    plain && id(path).is_some_and(|own| Some(own) == id(std::path::Path::new(".")))
}

/// The shell's number for how a child ended.
pub fn exit_status(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|signal| 128 + signal))
        .unwrap_or(1)
}

pub fn write_all(fd: i32, text: &[u8]) -> io::Result<()> {
    struct Number(i32);
    impl Write for Number {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            sys::write(self.0, bytes)
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    Number(fd).write_all(text)
}

impl Shell {
    /// Act on signals that interrupted the reading of a command. An error
    /// means that the command is not wanted any more, and `unwind` says why.
    pub fn attend(&mut self) -> io::Result<()> {
        let interrupt = self.interactive && self.traps.interrupting() == Some(SIGINT);
        if interrupt && self.traps.traps_interrupt() {
            self.error_text(b"\n");
        }
        let result = self.run_traps();
        self.unwind = match result {
            Err(unwind) => Some(unwind),
            Ok(()) => interrupt.then_some(Unwind::Interrupt),
        };
        match self.unwind {
            Some(_) => Err(io::ErrorKind::Interrupted.into()),
            None => Ok(()),
        }
    }

    /// The expanded prompt. One that cannot be expanded must not end the
    /// session.
    pub fn prompt(&mut self, first: bool) -> Bytes {
        let prompt = self.value(if first { b"PS1" } else { b"PS2" });
        let prompt = self.expand_prompt(prompt.unwrap_or_default());
        let prompt = prompt.unwrap_or_default();
        if first && prompt.contains(&b'!') {
            return self.number_prompt(&prompt);
        }
        prompt
    }

    /// Replace `!` with the number of the next command, and `!!` with `!`.
    /// POSIX lets this come after the other expansions, so that a command in
    /// the prompt can use `!`.
    fn number_prompt(&mut self, prompt: &[u8]) -> Bytes {
        self.open_history();
        let number = self.history().numbers().end.to_string();
        let mut out = Vec::new();
        let mut bytes = prompt.iter().copied().peekable();
        while let Some(b) = bytes.next() {
            if b == b'!' && bytes.next_if_eq(&b'!').is_none() {
                out.extend(number.as_bytes());
            } else {
                out.push(b);
            }
        }
        out
    }

    /// Read a line that the terminal edits, if there is one.
    fn read_plain(&mut self, first: bool) -> io::Result<Option<Bytes>> {
        let notify = first && self.notifies();
        if notify {
            self.traps.watch_children();
        }
        let mut prompts = self.interactive;
        loop {
            if prompts {
                if first {
                    self.notify();
                }
                let prompt = self.prompt(first);
                self.error_text(&prompt);
            }
            let line = read_until(b'\n', || notify || self.traps.interrupting().is_some());
            match line {
                Ok((line, _)) => return Ok((!line.is_empty()).then_some(line)),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
            self.attend()?;
            let news = if notify { self.news() } else { Bytes::new() };
            prompts = !news.is_empty();
            if prompts {
                self.error_text(&[b"\n", &news[..]].concat());
            }
        }
    }
}

impl Host for Shell {
    fn alias(&self, name: &[u8]) -> Option<Bytes> {
        self.aliases.get(name).cloned()
    }

    fn read_line(&mut self, first: bool) -> io::Result<Option<Bytes>> {
        if self.interactive && self.edits() {
            self.edit_line(first)
        } else {
            self.read_plain(first)
        }
    }

    fn read_script(&mut self) -> io::Result<Option<Bytes>> {
        self.script_line()
    }

    fn line_read(&mut self, line: &[u8]) {
        if self.option(Opt::Verbose) {
            self.error_text(line);
        }
    }

    fn is_saved(&self, lines: &[u8]) -> bool {
        let command = lines.strip_suffix(b"\n").unwrap_or(lines);
        let history = self.history();
        let mut numbers = history.numbers();
        command.contains(&b'\n') && numbers.any(|n| history.command_at(n) == Some(command))
    }

    fn warn(&mut self, line: usize, message: &[u8]) {
        let line = std::mem::replace(&mut self.line, line);
        self.error(message);
        self.line = line;
    }

    fn deep(&self) -> bool {
        self.stack.0.abs_diff(stack_address()) > self.stack.1
    }
}

/// Why a read ended.
#[derive(Clone, Copy, PartialEq)]
pub enum End {
    Delimiter,
    File,
    /// There is no room for more.
    Full,
    Time,
}

/// Read through a delimiter and report whether it was there. A command that
/// shares the descriptor gets the bytes after it. A signal ends the read if
/// `stops` says so.
pub fn read_until(delimiter: u8, stops: impl Fn() -> bool) -> io::Result<(Bytes, bool)> {
    let (line, end) = read_part(delimiter, usize::MAX, None, stops)?;
    Ok((line, end == End::Delimiter))
}

/// `read_until` with a limit in bytes and one in time. What comes after the
/// deadline stays for the next reader.
pub fn read_part(
    delimiter: u8,
    most: usize,
    deadline: Option<Instant>,
    stops: impl Fn() -> bool,
) -> io::Result<(Bytes, End)> {
    let mut line = Vec::new();
    let seekable = sys::seek_back(0, 0).is_ok();
    // Regular files need no readiness wait. In particular, Breenix procfs
    // omits POLLIN at EOF, and a duplicate has its own file position.
    let regular = deadline.is_some()
        && std::fs::File::from(sys::duplicate_owned(io::stdin().as_fd())?)
            .metadata()
            .is_ok_and(|m| m.is_file());
    let limit = deadline
        .filter(|_| !regular)
        .map(|deadline| TimeLimit::new(io::stdin().as_fd(), deadline))
        .transpose()?;
    let stops = || stops() || limit.as_ref().is_some_and(TimeLimit::interrupted);
    while line.len() < most {
        let mut buffer = [0; 512];
        let want = if seekable { buffer.len() } else { 1 };
        let want = want.min(most - line.len());
        let part = &mut buffer[..want];
        let read = if let Some(limit) = &limit {
            if limit.interrupted() {
                return Err(io::ErrorKind::Interrupted.into());
            }
            let Some(left) = limit.left() else {
                return Ok((line, End::Time));
            };
            // A trap interrupts a wait, but must not split a ready line.
            let pending = stops();
            let wait = if pending { Duration::ZERO } else { left };
            match poll_input(Some(io::stdin().as_fd()), wait) {
                // The wait can end late, with input that came after the time.
                Ok(true) if limit.left().is_some() => limit.read(part),
                Ok(false) if pending => return Err(io::ErrorKind::Interrupted.into()),
                Ok(_) => continue,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => Err(error),
            }
        } else if deadline.is_some_and(|end| Instant::now() >= end) {
            return Ok((line, End::Time));
        } else {
            sys::read(0, part)
        };
        let count = match read {
            Ok(count) => count,
            Err(error) if error.kind() == io::ErrorKind::Interrupted && !stops() => continue,
            Err(error) => return Err(error),
        };
        if count == 0 {
            return Ok((line, End::File));
        }
        let end = buffer[..count].iter().position(|&b| b == delimiter);
        if let Some(end) = end {
            line.extend(&buffer[..=end]);
            if end + 1 < count {
                sys::seek_back(0, count - end - 1)?;
            }
            return Ok((line, End::Delimiter));
        }
        line.extend(&buffer[..count]);
    }
    Ok((line, End::Full))
}
