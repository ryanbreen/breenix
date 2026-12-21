//! Options and size suffixes from script(1).
use bu_opt::{
    getopt_native,
    Arg::{Flag, Optional, Required},
    Spec,
};
use std::{
    ffi::{OsStr, OsString},
    io::Write,
    os::unix::ffi::OsStrExt,
};

const TABLE: &[Spec] = &[
    Spec::new("append", Some('a'), Flag),
    Spec::new("command", Some('c'), Required),
    Spec::new("echo", Some('E'), Required),
    Spec::new("return", Some('e'), Flag),
    Spec::new("flush", Some('f'), Flag),
    Spec::new("force", None, Flag),
    Spec::new("log-io", Some('B'), Required),
    Spec::new("log-in", Some('I'), Required),
    Spec::new("log-out", Some('O'), Required),
    Spec::new("log-timing", Some('T'), Required),
    Spec::new("timing", Some('t'), Optional),
    Spec::new("logging-format", Some('m'), Required),
    Spec::new("output-limit", Some('o'), Required),
    Spec::new("quiet", Some('q'), Flag),
    Spec::new("help", Some('h'), Flag),
    Spec::new("version", Some('V'), Flag),
];
const HELP: &str = "Usage: script [OPTIONS] [FILE] [-- PROGRAM [ARG...]]
Record a shell on a private terminal. The default log is typescript.
  -q, --quiet              omit start and finish announcements
  -c, --command TEXT       give TEXT to the shell instead of opening a prompt
  -e, --return             propagate the child's exit code
  -E, --echo WHEN          echo input on the terminal (auto, always or never)
  -a, --append             retain existing log contents
  -f, --flush              make each record visible immediately
  -I, --log-in FILE        store input, even passwords with echo off
  -O, --log-out FILE       store terminal output
  -B, --log-io FILE        store both directions, including hidden input
  -T, --log-timing FILE    save times and byte counts for scriptreplay
  -t, --timing[=FILE]      send times to standard error or the attached file
  -m, --logging-format FMT use classic or advanced timing
  -o, --output-limit SIZE  stop after exceeding SIZE bytes (K, MiB, GB, ...)
      --force              permit links for the default log
  -h, --help               show this guide
  -V, --version            identify this build";

#[derive(Default)]
pub struct Options<'a> {
    pub append: bool,
    pub quiet: bool,
    pub flush: bool,
    pub status: bool,
    pub echo: Option<bool>,
    pub advanced: bool,
    pub protect: bool,
    pub limit: Option<u64>,
    pub input: Option<&'a OsStr>,
    pub output: Option<&'a OsStr>,
    pub timing: Option<&'a OsStr>,
    pub command: Option<&'a OsStr>,
    pub program: &'a [OsString],
}
fn invalid(msg: &str, word: &OsStr) -> OsString {
    let mut error = OsString::from(format!("{msg}: '"));
    error.push(word);
    error.push("'");
    error
}
fn size(s: &[u8]) -> Option<u64> {
    let n = s.iter().take_while(|b| b.is_ascii_digit()).count();
    let count = std::str::from_utf8(&s[..n]).ok()?.parse::<u64>().ok()?;
    let Some((&unit, suffix)) = s[n..].split_first() else {
        return Some(count);
    };
    let power = b"KMGTPEZY"
        .iter()
        .position(|&b| b == unit.to_ascii_uppercase())?
        + 1;
    let base: u64 = match suffix {
        b"" | b"iB" => 1024,
        b"B" => 1000,
        _ => return None,
    };
    count.checked_mul(base.checked_pow(power as u32)?)
}
fn usage(mut message: OsString) -> OsString {
    message.push("\nTry 'script --help' for more information.");
    message
}
pub fn parse(args: &[OsString]) -> Result<Option<Options<'_>>, OsString> {
    let parsed = getopt_native(TABLE, args).map_err(usage)?;
    let delimiter = args.iter().position(|a| {
        a == "--"
            && !parsed
                .options
                .iter()
                .any(|opt| opt.value.is_some_and(|v| std::ptr::eq(v, a.as_os_str())))
    });
    let mut o = Options::default();
    let mut force = false;
    let mut format = None;
    for opt in parsed.options {
        let v = opt.value.unwrap_or_default();
        match opt.name {
            "help" => {
                bu_diag::stdout(|out| writeln!(out, "{HELP}")).map_err(|e| e.to_string())?;
                return Ok(None);
            }
            "version" => {
                bu_diag::stdout(|out| {
                    writeln!(out, "{}", bu_diag::version_line("script", env!("CARGO_PKG_VERSION")))
                })
                .map_err(|e| e.to_string())?;
                return Ok(None);
            }
            "append" => o.append = true,
            "quiet" => o.quiet = true,
            "return" => o.status = true,
            "flush" => o.flush = true,
            "force" => force = true,
            "command" => o.command = Some(v),
            "log-in" => o.input = Some(v),
            "log-out" => o.output = Some(v),
            "log-io" => {
                o.input = Some(v);
                o.output = Some(v);
            }
            "log-timing" | "timing" => {
                o.timing = Some(opt.value.unwrap_or(OsStr::new("/dev/stderr")))
            }
            "echo" => {
                o.echo = match v.as_bytes() {
                    b"auto" => None,
                    b"always" => Some(true),
                    b"never" => Some(false),
                    _ => return Err(invalid("unsupported echo mode", v)),
                }
            }
            "logging-format" => {
                format = Some(match v.as_bytes() {
                    b"classic" => false,
                    b"advanced" => true,
                    _ => return Err(invalid("unsupported logging format", v)),
                })
            }
            "output-limit" => {
                o.limit = Some(size(v.as_bytes()).ok_or_else(|| {
                    let mut msg = invalid("failed to parse output limit size", v);
                    msg.push(": Invalid argument");
                    msg
                })?)
            }
            _ => unreachable!(),
        }
    }
    // getopt_native preserves operands after the delimiter. An option
    // argument equal to "--" has already been consumed and isn't a separator.
    let mut operands = parsed.operands;
    if let Some(i) = delimiter {
        o.program = &args[i + 1..];
        operands.truncate(operands.len() - o.program.len());
    }
    if operands.len() > 1
        || (!operands.is_empty() && o.output.is_some())
        || (!o.program.is_empty() && o.command.is_some())
    {
        return Err(usage("unexpected number of arguments".into()));
    }
    if let Some(path) = operands.first() {
        o.output = Some(path);
    }
    if o.output.is_none() && o.input.is_none() {
        o.output = Some(OsStr::new("typescript"));
        o.protect = !force;
    }
    let multi = o.input.is_some() && o.output.is_some();
    if multi && format == Some(false) {
        return Err("log multiple streams is mutually exclusive with 'classic' format".into());
    }
    o.advanced = format.unwrap_or(o.input.is_some());
    Ok(Some(o))
}
