//! gzip's zgrep(1) and the GNU grep manual, Command-line Options.
//! Parse only the wrapper boundary. Matching and output belong to grep.
#![forbid(unsafe_code)]
use std::{
    env,
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::{Command, ExitCode, Stdio},
};

#[derive(Default)]
struct Search {
    options: Vec<OsString>,
    patterns: bool,
    stdin_patterns: Option<bu_sys::ScratchFile>,
}

fn unsupported(option: &OsStr) -> OsString {
    let mut message = option.to_owned();
    message.push(": option not supported");
    message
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
                        info(format_args!("Usage: {name} [GREP-OPTION]... PATTERN [FILE]...\nSearch compressed or plain files. With -e or -f, omit PATTERN.\nUse -H for labels, -h to hide them, and - for standard input.\nDirectory traversal, file selection, and NUL modes are unavailable."))?;
                        std::process::exit(0)
                    }
                    "version" => {
                        info(format_args!("{}", bu_diag::version_line(name, version)))?;
                        std::process::exit(0)
                    }
                    "directories"
                    | "recursive"
                    | "dereference-recursive"
                    | "exclude"
                    | "exclude-dir"
                    | "exclude-from"
                    | "include"
                    | "null"
                    | "null-data" => return Err(unsupported(arg)),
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
                        b'd' | b'r' | b'R' | b'z' | b'Z' => {
                            return Err(unsupported(OsStr::new(&format!("-{}", char::from(c)))))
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
                return Err("missing pattern".into());
            }
            self.options
                .extend(["-e".into(), files.remove(0).to_owned()]);
        }
        if files.is_empty() {
            files.push(OsStr::new("-"));
        }
        Ok(files)
    }

    fn one(&self, name: &str, file: &OsStr, multiple: bool) -> io::Result<u8> {
        let program = env::var_os("GREP")
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| "grep".into());
        let mut cmd = Command::new(program);
        if name == "zegrep" {
            cmd.arg("-E");
        } else if name == "zfgrep" {
            cmd.arg("-F");
        }
        // Put the default before user flags so -h can override it.
        if multiple {
            cmd.arg("-H");
        }
        if file != "-" {
            cmd.arg("--label").arg(file);
        }
        let mut child = cmd.args(&self.options).stdin(Stdio::piped()).spawn()?;
        let stream = child.stdin.take().unwrap();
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
        Ok(match status.code() {
            Some(0) => 0,
            Some(1) => 1,
            _ => 2,
        })
    }
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("zgrep", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(name: &str, version: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let mut search = Search::default();
    let files = match search.parse(name, version, &args) {
        Ok(files) => files,
        Err(message) => {
            let _ = io::stderr()
                .write_all(&[name.as_bytes(), b": ", message.as_bytes(), b"\n"].concat());
            return 2.into();
        }
    };
    let mut status = 1;
    for file in &files {
        match search.one(name, file, files.len() > 1) {
            Ok(0) if status != 2 => status = 0,
            Ok(2) => status = 2,
            Ok(_) => {}
            Err(e) => {
                eprintln!("{name}: grep: {e}");
                return 2.into();
            }
        }
    }
    status.into()
}
