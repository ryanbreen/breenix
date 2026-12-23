//! gzip's zgrep(1), bzip2's bzgrep(1), XZ Utils' xzgrep(1), and the GNU grep
//! manual, Command-line Options. Parse only the wrapper boundary. Matching and
//! output belong to grep.
#![forbid(unsafe_code)]
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::{Command, ExitCode, ExitStatus, Stdio},
};

use bu_expand::{Family, Input};

/// The package whose command this is. It sets the formats and the interface.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Gzip,
    Zstd,
    Bzip2,
    Xz,
}
impl Kind {
    fn of(name: &str) -> Self {
        match name.as_bytes() {
            [b'b', b'z', ..] => Self::Bzip2,
            [b'x' | b'l', b'z', ..] => Self::Xz,
            _ if name == "zstdgrep" => Self::Zstd,
            _ => Self::Gzip,
        }
    }
    fn family(self) -> Option<Family> {
        match self {
            Self::Bzip2 => Some(Family::Bzip2),
            Self::Xz => Some(Family::Xz),
            Self::Gzip | Self::Zstd => None,
        }
    }
    fn unsupported(self, option: &OsStr) -> OsString {
        let mut message = option.to_owned();
        message.push(if self == Self::Xz {
            ": Option not supported"
        } else {
            ": option not supported"
        });
        message
    }
    /// bzgrep passes grep's NUL modes on. zgrep and xzgrep refuse them.
    /// zstdgrep passes everything on (cases null and recursive).
    fn refuses(self, option: &str) -> bool {
        match option {
            _ if self == Self::Zstd => false,
            "directories"
            | "recursive"
            | "dereference-recursive"
            | "exclude"
            | "exclude-dir"
            | "exclude-from"
            | "include" => true,
            "null" | "null-data" => self != Self::Bzip2,
            _ => false,
        }
    }
    fn formats(self) -> &'static str {
        match self {
            Self::Gzip | Self::Zstd => "compressed or plain files",
            Self::Bzip2 => "bzip2 or plain files",
            Self::Xz => "files compressed by xz, gzip, bzip2, lzop, zstd, or lz4,\nor plain files",
        }
    }
}

struct Search {
    kind: Kind,
    options: Vec<OsString>,
    /// -L was given after any -l.
    without_match: bool,
    patterns: bool,
    stdin_patterns: Option<bu_sys::ScratchFile>,
}

fn info(text: std::fmt::Arguments<'_>) -> Result<(), OsString> {
    bu_diag::stdout(|out| writeln!(out, "{text}")).map_err(|e| e.to_string().into())
}

impl Search {
    // grep's stdin is the decoded file. Preserve -f - across invocations
    // without holding an unbounded pattern file in memory.
    fn patterns_path(&mut self) -> io::Result<&OsStr> {
        if self.stdin_patterns.is_none() {
            let path = env::temp_dir().join(format!("zgrep-{}", std::process::id()));
            let (guard, mut file) = bu_sys::ScratchFile::create(path)?;
            io::copy(&mut bu_sys::stdin()?, &mut file)?;
            self.stdin_patterns = Some(guard);
        }
        Ok(self.stdin_patterns.as_ref().unwrap().path().as_os_str())
    }

    fn parse<'a>(
        &mut self,
        name: &str,
        version: &str,
        args: &'a [OsString],
    ) -> Result<Vec<&'a OsStr>, OsString> {
        let mut files = Vec::new();
        let mut i = 0;
        while let Some(arg) = args.get(i) {
            let bytes = arg.as_bytes();
            i += 1;
            if !bytes.starts_with(b"-") || bytes == b"-" {
                files.push(arg.as_os_str());
                continue;
            }
            if bytes == b"--" {
                files.extend(args[i..].iter().map(OsString::as_os_str));
                break;
            }
            let mut file = false;
            let mut value_at = None;
            if let Some(word) = bytes.strip_prefix(b"--") {
                let (key, kind) = bu_opt::long_option(grep::OPTIONS, word)?;
                match key {
                    "help" => {
                        let formats = self.kind.formats();
                        let modes = match self.kind {
                            Kind::Bzip2 => "Directory traversal and file selection are unavailable.",
                            Kind::Zstd => "Directory options are accepted, but only the named files are searched.",
                            Kind::Gzip | Kind::Xz => "Directory traversal, file selection, and NUL modes are unavailable.",
                        };
                        info(format_args!("Usage: {name} [GREP-OPTION]... PATTERN [FILE]...\nSearch {formats}. With -e or -f, omit PATTERN.\nUse -H for labels, -h to hide them, and - for standard input.\n{modes}"))?;
                        std::process::exit(0)
                    }
                    "version" => {
                        info(format_args!("{}", bu_diag::version_line(name, version)))?;
                        std::process::exit(0)
                    }
                    _ if self.kind.refuses(key) => return Err(self.kind.unsupported(arg)),
                    "files-with-matches" => self.without_match = false,
                    "files-without-match" => self.without_match = true,
                    _ if kind == bu_opt::Arg::Required => {
                        file = key == "file";
                        self.patterns |= file || key == "regexp";
                        value_at = Some(
                            bytes
                                .iter()
                                .position(|&b| b == b'=')
                                .map_or(bytes.len(), |i| i + 1),
                        );
                    }
                    _ => {}
                }
            } else {
                for (offset, &c) in bytes.iter().enumerate().skip(1) {
                    match c {
                        b'z' | b'Z' if self.kind == Kind::Bzip2 => {}
                        b'r' | b'R' | b'z' | b'Z' if self.kind == Kind::Zstd => {}
                        b'd' if self.kind == Kind::Zstd => {
                            value_at = Some(offset + 1);
                            break;
                        }
                        b'd' | b'r' | b'R' | b'z' | b'Z' => {
                            let option = format!("-{}", char::from(c));
                            return Err(self.kind.unsupported(OsStr::new(&option)));
                        }
                        b'l' => self.without_match = false,
                        b'L' => self.without_match = true,
                        b'V' if self.kind.family().is_some() => {
                            info(format_args!("{}", bu_diag::version_line(name, version)))?;
                            std::process::exit(0)
                        }
                        b'e' | b'f' | b'm' | b'A' | b'B' | b'C' | b'D' => {
                            file = c == b'f';
                            self.patterns |= file || c == b'e';
                            value_at = Some(offset + 1);
                            break;
                        }
                        _ => {}
                    }
                }
            }
            let Some(at) = value_at else {
                self.options.push(arg.clone());
                continue;
            };
            let detached =
                at == bytes.len() && !(bytes.starts_with(b"--") && bytes.contains(&b'='));
            let value = if detached {
                let Some(next) = args.get(i) else {
                    let mut err = arg.clone();
                    err.push(": option requires an argument");
                    return Err(err);
                };
                i += 1;
                next.as_os_str()
            } else {
                OsStr::from_bytes(&bytes[at..])
            };
            if file && value == "-" {
                let path = self
                    .patterns_path()
                    .map_err(|e| OsString::from(e.to_string()))?
                    .to_owned();
                let mut option = OsStr::from_bytes(&bytes[..at]).to_owned();
                if detached {
                    self.options.extend([option, path]);
                } else {
                    option.push(path);
                    self.options.push(option);
                }
            } else {
                self.options.push(arg.clone());
                if detached {
                    self.options.push(value.to_owned());
                }
            }
        }
        if !self.patterns {
            if files.is_empty() {
                return Err(match self.kind {
                    Kind::Gzip | Kind::Zstd => "missing pattern".into(),
                    Kind::Xz => format!("Missing pattern; try '{name} --help' for help").into(),
                    Kind::Bzip2 => {
                        // bzgrep 1.0.8 answers on standard output.
                        info(format_args!(
                            "grep through bzip2 files\nusage: {name} [grep_options] pattern [files]"
                        ))?;
                        std::process::exit(2)
                    }
                });
            }
            self.options
                .extend(["-e".into(), files.remove(0).to_owned()]);
        }
        if files.is_empty() {
            files.push(OsStr::new("-"));
        }
        Ok(files)
    }

    fn grep(&self, name: &str) -> Command {
        let mode = if name.ends_with("egrep") {
            Some("-E")
        } else if name.ends_with("fgrep") {
            Some("-F")
        } else {
            None
        };
        let program = env::var_os("GREP").unwrap_or_default();
        if self.kind.family().is_none() {
            let mut cmd = Command::new(if program.is_empty() {
                OsStr::new("grep")
            } else {
                &program
            });
            cmd.args(mode);
            return cmd;
        }
        // xzgrep(1): GREP stands for grep, grep -E, or grep -F, so it can hold
        // options. Split them at white space, and start no shell.
        let mut words = program
            .as_bytes()
            .split(u8::is_ascii_whitespace)
            .filter(|word| !word.is_empty())
            .map(OsStr::from_bytes);
        if let Some(first) = words.next() {
            let mut cmd = Command::new(first);
            cmd.args(words);
            cmd
        } else {
            let mut cmd = Command::new("grep");
            cmd.args(mode);
            cmd
        }
    }

    fn one(&self, name: &str, file: &OsStr, multiple: bool) -> io::Result<u8> {
        let mut cmd = self.grep(name);
        // Put the default before user flags so -h can override it.
        if multiple {
            cmd.arg("-H");
        }
        if file != "-" {
            cmd.arg("--label").arg(file);
        }
        cmd.args(&self.options);
        if self.kind == Kind::Zstd {
            // Without an operand, -r would search the working directory.
            cmd.arg("-");
        }
        let mut child = cmd.stdin(Stdio::piped()).spawn()?;
        let stream = child.stdin.take().unwrap();
        if let Some(family) = self.kind.family() {
            let input = Input::open(family.reader(file), file);
            // As in the references, grep still answers for an input that
            // does not open: `-c` counts 0 lines in it.
            let (opened, result) = match input {
                Ok(input) => (true, input.feed(stream)),
                Err(failure) => {
                    drop(stream);
                    (false, Err(failure))
                }
            };
            let mut status = grep_status(child.wait()?);
            // bzgrep -L succeeds whether or not it lists the file, even one
            // that does not open (cases without-match, without-match-none, and
            // without-match-missing).
            if self.kind == Kind::Bzip2 && self.without_match && status < 2 {
                status = 0;
            }
            return Ok(match result {
                Err(failure) if !failure.is_closed_pipe() => {
                    failure.report();
                    if self.kind == Kind::Bzip2 && !opened {
                        status
                    } else {
                        2
                    }
                }
                _ => status,
            });
        }
        let decode = if name == "zstdgrep" {
            bu_zstd::filter(file, stream)
        } else {
            gzip::filter(file, stream)
        };
        let status = child.wait()?;
        if let Err(e) = decode {
            if e.kind() != io::ErrorKind::BrokenPipe {
                if name != "zstdgrep" {
                    return Ok(2);
                }
                // Classify from the error itself: only opening a named input
                // fails with NotFound. zstd reports that input as one it
                // cannot stat, and the result is grep's on the empty stream
                // (case `missing`). Any other failure ends with status 2.
                if file != "-" && e.kind() == io::ErrorKind::NotFound {
                    let line = bu_zstd::cannot_stat(file, &bu_diag::file_error(&e));
                    let _ = io::stderr().write_all(&line);
                } else {
                    let line = [
                        name.as_bytes(),
                        b": ",
                        file.as_bytes(),
                        b": ",
                        e.to_string().as_bytes(),
                        b"\n",
                    ]
                    .concat();
                    let _ = io::stderr().write_all(&line);
                    return Ok(2);
                }
            }
        }
        Ok(grep_status(status))
    }
}

fn grep_status(status: ExitStatus) -> u8 {
    match status.code() {
        Some(0) => 0,
        Some(1) => 1,
        _ => 2,
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("zgrep", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let mut search = Search {
        kind: Kind::of(name),
        options: Vec::new(),
        without_match: false,
        patterns: false,
        stdin_patterns: None,
    };
    let files = match search.parse(name, version, &args) {
        Ok(files) => files,
        Err(message) => {
            let _ = io::stderr()
                .write_all(&[name.as_bytes(), b": ", message.as_bytes(), b"\n"].concat());
            return 2.into();
        }
    };
    // bzgrep and zstdgrep succeed only if every file has a match (cases
    // several and list). The others need one match in all.
    let every = matches!(search.kind, Kind::Bzip2 | Kind::Zstd);
    let mut status = u8::from(!every);
    for file in &files {
        match search.one(name, file, files.len() > 1) {
            Ok(2) => status = 2,
            Ok(1) if every => status = status.max(1),
            Ok(0) if !every && status != 2 => status = 0,
            Ok(_) => {}
            Err(e) => {
                eprintln!("{name}: grep: {e}");
                return 2.into();
            }
        }
    }
    status.into()
}
