//! Byte-oriented FTP command interpreter.
#![forbid(unsafe_code)]
mod transfer;
use bu_ftp::Session;
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, BufRead, IsTerminal, Read, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::PermissionsExt},
    },
    path::PathBuf,
    process::ExitCode,
    time::Duration,
};

const HELP: &str = "Usage: ftp [OPTIONS] [HOST [PORT]]
  -n, --no-login    leave login to the user command
  -p, --passive     connect to the server's data port
  -A, --active      listen for incoming transfers
  -v, --verbose     show replies (automatic on terminals)
  -i, --no-prompt   accept each mget file without asking
  -g, --no-glob     use mget arguments literally
  -4, -6            select an address family
  --prompt[=TEXT]   show a prompt even on a pipe
Commands: open, user, cd, pwd, ls, binary, ascii, get, put, mget, delete,
size, modtime, passive, prompt, close, and quit. Input lines hold up to 4096
bytes.";

fn usage() -> io::Error {
    io::Error::other(HELP)
}
fn line(prompt: &[u8]) -> io::Result<Option<Vec<u8>>> {
    let mut out = io::stdout().lock();
    out.write_all(prompt)?;
    out.flush()?;
    let mut v = Vec::new();
    if io::stdin().lock().take(4097).read_until(10, &mut v)? == 0 {
        return Ok(None);
    }
    if v.len() > 4096 {
        return Err(io::Error::other("input line too long"));
    }
    if v.last() == Some(&10) {
        v.pop();
    }
    if v.last() == Some(&13) {
        v.pop();
    }
    Ok(Some(v))
}
fn password() -> io::Result<Vec<u8>> {
    let stdin = io::stdin();
    let fd = stdin.as_fd();
    if !stdin.is_terminal() {
        return line(b"Password: ")?.ok_or_else(usage);
    }
    let original = bu_sys::terminal_attributes(fd)?;
    let mut quiet = original;
    quiet.c_lflag &= !bu_sys::terminal::lflag::ECHO;
    let set = |t| bu_sys::set_terminal_attributes(fd, bu_sys::terminal::TCSANOW, t);
    let mut password = None;
    bu_sys::launch::with_pager_signals(|| {
        set(&quiet)?;
        let result = line(b"Password: ");
        set(&original)?;
        println!();
        password = result?;
        Ok(())
    })?;
    password.ok_or_else(usage)
}
fn login(ftp: &mut Session, user: &[u8], pass: Option<&[u8]>) -> io::Result<()> {
    let answer = ftp.command(b"USER", Some(user))?;
    if answer.starts_with(b"331") {
        let entered;
        let secret = match pass {
            Some(s) => s,
            None => {
                entered = password()?;
                &entered
            }
        };
        ftp.expect(b"PASS", Some(secret), b'2')?;
    } else if answer[0] != b'2' {
        return Err(io::Error::other("login failed"));
    }
    Ok(())
}
fn autologin(ftp: &mut Session, host: &[u8]) -> io::Result<()> {
    let path = std::env::var_os("NETRC")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".netrc")));
    if let Some(mut file) = path.and_then(|p| File::open(p).ok()) {
        let mut bytes = Vec::new();
        Read::by_ref(&mut file)
            .take(65537)
            .read_to_end(&mut bytes)?;
        if bytes.len() > 65536 {
            return Err(io::Error::other("netrc exceeds 64 KiB"));
        }
        let mut tokens = bytes
            .split(|b| *b == 10)
            .flat_map(|l| {
                l.split(u8::is_ascii_whitespace)
                    .take_while(|word| !word.starts_with(b"#"))
            })
            .filter(|s| !s.is_empty());
        let mut selected = false;
        let mut name = None;
        let mut pass = None;
        while let Some(word) = tokens.next() {
            match word {
                b"machine" | b"default" if selected => break,
                b"machine" => selected = tokens.next() == Some(host),
                b"default" => selected = true,
                b"login" => {
                    let value = tokens.next();
                    if selected {
                        name = value
                    }
                }
                b"password" => {
                    let value = tokens.next();
                    if selected {
                        pass = value
                    }
                }
                b"account" => {
                    tokens.next();
                }
                b"macdef" => break,
                _ => {}
            }
        }
        if let Some(user) = name {
            if pass.is_some() && file.metadata()?.permissions().mode() & 0o077 != 0 {
                return Err(io::Error::other("netrc permissions expose password"));
            }
            return login(ftp, user, pass);
        }
    }
    let default = std::env::var_os("USER").unwrap_or_default();
    let prompt = [b"Name (".as_slice(), host, b":", default.as_bytes(), b"): "].concat();
    let name = line(&prompt)?.ok_or_else(usage)?;
    login(
        ftp,
        if name.is_empty() {
            default.as_bytes()
        } else {
            &name
        },
        None,
    )
}

#[derive(Default)]
struct Options {
    no_login: bool,
    passive: bool,
    verbose: bool,
    family: Option<bool>,
    no_prompt: bool,
    literal: bool,
    prompt: Option<Vec<u8>>,
}
impl Options {
    fn open(&self, args: &[&[u8]]) -> io::Result<Session> {
        if !(1..=2).contains(&args.len()) {
            return Err(usage());
        }
        let host = args[0];
        let port = args
            .get(1)
            .map_or(Ok(21), |s| bu_inet::service(s, b"tcp"))?;
        let mut addresses = bu_inet::endpoints(host, port)?;
        if let Some(v4) = self.family {
            addresses.retain(|a| a.is_ipv4() == v4);
        }
        let stream = bu_inet::try_addresses(&addresses, |addr| {
            bu_inet::connect(addr, Some(Duration::from_secs(60)))
        })?;
        if self.verbose {
            io::stdout().write_all(&[b"Connected to ", host, b".\n"].concat())?;
        }
        let mut ftp = Session::open(stream, self.verbose, self.passive)?;
        if !self.no_login {
            if let Err(error) = autologin(&mut ftp, host) {
                eprintln!("ftp: login failed: {error}");
                return Ok(ftp);
            }
        }
        ftp.verbose = false;
        let answer = ftp.command(b"SYST", None)?;
        ftp.verbose = self.verbose;
        if self.verbose && answer.starts_with(b"215 ") {
            let system = answer[4..].split(u8::is_ascii_whitespace).next().unwrap();
            io::stdout().write_all(&[b"Remote system type is ", system, b".\n"].concat())?;
        }
        if answer.starts_with(b"215 UNIX Type: L8") {
            if self.verbose {
                println!("Using binary mode to transfer files.")
            }
            ftp.set_type(true)?;
        }
        Ok(ftp)
    }
}

fn words(line: &[u8]) -> io::Result<Vec<Vec<u8>>> {
    let mut result = Vec::new();
    let mut word = Vec::new();
    let mut quote = false;
    let mut bytes = line.iter().copied();
    while let Some(b) = bytes.next() {
        match b {
            b'"' => quote = !quote,
            b'\\' => word.push(bytes.next().ok_or_else(usage)?),
            b' ' | b'\t' if !quote => {
                if !word.is_empty() {
                    result.push(std::mem::take(&mut word))
                }
            }
            _ => word.push(b),
        }
    }
    if quote {
        return Err(usage());
    }
    if !word.is_empty() {
        result.push(word)
    }
    Ok(result)
}
/// Send a command whose success shows nothing unless replies are shown. A
/// refusal shows the reply's text without its code, and is not an error.
fn quiet(ftp: &mut Session, verb: &[u8], arg: &[u8]) -> io::Result<()> {
    let reply = ftp.command(verb, Some(arg))?;
    if !ftp.verbose && reply[0] != b'2' {
        let mut out = io::stdout().lock();
        out.write_all(reply.get(4..).unwrap_or_default())?;
        out.write_all(b"\n")?;
        out.flush()?;
    }
    Ok(())
}
fn execute(ftp: &mut Session, args: &[&[u8]], opts: &Options) -> io::Result<()> {
    match args {
        [b"user", name, ..] if args.len() <= 3 => login(ftp, name, args.get(2).copied())?,
        [b"binary" | b"bin"] => ftp.set_type(true)?,
        [b"ascii" | b"asc"] => ftp.set_type(false)?,
        [b"cd", path] => {
            ftp.expect(b"CWD", Some(path), b'2')?;
        }
        [b"ls" | b"dir", ..] if args.len() <= 3 => {
            transfer::list(ftp, args.get(1).copied(), args.get(2).copied())?
        }
        [b"get", remote, ..] if args.len() <= 3 => {
            transfer::get(ftp, remote, args.get(2).unwrap_or(remote), false)?
        }
        [b"put", local, ..] if args.len() <= 3 => {
            transfer::put(ftp, local, args.get(2).unwrap_or(local))?
        }
        [b"mget", patterns @ ..] if !patterns.is_empty() => {
            for pattern in patterns.iter() {
                transfer::mget(ftp, pattern, !opts.literal, !opts.no_prompt)?;
            }
        }
        [b"size", name] => quiet(ftp, b"SIZE", name)?,
        [b"delete"] => {
            // Without an operand the name is asked for, and an empty answer
            // is a usage message; end of input at the question ends it.
            let Some(answer) = line(b"(remote-file) ")? else {
                println!();
                return Ok(());
            };
            match words(&answer)?.first() {
                Some(name) => quiet(ftp, b"DELE", name)?,
                None => println!("usage: delete remote-file"),
            }
        }
        // Operands after the first are ignored, as the reference does.
        [b"delete", name, ..] => quiet(ftp, b"DELE", name)?,
        [b"modtime", _] | [b"pwd"] => {
            let verb: &[u8] = match args[0] {
                b"modtime" => b"MDTM",
                _ => b"PWD",
            };
            let result = ftp.expect(verb, args.get(1).copied(), b'2')?;
            if !ftp.verbose {
                io::stdout().write_all(&result)?;
                println!();
            }
        }
        _ => return Err(usage()),
    }
    Ok(())
}

fn run(args: &[OsString]) -> io::Result<()> {
    let terminal = io::stdin().is_terminal();
    let mut opts = Options {
        verbose: terminal,
        prompt: terminal.then(|| b"ftp> ".to_vec()),
        ..Options::default()
    };
    let mut args = args.iter().map(|a| a.as_bytes()).peekable();
    while let Some(&arg) = args.peek() {
        if !arg.starts_with(b"-") {
            break;
        }
        args.next();
        let flags = match arg {
            b"--" => break,
            b"--help" | b"-?" | b"--usage" => {
                println!("{HELP}");
                return Ok(());
            }
            b"--version" | b"-V" => {
                println!(
                    "{}",
                    bu_diag::version_line("ftp", env!("CARGO_PKG_VERSION"))
                );
                return Ok(());
            }
            b"--no-login" => b"n".as_slice(),
            b"--passive" => b"p",
            b"--active" => b"A",
            b"--verbose" => b"v",
            b"--ipv4" => b"4",
            b"--ipv6" => b"6",
            b"--no-prompt" => b"i",
            b"--no-glob" => b"g",
            b"--prompt" => {
                opts.prompt = Some(b"ftp> ".to_vec());
                continue;
            }
            a if a.starts_with(b"--prompt=") => {
                opts.prompt = Some(a[9..].to_vec());
                continue;
            }
            a if a.starts_with(b"--") => return Err(usage()),
            a => &a[1..],
        };
        for flag in flags {
            match flag {
                b'n' => opts.no_login = true,
                b'p' => opts.passive = true,
                b'A' => opts.passive = false,
                b'v' => opts.verbose = true,
                b'4' | b'6' => opts.family = Some(*flag == b'4'),
                b'i' => opts.no_prompt = true,
                b'g' => opts.literal = true,
                &other => return Err(io::Error::other(BadFlag(other))),
            }
        }
    }
    let hosts: Vec<_> = args.collect();
    let mut session = if hosts.is_empty() {
        None
    } else {
        match opts.open(&hosts) {
            Ok(ftp) => Some(ftp),
            Err(error) if terminal => {
                eprintln!("ftp: {error}");
                None
            }
            Err(error) => return Err(error),
        }
    };
    loop {
        let next = line(opts.prompt.as_deref().unwrap_or_default())?;
        let mut quit = false;
        let command = (|| -> io::Result<()> {
            let parsed = words(next.as_deref().unwrap_or(b"quit"))?;
            let args: Vec<_> = parsed.iter().map(Vec::as_slice).collect();
            match args.as_slice() {
                [] => {}
                [b"close" | b"disconnect" | b"quit" | b"bye" | b"exit"] => {
                    if let Some(mut ftp) = session.take() {
                        ftp.expect(b"QUIT", None, b'2')?;
                    }
                    if !matches!(args[0], b"close" | b"disconnect") {
                        quit = true;
                    }
                }
                [b"help" | b"?", ..] => println!("{HELP}"),
                [b"open", rest @ ..] if session.is_none() => session = Some(opts.open(rest)?),
                [b"lcd", dir] => std::env::set_current_dir(OsStr::from_bytes(dir))?,
                [b"prompt"] => opts.no_prompt = !opts.no_prompt,
                [b"passive"] => {
                    opts.passive = !opts.passive;
                    if let Some(ftp) = &mut session {
                        ftp.passive = opts.passive;
                    }
                }
                _ => {
                    let ftp = session
                        .as_mut()
                        .ok_or_else(|| io::Error::other("not connected"))?;
                    execute(ftp, &args, &opts)?;
                }
            }
            Ok(())
        })();
        if let Err(error) = command {
            eprintln!("ftp: {error}");
        }
        if quit || next.is_none() {
            return Ok(());
        }
    }
}

/// An unknown short option, reported as a usage error with status 64.
#[derive(Debug)]
struct BadFlag(u8);
impl std::fmt::Display for BadFlag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "invalid option -- '{}'", self.0.escape_ascii())
    }
}
impl std::error::Error for BadFlag {}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    match run(&argv.skip(1).collect::<Vec<_>>()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            if let Some(BadFlag(flag)) = e.get_ref().and_then(|d| d.downcast_ref()) {
                // The option byte reaches stderr unchanged.
                let mut err = io::stderr().lock();
                let _ = err.write_all(b"ftp: invalid option -- '");
                let _ = err.write_all(&[*flag]);
                let _ = err.write_all(
                    b"'\nTry 'ftp --help' or 'ftp --usage' for more information.\n",
                );
                return ExitCode::from(64);
            }
            eprintln!("ftp: {e}");
            ExitCode::FAILURE
        }
    }
}
