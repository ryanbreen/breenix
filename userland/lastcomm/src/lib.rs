//! lastcomm(1): list the commands in process accounting files (acct(5)
//! version 3, as Breenix K55 writes them), last first.
#![forbid(unsafe_code)]
use bu_acct::{Clock, Record, Terminals};
use bu_opt::{Arg::*, Spec};
use std::{
    collections::HashMap,
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};

const NAME: &str = "lastcomm";
const HELP: &str = "Usage: lastcomm [OPTION]... [COMMAND | USER | TERMINAL]...
List the commands that process accounting recorded, last first.

  -f, --file FILE       read FILE; repeat for more. Standard input (-) is
                          listed first record first
      --forwards        list the first commands first
      --command NAME    list commands named NAME
      --user NAME       list commands run by NAME
      --tty NAME        list commands run on terminal NAME
      --strict-match    list only records that match every name given; a
                          bare word must then match command, user, and
                          terminal at once
      --print-controls  print control characters in names as they are
  -p, --show-paging     print minor and major faults and swaps in place of
                          the user and terminal
      --pid             add the process and parent IDs
      --ahz HZ          accepted; version 3 records always count 100 ticks
                          a second
  -h, --help            show this help and exit
  -V, --version         show the version and exit

A bare word matches a command, a user, or a terminal. Terminal names are
as listed: pts/N, a name in /dev, [MAJOR,MINOR], or __ for none.
The default file is /var/log/account/pacct.
";

#[derive(Default)]
struct Settings {
    files: Vec<OsString>,
    forwards: bool,
    strict: bool,
    controls: bool,
    paging: bool,
    pid: bool,
    commands: Vec<Vec<u8>>,
    users: Vec<Vec<u8>>,
    ttys: Vec<Vec<u8>>,
    words: Vec<Vec<u8>>,
}

/// What a record shows, for matching and printing.
pub struct Shown {
    pub user: Vec<u8>,
    pub tty: Vec<u8>,
}

impl Settings {
    /// Without --strict-match, any name that matches selects the record;
    /// with it, every name must match, and a bare word must match the
    /// command, the user, and the terminal.
    fn selects(&self, r: &Record, shown: &Shown) -> bool {
        let comm = r.comm.as_slice();
        let (user, tty) = (shown.user.as_slice(), shown.tty.as_slice());
        let word_all = |w: &Vec<u8>| w == comm && w == user && w == tty;
        let word_any = |w: &Vec<u8>| w == comm || w == user || w == tty;
        if self.strict {
            self.commands.iter().all(|c| c == comm)
                && self.users.iter().all(|u| u == user)
                && self.ttys.iter().all(|t| t == tty)
                && self.words.iter().all(word_all)
        } else if self.commands.is_empty() && self.users.is_empty() && self.ttys.is_empty() && self.words.is_empty() {
            true
        } else {
            self.commands.iter().any(|c| c == comm)
                || self.users.iter().any(|u| u == user)
                || self.ttys.iter().any(|t| t == tty)
                || self.words.iter().any(word_any)
        }
    }

    pub fn line(&self, r: &Record, shown: &Shown, clock: &Clock) -> Vec<u8> {
        let name = if self.controls { r.comm.clone() } else { bu_acct::shown_name(&r.comm) };
        let mut out = bu_acct::pad(&name, 16);
        out.push(b' ');
        out.extend_from_slice(r.flags().as_bytes());
        out.push(b' ');
        if self.paging {
            out.extend_from_slice(format!("{:6}min {:6}maj {:4}swp", r.minflt, r.majflt, r.swaps).as_bytes());
        } else {
            out.extend_from_slice(&bu_acct::pad(&shown.user, 8));
            out.push(b' ');
            out.extend_from_slice(&bu_acct::pad(&shown.tty, 8));
        }
        let time = clock.ctime(r.btime);
        let time = time.get(..16).unwrap_or(&time);
        out.extend_from_slice(format!(" {:6.2} secs {time}", r.cpu_seconds()).as_bytes());
        if self.pid {
            out.extend_from_slice(format!(" {} {}", r.pid, r.ppid).as_bytes());
        }
        out.push(b'\n');
        out
    }
}

fn usage_error(err: &mut dyn Write, message: &str) -> u8 {
    let _ = writeln!(err, "{NAME}: {message}\nTry '{NAME} --help' for more information.");
    1
}

fn settings(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> Result<Settings, u8> {
    let table = [
        Spec::new("file", Some('f'), Required),
        Spec::new("forwards", None, Flag),
        Spec::new("strict-match", None, Flag),
        Spec::new("print-controls", None, Flag),
        Spec::new("user", None, Required),
        Spec::new("tty", None, Required),
        Spec::new("command", None, Required),
        Spec::new("show-paging", Some('p'), Flag),
        Spec::new("pid", None, Flag),
        Spec::new("ahz", None, Required),
        Spec::new("help", Some('h'), Flag),
        Spec::new("version", Some('V'), Flag),
    ];
    let parsed = bu_opt::getopt_native(&table, args).map_err(|reason| usage_error(err, &reason.to_string_lossy()))?;
    let mut found = Settings::default();
    for option in &parsed.options {
        let value = option.value.unwrap_or_default();
        let bytes = value.as_bytes().to_vec();
        match option.name {
            "help" => {
                let _ = out.write_all(HELP.as_bytes());
                return Err(0);
            }
            "version" => {
                let _ = writeln!(out, "{}", bu_diag::version_line(NAME, env!("CARGO_PKG_VERSION")));
                return Err(0);
            }
            "file" => found.files.push(value.to_os_string()),
            "forwards" => found.forwards = true,
            "strict-match" => found.strict = true,
            "print-controls" => found.controls = true,
            "user" => found.users.push(bytes),
            "tty" => found.ttys.push(bytes),
            "command" => found.commands.push(bytes),
            "show-paging" => found.paging = true,
            "pid" => found.pid = true,
            _ => {}
        }
    }
    found.words = parsed.operands.iter().map(|w| w.as_bytes().to_vec()).collect();
    if found.files.is_empty() {
        found.files.push(bu_acct::DEFAULT_FILE.into());
    }
    Ok(found)
}

fn load(path: &OsStr, err: &mut dyn Write) -> Vec<Record> {
    let mut data = Vec::new();
    if path == "-" {
        let _ = io::stdin().lock().read_to_end(&mut data);
    } else {
        match File::open(path) {
            Ok(mut file) => {
                let _ = file.read_to_end(&mut data);
            }
            Err(e) => {
                let _ = writeln!(err, "{}", bu_acct::open_message(path, &e));
                return Vec::new();
            }
        }
    }
    bu_acct::records(&data).0
}

pub fn run(args: &[OsString], out: &mut dyn Write, err: &mut dyn Write) -> u8 {
    let settings = match settings(args, out, err) {
        Ok(s) => s,
        Err(status) => return status,
    };
    let clock = Clock::new();
    let mut terminals = Terminals::new();
    let mut users: HashMap<u32, Vec<u8>> = HashMap::new();
    for path in &settings.files {
        let mut records = load(path, err);
        // Standard input cannot be read backwards; it is listed in order.
        if !settings.forwards && path != "-" {
            records.reverse();
        }
        for r in &records {
            let shown = Shown {
                user: users.entry(r.uid).or_insert_with(|| bu_acct::user_name(r.uid)).clone(),
                tty: terminals.name(r.tty),
            };
            if settings.selects(r, &shown) && out.write_all(&settings.line(r, &shown, &clock)).is_err() {
                return 1;
            }
        }
    }
    0
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    let mut out = io::BufWriter::new(io::stdout().lock());
    let status = run(&args, &mut out, &mut io::stderr().lock());
    if out.flush().is_err() {
        return ExitCode::FAILURE;
    }
    status.into()
}

#[cfg(test)]
mod tests;
