//! sysctl(8) and sysctl.conf(5). Keep paths, names and values as bytes.
mod config;
use bu_opt::{Arg::*, Spec};
use bu_regex::Regex;
use std::{
    ffi::{OsStr, OsString},
    fs,
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    path::Path,
    process::ExitCode,
};

const HELP: &str = "Usage: sysctl [OPTIONS] KEY[=VALUE] ...
       sysctl -p [FILE ...] | --system
  -a, -A, -X, --all    walk the kernel parameter tree
  -r, --pattern ERE    select names with an extended regular expression
  -n, --values         show just the data
  -N, --names          list keys only
  -b, --binary         emit data without its final newline
  -w, --write          require assignments
  -q, --quiet          silence successful writes
  -e, --ignore         skip unknown keys
  -p, -f, --load       apply files in order (use - for standard input)
      --system         apply sysctl.d files and then /etc/sysctl.conf
  -o, -x               accepted for compatibility
  -d, -h, --help       show this guide
  -V, --version        show the version";
const PROC: &str = "proc/sys"; // sysctl(8), FILES

fn diagnostic(parts: &[&[u8]]) {
    let mut err = io::stderr().lock();
    let _ = err.write_all(b"sysctl: ");
    for part in parts {
        let _ = err.write_all(part);
    }
    let _ = err.write_all(b"\n");
}

struct Settings<'a> {
    root: &'a Path,
    out: &'a mut dyn Write,
    names: bool,
    values: bool,
    binary: bool,
    ignore: bool,
    quiet: bool,
    pattern: Option<Regex>,
}

impl Settings<'_> {
    fn display(&mut self, name: &[u8], data: &[u8]) -> io::Result<()> {
        if self.names {
            self.out.write_all(name)?;
            return self.out.write_all(b"\n");
        }
        if !(self.values || self.binary) {
            self.out.write_all(name)?;
            self.out.write_all(b" = ")?;
        }
        self.out
            .write_all(data.strip_suffix(b"\n").unwrap_or(data))?;
        if !self.binary {
            self.out.write_all(b"\n")?;
        }
        Ok(())
    }

    fn list(&mut self, dir: &Path, prefix: &[u8]) -> io::Result<bool> {
        let entries = fs::read_dir(dir)?;
        let mut names = entries
            .map(|e| e.map(|entry| entry.file_name()))
            .collect::<io::Result<Vec<_>>>()?;
        names.sort();
        let mut ok = true;
        for name in names {
            let mut key = prefix.to_vec();
            if !key.is_empty() {
                key.push(b'.');
            }
            key.extend_from_slice(name.as_bytes());
            ok &= self.access(&key, None, false)?;
        }
        Ok(ok)
    }

    fn access(&mut self, key: &[u8], value: Option<&[u8]>, optional: bool) -> io::Result<bool> {
        let mut name = key.to_vec();
        let mut relative = key.to_vec();
        // The first separator determines the spelling. In slash notation
        // dots inside a component are literal, and conversely.
        let dotted = key.iter().find(|&&b| matches!(b, b'.' | b'/')) != Some(&b'/');
        for byte in if dotted { &mut relative } else { &mut name } {
            *byte = match *byte {
                b'.' => b'/',
                b'/' => b'.',
                other => other,
            };
        }
        let matches = self
            .pattern
            .as_ref()
            .map_or(Ok(true), |re| re.is_match_bytes(&name))
            .map_err(io::Error::other)?;
        if !matches && value.is_some() {
            return Ok(true);
        }
        // Reject absolute operands and parent components before lookup.
        let path = self.root.join(PROC).join(OsStr::from_bytes(&relative));
        let metadata = if relative
            .split(|&b| b == b'/')
            .any(|s| matches!(s, b"" | b"." | b".."))
        {
            Err(io::Error::from(io::ErrorKind::NotFound))
        } else {
            fs::metadata(&path)
        };
        match metadata {
            Ok(m) if m.is_dir() && value.is_none() => return self.list(&path, &name),
            Err(e) => {
                if !matches || (self.ignore && e.kind() == io::ErrorKind::NotFound) {
                    return Ok(true);
                }
                let why = if e.kind() == io::ErrorKind::NotFound {
                    "No such file or directory".to_owned()
                } else {
                    bu_diag::file_error(&e)
                };
                diagnostic(&[b"cannot stat /proc/sys/", &relative, b": ", why.as_bytes()]);
                return Ok(false);
            }
            _ => (),
        }
        if !matches {
            return Ok(true);
        }
        if let Some(value) = value {
            // A single record including its terminator also clears an empty
            // UTS field. Open the existing node without O_CREAT.
            let mut record = value.to_vec();
            record.push(b'\n');
            if let Err(e) = fs::OpenOptions::new()
                .write(true)
                .truncate(true)
                .open(path)
                .and_then(|mut f| f.write_all(&record))
            {
                if !optional {
                    diagnostic(&[
                        b"setting key \"",
                        &name,
                        b"\": ",
                        bu_diag::file_error(&e).as_bytes(),
                    ]);
                }
                return Ok(optional);
            }
            if !self.quiet {
                self.display(&name, &record)?;
            }
        } else if self.names {
            self.display(&name, b"")?;
        } else {
            match fs::read(path) {
                Ok(data) => self.display(&name, &data)?,
                Err(e) => {
                    diagnostic(&[
                        b"reading key \"",
                        &name,
                        b"\": ",
                        bu_diag::file_error(&e).as_bytes(),
                    ]);
                    return Ok(false);
                }
            }
        }
        Ok(true)
    }
}

fn run(args: &[OsString], root: &Path, out: &mut dyn Write) -> io::Result<bool> {
    let options = bu_opt::getopt_native(
        &[
            Spec::new("all", Some('a'), Flag),
            Spec::short_only("all", 'A'),
            Spec::short_only("all", 'X'),
            Spec::new("names", Some('N'), Flag),
            Spec::new("values", Some('n'), Flag),
            Spec::new("binary", Some('b'), Flag),
            Spec::new("ignore", Some('e'), Flag),
            Spec::new("quiet", Some('q'), Flag),
            Spec::new("write", Some('w'), Flag),
            Spec::new("pattern", Some('r'), Required),
            Spec::new("load", Some('p'), Optional),
            Spec::new("", Some('f'), Optional),
            Spec::new("system", None, Flag),
            Spec::new("deprecated", None, Flag),
            Spec::short_only("compat", 'x'),
            Spec::short_only("compat", 'o'),
            Spec::short_only("help", 'd'),
            Spec::new("help", Some('h'), Flag),
            Spec::new("version", Some('V'), Flag),
        ],
        args,
    );
    let parsed = match options {
        Ok(p) => p,
        Err(e) => {
            diagnostic(&[e.as_bytes()]);
            return Ok(false);
        }
    };
    let has = |n| parsed.options.iter().any(|o| o.name == n);
    if has("help") {
        bu_diag::stdout(|out| writeln!(out, "{HELP}"))?;
        return Ok(true);
    }
    if has("version") {
        bu_diag::stdout(|out| writeln!(out, "sysctl {}", env!("CARGO_PKG_VERSION")))?;
        return Ok(true);
    }
    let mut pattern = None;
    let mut files = Vec::new();
    for opt in &parsed.options {
        if let Some(arg) = opt.value {
            if opt.name == "pattern" {
                // procps 4.0.4 treats an invalid pattern as an empty selection.
                let Ok(re) = Regex::new_bytes(arg.as_bytes(), Default::default()) else {
                    return Ok(true);
                };
                pattern = Some(re);
            } else {
                files.push(arg);
            }
        }
    }
    let mut sys = Settings {
        root,
        out,
        names: has("names"),
        values: has("values"),
        ignore: has("ignore"),
        quiet: has("quiet"),
        binary: has("binary"),
        pattern,
    };
    if has("all") {
        return sys.list(&root.join(PROC), b"");
    }
    // A closed pipe can deliver SIGPIPE on the first write. Defer stdout
    // until the batch finishes. Read-only queries can still stream.
    let load = has("load") || has("");
    let mut pending = Vec::new();
    if has("system") || load || parsed.operands.iter().any(|s| s.as_bytes().contains(&b'=')) {
        sys.out = &mut pending;
    }
    let result = if has("system") {
        sys.system()
    } else if load {
        files.extend(parsed.operands);
        sys.load(&files)
    } else if parsed.operands.is_empty() {
        if args.is_empty() {
            eprintln!("{HELP}");
        } else {
            diagnostic(&[b"no variables specified\nTry \x60sysctl --help' for more information."]);
        }
        Ok(false)
    } else {
        parsed.operands.iter().try_fold(true, |ok, operand| {
            let word = operand.as_bytes();
            let success = if has("write") || word.contains(&b'=') {
                sys.assignment(word, b"command line", 0)?
            } else {
                sys.access(word, None, false)?
            };
            Ok(ok && success)
        })
    };
    out.write_all(&pending)?;
    result
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    bu_sys::restore_sigpipe();
    let args: Vec<_> = argv.skip(1).collect();
    // A recorded proc(5) tree for the suites, as prtstat and pslog take.
    let root = std::env::var_os("BREENIX_SYSROOT").unwrap_or_else(|| "/".into());
    match run(&args, Path::new(&root), &mut io::stdout().lock()) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            diagnostic(&[bu_diag::file_error(&e).as_bytes()]);
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests;
