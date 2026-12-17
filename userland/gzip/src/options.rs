use super::*;

// GNU gzip manual, Invoking gzip. The Unix -a warning, suffix limit,
// and GZIP allowlist follow gzip 1.13 (bcapture --linux).
#[derive(Default)]
pub(super) struct Options {
    pub decode: bool,
    pub stdout: bool,
    pub keep: bool,
    pub recursive: bool,
    pub list: bool,
    pub test: bool,
    pub name: Option<bool>,
    pub level: u8,
    pub force: bool,
    pub quiet: bool,
    pub verbose: bool,
    pub suffix: OsString,
    pub synchronous: bool,
    pub rsyncable: bool,
    ascii: bool,
}

const HELP: &str = "\
  -d, --decompress, --uncompress   Expand compressed input
  -c, --stdout, --to-stdout        Send data to standard output
  -k, --keep                      Retain input files
  -f, --force                     Replace files and allow linked inputs
  -r, --recursive                 Visit files under each directory
  -l, --list                      Show sizes, savings, and names
  -t, --test                      Check each stream without saving it
  -n, --no-name                   Omit or ignore stored names and times
  -N, --name                      Save or restore a basename and time
  -S, --suffix=SUF                Select a compressed file ending
  -q, --quiet                     Suppress warnings and listing headings
  -v, --verbose                   Show conversion details
  -a, --ascii                     Accepted with a warning on Unix
  -1 .. -9, --fast, --best        Select compression effort (default 6)
      --rsyncable                 Restart compression at content boundaries
      --synchronous               Sync file output before removing input
  -h, --help                      Show these options
  -L, --license                   Show the license terms
  -V, --version                   Show the Breenix version
Read standard input for a dash or when no files are given.
";

fn diagnostic(parts: &[&[u8]], hint: bool) {
    if let Ok(mut err) = bu_sys::stderr() {
        let _ = err.write_all(b"gzip: ");
        for part in parts {
            let _ = err.write_all(part);
        }
        let _ = err.write_all(b"\n");
        if hint {
            let _ = err.write_all(b"Try `gzip --help' for more information.\n");
        }
    }
}

fn error(parts: &[&[u8]]) -> ExitCode {
    diagnostic(parts, true);
    ExitCode::FAILURE
}

fn info(command: &str, flag: u8) -> io::Result<()> {
    const LICENSE: &[u8] = b"Breenix gzip uses the PolyForm Noncommercial License 1.0.0.\n\
Use, modification, and distribution are subject to the noncommercial terms at\n\
https://polyformproject.org/licenses/noncommercial/1.0.0/\n";
    let mut out = bu_sys::Stdout;
    match flag {
        b'h' => {
            let action = match command {
                "gzip" => "Compress files in place.",
                "zcat" => "Expand streams to standard output.",
                _ => "Expand files in place.",
            };
            write!(
                out,
                "Usage: {command} [OPTION]... [FILE]...\n{action}\n{HELP}"
            )
        }
        b'L' => out.write_all(LICENSE),
        _ => writeln!(out, "{command} (Breenix) {}", env!("CARGO_PKG_VERSION")),
    }
}

impl Options {
    pub fn parse(command: &str) -> Result<(Self, Vec<OsString>), ExitCode> {
        let mut opts = Self {
            decode: command != "gzip",
            stdout: command == "zcat",
            level: 6,
            suffix: ".gz".into(),
            ..Self::default()
        };
        let mut files = Vec::new();
        if let Some(defaults) = std::env::var_os("GZIP").filter(|s| !s.is_empty()) {
            let words = defaults
                .as_bytes()
                .split(u8::is_ascii_whitespace)
                .filter(|w| !w.is_empty())
                .map(|w| OsStr::from_bytes(w).to_owned());
            opts.arguments(command, words, true, &mut files)?;
            if !opts.quiet {
                diagnostic(
                    &[b"warning: GZIP environment variable is deprecated; use an alias or script"],
                    false,
                );
            }
        }
        opts.arguments(command, std::env::args_os().skip(1), false, &mut files)?;
        if opts.list || opts.test {
            opts.decode = true;
            opts.stdout = true;
        }
        if opts.ascii && !opts.quiet {
            diagnostic(&[b"option --ascii ignored on this system"], false);
        }
        // The 1.13 reference rejects 31 bytes and accepts 30.
        if opts.suffix.is_empty()
            || opts.suffix.len() > 30
            || opts.suffix.as_bytes().contains(&b'/')
        {
            diagnostic(&[b"invalid suffix '", opts.suffix.as_bytes(), b"'"], false);
            return Err(ExitCode::FAILURE);
        }
        if files.is_empty() {
            files.push("-".into());
        }
        Ok((opts, files))
    }

    fn arguments(
        &mut self,
        command: &str,
        mut args: impl Iterator<Item = OsString>,
        env: bool,
        files: &mut Vec<OsString>,
    ) -> Result<(), ExitCode> {
        while let Some(arg) = args.next() {
            let bytes = arg.as_bytes();
            if !bytes.starts_with(b"-") || bytes == b"-" {
                if env {
                    return Err(error(&[
                        bytes,
                        b": non-option in GZIP environment variable",
                    ]));
                }
                files.push(arg);
                continue;
            }
            if bytes == b"--" && !env {
                files.extend(args);
                break;
            }
            let flags: &[u8] = match bytes {
                b"--decompress" | b"--uncompress" => b"d",
                b"--keep" => b"k",
                b"--stdout" | b"--to-stdout" => b"c",
                b"--recursive" => b"r",
                b"--list" => b"l",
                b"--test" => b"t",
                b"--no-name" => b"n",
                b"--fast" => b"1",
                b"--best" => b"9",
                b"--force" => b"f",
                b"--quiet" | b"--silent" => b"q",
                b"--verbose" => b"v",
                b"--name" => b"N",
                b"--ascii" => b"a",
                b"--help" => b"h",
                b"--license" => b"L",
                b"--version" => b"V",
                b"--suffix" => b"S",
                b"--rsyncable" => {
                    self.rsyncable = true;
                    continue;
                }
                b"--synchronous" if !env => {
                    self.synchronous = true;
                    continue;
                }
                _ if !env && bytes.starts_with(b"--suffix=") => {
                    self.suffix = OsStr::from_bytes(&bytes[b"--suffix=".len()..]).to_owned();
                    continue;
                }
                _ if bytes.starts_with(b"--") => {
                    return Err(if env {
                        error(&[bytes, b": option not valid in GZIP environment variable"])
                    } else {
                        error(&[b"unrecognized option '", bytes, b"'"])
                    });
                }
                _ => &bytes[1..],
            };
            for (i, &b) in flags.iter().enumerate() {
                if env && !matches!(b, b'1'..=b'9' | b'n' | b'N' | b'q' | b'v') {
                    return Err(error(&[
                        b"-",
                        &[b],
                        b": option not valid in GZIP environment variable",
                    ]));
                }
                match b {
                    b'd' => self.decode = true,
                    b'k' => self.keep = true,
                    b'c' => self.stdout = true,
                    b'r' => self.recursive = true,
                    b'l' => self.list = true,
                    b't' => self.test = true,
                    b'n' | b'N' => self.name = Some(b == b'N'),
                    b'1'..=b'9' => self.level = b - b'0',
                    b'a' => self.ascii = true,
                    b'f' => self.force = true,
                    b'q' | b'v' => {
                        self.quiet = b == b'q';
                        self.verbose = b == b'v';
                    }
                    b'S' => {
                        self.suffix = if i + 1 < flags.len() {
                            OsStr::from_bytes(&flags[i + 1..]).to_owned()
                        } else {
                            args.next()
                                .ok_or_else(|| error(&[b"option requires an argument -- 'S'"]))?
                        };
                        break;
                    }
                    b'h' | b'L' | b'V' => {
                        return Err(match info(command, b) {
                            Ok(()) => ExitCode::SUCCESS,
                            Err(e) => bu_diag::Diagnostics("gzip").error(e, 1),
                        })
                    }
                    _ => return Err(error(&[b"invalid option -- '", &[b], b"'"])),
                }
            }
        }
        Ok(())
    }

    pub fn suffix<'a>(&self, path: &'a Path) -> Option<&'a [u8]> {
        let name = path.file_name()?.as_bytes();
        [
            self.suffix.as_bytes(),
            b".tgz",
            b".taz",
            b".gz",
            b"-gz",
            b".z",
            b"-z",
            b"_z",
        ]
        .into_iter()
        .find_map(|s| {
            let at = name.len().checked_sub(s.len())?;
            (at > 0 && name[at..].eq_ignore_ascii_case(s)).then_some(&name[at..])
        })
    }
    pub fn target(&self, path: &Path) -> Option<PathBuf> {
        let mut name = path.file_name()?.as_bytes().to_vec();
        if self.decode {
            let extension = self.suffix(path)?;
            name.truncate(name.len() - extension.len());
            if extension.eq_ignore_ascii_case(b".tgz") || extension.eq_ignore_ascii_case(b".taz") {
                name.extend_from_slice(b".tar");
            }
        } else {
            name.extend_from_slice(self.suffix.as_bytes());
        }
        if matches!(name.as_slice(), b"." | b".." | b"") {
            return None;
        }
        Some(path.with_file_name(OsString::from_vec(name)))
    }
}
