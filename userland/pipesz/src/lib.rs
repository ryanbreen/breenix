//! pipesz(1): set or report the buffer sizes of pipes and FIFOs, through
//! fcntl(2) F_SETPIPE_SZ and F_GETPIPE_SZ, with ioctl(2) FIONREAD for the
//! unread bytes (Breenix K45), and optionally run a command afterwards.
#![forbid(unsafe_code)]
use bu_opt::{Arg::*, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Write},
    os::fd::{AsRawFd, RawFd},
    os::unix::process::CommandExt,
    process::{Command, ExitCode},
};

const NAME: &str = "pipesz";
const MAX_SIZE: &str = "/proc/sys/fs/pipe-max-size";
const HELP: &str = "Usage: pipesz [OPTION]... [--set SIZE] [--] [COMMAND [ARGUMENT]...]
       pipesz [OPTION]... --get
Set or report the buffer sizes of pipes and FIFOs, then run COMMAND if given.

  -g, --get          report each buffer's size and unread bytes, tab-separated
  -s, --set SIZE     set each buffer to at least SIZE bytes; K, M, and G (or
                       KiB, MiB, GiB) count 1024s, KB, MB, and GB 1000s
                       (default: the limit in /proc/sys/fs/pipe-max-size)
  -f, --file PATH    act on the FIFO or pipe at PATH (repeatable)
  -n, --fd NUMBER    act on this file descriptor (repeatable)
  -i, --stdin        act on standard input (--fd 0)
  -o, --stdout       act on standard output (--fd 1)
  -e, --stderr       act on standard error (--fd 2)
  -c, --check        stop, without running COMMAND, at the first failure
  -q, --quiet        do not warn about failures that do not stop pipesz
  -v, --verbose      with --get, print a header; otherwise report each size set
  -h, --help         show this help and exit
  -V, --version      show the version and exit

Without --file or --fd, --get reads standard input and --set changes
standard output. The kernel may round a size up.
";

/// What pipesz acts on, in the order given.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    File(OsString),
    Fd(i32),
}

impl Target {
    fn name(&self) -> String {
        match self {
            Target::File(path) => path.to_string_lossy().into_owned(),
            Target::Fd(n) => format!("fd {n}"),
        }
    }
}

/// The kernel calls pipesz makes.
pub trait Pipes {
    fn open(&mut self, path: &OsStr) -> io::Result<File>;
    fn size(&mut self, fd: RawFd) -> io::Result<usize>;
    fn set(&mut self, fd: RawFd, bytes: usize) -> io::Result<usize>;
    fn unread(&mut self, fd: RawFd) -> io::Result<usize>;
    fn max_size(&mut self) -> io::Result<usize>;
}

struct Kernel;
impl Pipes for Kernel {
    fn open(&mut self, path: &OsStr) -> io::Result<File> {
        // A FIFO opens for reading, which waits for a writer, as the
        // reference does.
        File::open(path)
    }
    fn size(&mut self, fd: RawFd) -> io::Result<usize> {
        bu_sys::procctl::pipe_size(fd)
    }
    fn set(&mut self, fd: RawFd, bytes: usize) -> io::Result<usize> {
        bu_sys::procctl::set_pipe_size(fd, bytes)
    }
    fn unread(&mut self, fd: RawFd) -> io::Result<usize> {
        bu_sys::procctl::unread_bytes(fd)
    }
    fn max_size(&mut self) -> io::Result<usize> {
        bu_sys::procctl::pipe_max_size()
    }
}

/// How a run ends.
#[derive(Debug, PartialEq, Eq)]
pub enum End {
    Exit(u8),
    Run(Vec<OsString>),
}

struct Settings {
    get: bool,
    size: Option<u64>,
    targets: Vec<Target>,
    check: bool,
    quiet: bool,
    verbose: bool,
    command: Vec<OsString>,
}

fn fail(err: &mut dyn Write, message: impl std::fmt::Display) -> End {
    let _ = writeln!(err, "{NAME}: {message}");
    End::Exit(1)
}

fn settings(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> Result<Settings, End> {
    let table = [
        Spec::new("get", Some('g'), Flag),
        Spec::new("set", Some('s'), Required),
        Spec::new("file", Some('f'), Required),
        Spec::new("fd", Some('n'), Required),
        Spec::new("stdin", Some('i'), Flag),
        Spec::new("stdout", Some('o'), Flag),
        Spec::new("stderr", Some('e'), Flag),
        Spec::new("check", Some('c'), Flag),
        Spec::new("quiet", Some('q'), Flag),
        Spec::new("verbose", Some('v'), Flag),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    // Options end at the command, as pipesz(1) describes.
    let mut parsed = bu_opt::Parsed::default();
    let result = match bu_opt::parse_native(&table, args, true, |_| false) {
        Ok(p) => {
            parsed = p;
            Ok(())
        }
        Err(reason) => Err(reason),
    };
    if result.is_err() {
        // Act on what came before the bad option, as getopt(3) does.
        let (partial, _) = bu_opt::getopt_partial(&table, args);
        parsed.options = partial.options;
    }
    let mut found = Settings {
        get: false,
        size: None,
        targets: Vec::new(),
        check: false,
        quiet: false,
        verbose: false,
        command: parsed.operands.iter().map(|s| s.to_os_string()).collect(),
    };
    let mut sizes = 0;
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return Err(End::Exit(0));
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return Err(End::Exit(0));
            }
            "get" => found.get = true,
            "set" => {
                // strtosize reports every failure with its errno text.
                let size = bu_intarg::size(value).map_err(|bad| {
                    let text = match bad {
                        bu_intarg::Bad::Invalid => "Invalid argument",
                        bu_intarg::Bad::Range => bu_intarg::RANGE_TEXT,
                    };
                    fail(err, format_args!("invalid size argument: '{}': {text}", value.to_string_lossy()))
                })?;
                found.size = Some(size);
                sizes += 1;
            }
            "file" => found.targets.push(Target::File(value.to_os_string())),
            "fd" => {
                let n = bu_intarg::int32(value)
                    .map_err(|bad| fail(err, bu_intarg::message("invalid fd argument", value, bad)))?;
                found.targets.push(Target::Fd(n));
            }
            "stdin" => found.targets.push(Target::Fd(0)),
            "stdout" => found.targets.push(Target::Fd(1)),
            "stderr" => found.targets.push(Target::Fd(2)),
            "check" => found.check = true,
            "quiet" => found.quiet = true,
            _ => found.verbose = true,
        }
    }
    if let Err(reason) = result {
        let _ = writeln!(
            err,
            "{NAME}: {}\nTry '{NAME} --help' for more information.",
            reason.to_string_lossy()
        );
        return Err(End::Exit(1));
    }
    if found.get && sizes > 0 {
        return Err(fail(err, "mutually exclusive arguments: --get --set"));
    }
    if found.get && !found.command.is_empty() {
        return Err(fail(err, "cannot specify a command with --get"));
    }
    if sizes > 1 && !found.quiet {
        let _ = writeln!(err, "{NAME}: using last specified size");
    }
    if found.targets.is_empty() {
        found.targets.push(Target::Fd(if found.get { 0 } else { 1 }));
    }
    Ok(found)
}

pub fn run(args: &[OsString], pipes: &mut dyn Pipes, out: &mut dyn Write, err: &mut dyn Write) -> End {
    let settings = match settings(args, out, err) {
        Ok(s) => s,
        Err(end) => return end,
    };
    let size = match (settings.get, settings.size) {
        (true, _) => 0,
        (false, Some(n)) => usize::try_from(n).unwrap_or(usize::MAX),
        (false, None) => match pipes.max_size() {
            Ok(n) => n,
            Err(e) => return fail(err, format_args!("cannot read {MAX_SIZE}: {}", bu_diag::file_error(&e))),
        },
    };
    if settings.get && settings.verbose {
        let _ = writeln!(out, "pipe\tsize\tunread");
    }
    for target in &settings.targets {
        let name = target.name();
        // A descriptor number goes to the kernel as given, so a closed or
        // negative one gets the kernel's EBADF, as the reference reports.
        let file;
        let fd = match target {
            Target::Fd(n) => *n,
            Target::File(path) => match pipes.open(path) {
                Ok(f) => {
                    file = f;
                    file.as_raw_fd()
                }
                Err(e) => {
                    if settings.check || !settings.quiet {
                        let _ = writeln!(err, "{NAME}: cannot open {name}: {}", bu_diag::file_error(&e));
                    }
                    if settings.check {
                        return End::Exit(1);
                    }
                    continue;
                }
            },
        };
        if settings.get {
            match pipes.size(fd) {
                Ok(n) => {
                    // FIONREAD failing counts as nothing unread, per pipesz(1).
                    let unread = pipes.unread(fd).unwrap_or(0);
                    let _ = writeln!(out, "{name}\t{n}\t{unread}");
                }
                Err(e) => {
                    if report(err, &settings, &name, &e) {
                        return End::Exit(1);
                    }
                }
            }
        } else {
            match pipes.set(fd, size) {
                Ok(n) => {
                    if settings.verbose {
                        let _ = writeln!(err, "{NAME}: {name} pipe buffer size set to {n}");
                    }
                }
                Err(e) => {
                    if report(err, &settings, &name, &e) {
                        return End::Exit(1);
                    }
                }
            }
        }
    }
    if settings.command.is_empty() {
        End::Exit(0)
    } else {
        End::Run(settings.command)
    }
}

/// Report a failed get or set; true when it stops pipesz (--check).
fn report(err: &mut dyn Write, settings: &Settings, name: &str, e: &io::Error) -> bool {
    if settings.check || !settings.quiet {
        let verb = if settings.get { "get" } else { "set" };
        let _ = writeln!(err, "{NAME}: cannot {verb} pipe buffer size of {name}: {}", bu_diag::file_error(e));
    }
    settings.check
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    // Buffered, so a -v header isn't already queued in a piped stdout when
    // pipesz asks how much of that pipe is unread.
    let mut out = io::BufWriter::new(io::stdout().lock());
    let end = run(&args, &mut Kernel, &mut out, &mut io::stderr().lock());
    if out.flush().is_err() {
        return ExitCode::FAILURE;
    }
    match end {
        End::Exit(status) => status.into(),
        End::Run(words) => {
            let error = bu_sys::preserve_sigpipe(Command::new(&words[0]).args(&words[1..])).exec();
            let status = if error.kind() == io::ErrorKind::NotFound {
                bu_diag::NOT_FOUND
            } else {
                bu_diag::CANNOT_EXECUTE
            };
            let _ = writeln!(
                io::stderr(),
                "{NAME}: failed to execute {}: {}",
                words[0].to_string_lossy(),
                bu_diag::file_error(&error)
            );
            status.into()
        }
    }
}

#[cfg(test)]
mod tests;
