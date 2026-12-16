//! Build bounded argument vectors while reading stdin. The child's stdin
//! belongs to it only when a separate argument file or tty was requested.
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        process::ExitStatusExt,
    },
    process::{Child, Command, ExitCode, Stdio},
};
const DIAG: Diagnostics = Diagnostics("xargs");
const HELP: &str = "Usage: xargs [OPTION]... [COMMAND [ARG]...]
Read arguments and run COMMAND (default echo) in batches.
 -0 --null                 split at NUL bytes
 -d --delimiter=BYTE       use a literal or escaped separator
 -a --arg-file=FILE        read arguments from FILE
 -E WORD, --eof[=WORD]     stop at the marker (-e alone clears it)
 -I TEXT, --replace[=TEXT] substitute one line (-i defaults to {})
 -L N, --max-lines[=N]     group logical lines (-l defaults to one)
 -n --max-args=N           group at most N arguments
 -s --max-chars=N          limit bytes including terminators
 -x --exit                 fail if the group cannot fit
 -P --max-procs=N          run N children concurrently (0 for unlimited)
    --process-slot-var=VAR export each child's slot
 -r --no-run-if-empty      skip the empty invocation
 -t --verbose              show each command
 -p --interactive          confirm each command
 -o --open-tty             give the child terminal input
    --show-limits          report argument capacity
    --help --version       show usage or version
";
const SPECS: &[Spec] = &[
    Spec::new("null", Some('0'), Arg::Flag),
    Spec::new("delimiter", Some('d'), Arg::Required),
    Spec::new("arg-file", Some('a'), Arg::Required),
    Spec::new("eof", Some('e'), Arg::Optional),
    Spec::new("E", Some('E'), Arg::Required),
    Spec::new("replace", Some('i'), Arg::Optional),
    Spec::new("I", Some('I'), Arg::Required),
    Spec::new("max-lines", Some('l'), Arg::Optional),
    Spec::new("L", Some('L'), Arg::Required),
    Spec::new("max-args", Some('n'), Arg::Required),
    Spec::new("max-chars", Some('s'), Arg::Required),
    Spec::new("exit", Some('x'), Arg::Flag),
    Spec::new("max-procs", Some('P'), Arg::Required),
    Spec::new("process-slot-var", None, Arg::Required),
    Spec::new("no-run-if-empty", Some('r'), Arg::Flag),
    Spec::new("verbose", Some('t'), Arg::Flag),
    Spec::new("interactive", Some('p'), Arg::Flag),
    Spec::new("open-tty", Some('o'), Arg::Flag),
    Spec::new("show-limits", None, Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];
#[derive(Default)]
enum Group {
    #[default]
    Auto,
    Args(usize),
    Lines(usize),
    Replace(Vec<u8>),
}
impl Group {
    fn label(&self) -> &str {
        match self {
            Self::Auto => "",
            Self::Args(_) => "--max-args",
            Self::Lines(_) => "--max-lines",
            Self::Replace(_) => "--replace",
        }
    }
}
#[derive(Default)]
struct Options {
    group: Group,
    size: usize,
    parallel: Option<usize>,
    slot: Option<OsString>,
    delim: Option<u8>,
    end: Option<Vec<u8>>,
    file: Option<OsString>,
    trace: bool,
    prompt: bool,
    tty: bool,
    strict: bool,
    skip: bool,
    cmd: Vec<OsString>,
}
fn delimiter(bytes: &[u8]) -> Result<u8, String> {
    if let [b] = bytes {
        return Ok(*b);
    }
    let mut input = bytes
        .strip_prefix(b"\\")
        .ok_or("expected one delimiter byte")?;
    let mut out = vec![];
    bu_fmt::escape::one(&mut out, &mut input, bu_fmt::escape::Mode::Format)
        .map_err(|e| e.to_string())?;
    if !input.is_empty() || out.len() != 1 {
        return Err("invalid delimiter".into());
    }
    Ok(out[0])
}
fn parse() -> Result<Result<Options, ExitCode>, String> {
    let args: Vec<_> = env::args_os().skip(1).collect();
    let parsed = bu_opt::parse(SPECS, &args, true)?;
    let env_size: usize = env::vars_os().map(|(k, v)| k.len() + v.len() + 2).sum();
    let capacity = (bu_sys::configuration::system(0)
        .ok()
        .flatten()
        .unwrap_or(524288) as usize)
        .saturating_sub(env_size + 2048);
    let mut o = Options {
        size: capacity.min(131072),
        ..Default::default()
    };
    let mut limits = false;
    for opt in parsed.options {
        let v = opt.value.unwrap_or_default();
        let number = |min| {
            v.to_str()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&n| n >= min)
                .ok_or_else(|| format!("invalid number for -{} option", opt.name))
        };
        let group = match opt.name {
            "help" => return Ok(Err(DIAG.help(HELP, 0))),
            "version" => return Ok(Err(DIAG.version(env!("CARGO_PKG_VERSION"), 0))),
            "max-args" => Group::Args(number(1)?),
            "L" | "max-lines" => Group::Lines(if opt.value.is_none() { 1 } else { number(1)? }),
            "I" | "replace" => {
                let key = opt.value.unwrap_or(OsStr::new("{}"));
                if key.is_empty() {
                    return Err("the replacement string cannot be empty".into());
                }
                Group::Replace(key.as_bytes().to_vec())
            }
            other => {
                match other {
                    "null" => o.delim = Some(0),
                    "delimiter" => o.delim = Some(delimiter(v.as_bytes())?),
                    "E" | "eof" => {
                        o.end = Some(opt.value.unwrap_or_default().as_bytes().to_vec())
                            .filter(|s| !s.is_empty())
                    }
                    "max-chars" => {
                        o.size = number(1)?;
                        if o.size > capacity {
                            eprintln!(
                                "xargs: value {} for -s option should be <= {capacity}",
                                o.size
                            );
                            o.size = capacity
                        }
                    }
                    "max-procs" => o.parallel = Some(number(0)?.min(i32::MAX as usize)),
                    "process-slot-var" => {
                        if v.is_empty() || v.as_bytes().contains(&b'=') {
                            return Err("invalid variable name".into());
                        }
                        o.slot = Some(v.into())
                    }
                    "arg-file" => o.file = Some(v.into()),
                    "open-tty" => o.tty = true,
                    "verbose" => o.trace = true,
                    "interactive" => o.prompt = true,
                    "exit" => o.strict = true,
                    "no-run-if-empty" => o.skip = true,
                    "show-limits" => limits = true,
                    _ => unreachable!(),
                }
                continue;
            }
        };
        if matches!(o.group, Group::Replace(_)) && matches!(group, Group::Args(1)) {
            continue;
        }
        if !matches!(o.group, Group::Auto) && o.group.label() != group.label() {
            eprintln!("xargs: warning: options {} and {} are mutually exclusive, ignoring previous {} value",o.group.label(),group.label(),o.group.label());
        }
        o.group = group;
    }
    if limits {
        eprintln!("Your environment variables take up {env_size} bytes\nPOSIX upper limit on argument length (this system): {capacity}\nPOSIX smallest allowable upper limit on argument length (all systems): 4096\nMaximum length of command we could actually use: {}\nSize of command buffer we are actually using: {}\nMaximum parallelism (--max-procs must be no greater): {}",capacity.saturating_sub(env_size),o.size,i32::MAX)
    }
    o.cmd = parsed.operands.into_iter().map(OsString::from).collect();
    if o.cmd.is_empty() {
        o.cmd.push("echo".into())
    }
    Ok(Ok(o))
}

use bu_sys::signals::{
    sigaction, sigmask, sigprocmask, sigsuspend, Sigaction, SIGCHLD, SIGUSR1, SIGUSR2, SIG_BLOCK,
    SIG_SETMASK,
};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

static LIMIT: AtomicUsize = AtomicUsize::new(1);
extern "C" fn notify(sig: i32) {
    if sig == SIGCHLD {
        return;
    }
    let _ = LIMIT.fetch_update(Relaxed, Relaxed, |n| {
        Some(match sig {
            SIGUSR1 if n != 0 => (n + 1).min(i32::MAX as usize),
            SIGUSR2 if n == 0 => i32::MAX as usize - 1,
            SIGUSR2 => n.saturating_sub(1).max(1),
            _ => n,
        })
    });
}

fn install(limit: usize) -> io::Result<()> {
    LIMIT.store(limit, Relaxed);
    let mut action = Sigaction::new(notify);
    action.flags |= bu_sys::signals::SA_RESTART;
    for sig in [SIGUSR1, SIGUSR2, SIGCHLD] {
        sigaction(sig, Some(&action), None).map_err(|e| io::Error::other(e.to_string()))?;
    }
    Ok(())
}

fn full(count: usize) -> bool {
    let limit = LIMIT.load(Relaxed);
    limit != 0 && count >= limit
}

// Mask before inspecting the pool. sigsuspend atomically unblocks all three
// notifications so a resize between the capacity test and sleep cannot be lost.
fn wait_slot<T>(
    count: usize,
    mut scan: impl FnMut() -> io::Result<Option<T>>,
) -> io::Result<Option<T>> {
    let mask = sigmask(SIGCHLD) | sigmask(SIGUSR1) | sigmask(SIGUSR2);
    let mut old = 0;
    sigprocmask(SIG_BLOCK, Some(&mask), Some(&mut old))
        .map_err(|e| io::Error::other(e.to_string()))?;
    let result = loop {
        match scan() {
            Ok(None) if full(count) => {
                let _ = sigsuspend(&(old & !mask));
            }
            result => break result,
        }
    };
    sigprocmask(SIG_SETMASK, Some(&old), None).map_err(|e| io::Error::other(e.to_string()))?;
    result
}

fn message(name: &OsStr, detail: &str) {
    let mut err = io::stderr().lock();
    let _ = err.write_all(b"xargs: ");
    let _ = err.write_all(name.as_bytes());
    let _ = writeln!(err, ": {detail}");
}

struct Jobs<'a> {
    o: &'a Options,
    children: Vec<(usize, Child)>,
    status: u8,
}
impl Jobs<'_> {
    fn reap(&mut self, block: bool, draining: bool) -> io::Result<bool> {
        let count = self.children.len();
        let mut scan = || {
            for (index, (_, child)) in self.children.iter_mut().enumerate() {
                if let Some(status) = child.try_wait()? {
                    return Ok(Some((index, status)));
                }
            }
            Ok(None)
        };
        let (index, result) = if !block {
            let Some(done) = scan()? else {
                return Ok(false);
            };
            done
        } else if !draining && self.o.parallel.is_some() {
            let Some(done) = wait_slot(count, scan)? else {
                return Ok(false);
            };
            done
        } else if count == 1 {
            (0, self.children[0].1.wait()?)
        } else {
            bu_sys::wait_for_child(scan)?
        };
        self.children.swap_remove(index);
        let name = &self.o.cmd[0];
        let code = match result.code() {
            Some(0) => 0,
            Some(255) => {
                message(name, "exited with status 255; aborting");
                124
            }
            Some(_) => 123,
            None => {
                message(
                    name,
                    &format!(
                        "terminated by signal {}",
                        result.signal().unwrap_or_default()
                    ),
                );
                125
            }
        };
        self.status = self.status.max(code);
        Ok(true)
    }
    fn launch(&mut self, words: &[OsString]) -> io::Result<()> {
        let o = self.o;
        // Drain completed jobs even under -P0. Only block at capacity.
        while !self.children.is_empty() {
            if !self.reap(full(self.children.len()), false)? {
                break;
            }
        }
        if self.status >= 124 {
            return Ok(());
        }
        if o.trace || o.prompt {
            let line = words
                .iter()
                .map(|w| bu_quote::Style::ShellEscape.quote_bytes(w.as_bytes()))
                .collect::<Vec<_>>()
                .join(&b' ');
            io::stderr().write_all(&line)?;
            if o.prompt {
                eprint!(" ?...");
                io::stderr().flush()?;
                let mut reply = Vec::new();
                io::BufReader::new(File::open("/dev/tty")?).read_until(b'\n', &mut reply)?;
                if !matches!(reply.first(), Some(b'y' | b'Y')) {
                    return Ok(());
                }
            } else {
                eprintln!()
            }
        }
        let mut cmd = Command::new(&words[0]);
        cmd.args(&words[1..]);
        if o.tty {
            cmd.stdin(File::open("/dev/tty")?);
        } else if o.file.is_none() {
            cmd.stdin(Stdio::null());
        }
        let slot = (0..=self.children.len())
            .find(|n| self.children.iter().all(|(s, _)| s != n))
            .unwrap();
        if let Some(key) = &o.slot {
            cmd.env(key, slot.to_string());
        }
        match cmd.spawn() {
            Ok(child) => self.children.push((slot, child)),
            Err(e)
                if e.raw_os_error() == Some(7)
                    && !o.strict
                    && matches!(o.group, Group::Auto | Group::Args(_))
                    && words.len() > o.cmd.len() + 1 =>
            {
                // The OS also charges for the argument pointer array. Divide
                // only the unlaunched items, preserving the fixed command.
                let mid = o.cmd.len() + (words.len() - o.cmd.len()) / 2;
                self.launch(&words[..mid])?;
                let mut rest = o.cmd.clone();
                rest.extend_from_slice(&words[mid..]);
                self.launch(&rest)?;
            }
            Err(e) => {
                message(&words[0], &bu_diag::file_error(&e));
                self.status = if e.kind() == io::ErrorKind::NotFound {
                    127
                } else {
                    126
                };
            }
        }
        if o.parallel.is_none() && !self.children.is_empty() {
            self.reap(true, true)?;
        }
        Ok(())
    }
}
fn cost(words: &[OsString]) -> usize {
    words.iter().map(|w| w.len() + 1).sum()
}
fn replace(word: &OsStr, key: &[u8], item: &[u8], limit: usize) -> io::Result<OsString> {
    let mut bytes = word.as_bytes();
    let mut out = Vec::new();
    while let Some(i) = bytes.windows(key.len()).position(|x| x == key) {
        if out.len() + i + item.len() > limit {
            return Err(io::Error::other("command too long"));
        }
        out.extend(&bytes[..i]);
        out.extend(item);
        bytes = &bytes[i + key.len()..];
    }
    out.extend(bytes);
    Ok(OsString::from_vec(out))
}

struct Batch<'a, 'b> {
    jobs: &'a mut Jobs<'b>,
    words: Vec<OsString>,
    bytes: usize,
    lines: usize,
    seen: bool,
}
impl Batch<'_, '_> {
    fn flush(&mut self) -> io::Result<()> {
        self.jobs.launch(&self.words)?;
        self.words.truncate(self.jobs.o.cmd.len());
        self.bytes = cost(&self.words);
        self.lines = 0;
        Ok(())
    }
    fn item(&mut self, mut word: Vec<u8>) -> io::Result<bool> {
        let o = self.jobs.o;
        if let Some(end) = word.iter().position(|&b| b == 0) {
            word.truncate(end);
        }
        if o.delim.is_none() && o.end.as_ref() == Some(&word) {
            return Ok(false);
        }
        self.seen = true;
        if let Group::Replace(key) = &o.group {
            let mut words = vec![o.cmd[0].clone()];
            for w in &o.cmd[1..] {
                words.push(replace(w, key, &word, o.size)?);
                if cost(&words) > o.size {
                    return Err(io::Error::other("command too long"));
                }
            }
            self.jobs.launch(&words)?;
        } else {
            if self.bytes + word.len() + 1 > o.size {
                if self.words.len() == o.cmd.len()
                    || matches!(o.group, Group::Lines(_))
                    || o.strict && matches!(o.group, Group::Args(_))
                {
                    return Err(io::Error::other("argument line too long"));
                }
                self.flush()?;
                if self.bytes + word.len() + 1 > o.size {
                    return Err(io::Error::other("argument line too long"));
                }
            }
            self.bytes += word.len() + 1;
            self.words.push(OsString::from_vec(word));
            if matches!(o.group,Group::Args(n) if self.words.len()-o.cmd.len()>=n) {
                self.flush()?
            }
        }
        Ok(self.jobs.status < 124)
    }
    fn line(&mut self) -> io::Result<()> {
        self.lines += 1;
        if matches!(self.jobs.o.group,Group::Lines(n) if self.lines>=n) {
            self.flush()?
        }
        Ok(())
    }
    fn read(&mut self, input: impl BufRead) -> io::Result<()> {
        let o = self.jobs.o;
        let replace = matches!(o.group, Group::Replace(_));
        let mut word = Vec::new();
        let (mut quote, mut escaped, mut started, mut nonblank, mut warned) =
            (None, false, false, false, false);
        for byte in input.bytes() {
            let b = byte?;
            if word.len() > o.size {
                return Err(io::Error::other("argument line too long"));
            }
            if let Some(d) = o.delim {
                if b == d {
                    if !self.item(std::mem::take(&mut word))? {
                        break;
                    }
                    self.line()?;
                    started = false;
                } else if b != 0 {
                    word.push(b);
                    started = true
                }
            } else if b == 0 {
                word.push(0);
                if !warned {
                    eprintln!("xargs: WARNING: a NUL character occurred in the input.  It cannot be passed through in the argument list.  Did you mean to use the --null option?");
                    warned = true
                }
            } else if escaped {
                word.push(b);
                escaped = false
            } else if let Some(q) = quote {
                if b == q {
                    quote = None
                } else if b == b'\n' {
                    return Err(unmatched(q));
                } else {
                    word.push(b)
                }
            } else if b == b'\n' || matches!(b, b' ' | b'\t') && (!replace || !started) {
                let complete = started;
                if started {
                    started = false;
                    if !self.item(std::mem::take(&mut word))? {
                        break;
                    }
                    nonblank = true;
                }
                if b == b'\n' && complete && nonblank {
                    self.line()?;
                    nonblank = false
                }
            } else {
                started = true;
                match b {
                    b'\\' => escaped = true,
                    b'\'' | b'"' => quote = Some(b),
                    _ => word.push(b),
                }
            }
            if self.jobs.status >= 124 {
                return Ok(());
            }
        }
        if let Some(q) = quote {
            return Err(unmatched(q));
        }
        if started && (!escaped || !word.is_empty()) {
            self.item(word)?;
        }
        if self.words.len() > o.cmd.len() || (!self.seen && !o.skip && !replace) {
            self.flush()?
        }
        Ok(())
    }
}
fn unmatched(q: u8) -> io::Error {
    io::Error::other(format!(
        "unmatched {} quote; by default quotes are special to xargs unless you use the -0 option",
        if q == b'\'' { "single" } else { "double" }
    ))
}
fn run(o: &Options) -> io::Result<u8> {
    bu_sys::default_sigpipe()?;
    bu_sys::default_sigchld()?;
    if let Some(n) = o.parallel {
        install(n)?;
    }
    let path = o.file.as_deref().unwrap_or(OsStr::new("-"));
    let input = bu_io::input(path).map_err(|e| {
        io::Error::other(format!(
            "Cannot open input file {}: {}",
            String::from_utf8(bu_quote::Style::Locale.quote_bytes(path.as_bytes())).unwrap(),
            bu_diag::file_error(&e)
        ))
    })?;
    let mut jobs = Jobs {
        o,
        children: vec![],
        status: 0,
    };
    let bytes = cost(&o.cmd);
    if bytes > o.size {
        return Err(io::Error::other(
            "cannot fit single argument within argument list size limit",
        ));
    }
    let mut batch = Batch {
        jobs: &mut jobs,
        words: o.cmd.clone(),
        bytes,
        lines: 0,
        seen: false,
    };
    let result = batch.read(input);
    if result.is_err()
        && batch.words.len() > o.cmd.len()
        && !o.strict
        && !matches!(o.group, Group::Lines(_))
    {
        batch.flush()?;
    }
    while !jobs.children.is_empty() {
        jobs.reap(true, true)?;
    }
    result.map(|()| jobs.status)
}
fn main() -> ExitCode {
    match parse() {
        Err(e) => DIAG.usage(e, 1),
        Ok(Err(code)) => code,
        Ok(Ok(o)) => run(&o).map_or_else(|e| DIAG.error(e, 1), ExitCode::from),
    }
}
