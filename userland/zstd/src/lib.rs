//! zstd(1), unzstd(1), and zstdcat(1).
#![forbid(unsafe_code)]
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, BufRead, BufReader, IsTerminal, Read, Result, Write},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, PermissionsExt},
    },
    path::{Path, PathBuf},
    process::ExitCode,
};

#[derive(Default)]
struct Options {
    decode: bool,
    stdout: bool,
    test: bool,
    force: bool,
    remove: bool,
    quiet: bool,
    recursive: bool,
    level: i32,
    checksum: bool,
    output: Option<OsString>,
    files: Vec<OsString>,
}
fn bad(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}
fn level(b: &[u8]) -> Option<i32> {
    std::str::from_utf8(b).ok()?.parse().ok()
}

impl Options {
    fn parse(name: &str, args: impl Iterator<Item = OsString>) -> Result<Option<Self>> {
        let mut o = Self {
            decode: name != "zstd",
            stdout: name == "zstdcat",
            force: name == "zstdcat",
            checksum: true,
            level: env::var_os("ZSTD_CLEVEL")
                .and_then(|v| level(v.as_bytes()))
                .filter(|v| (-131072..=22).contains(v))
                .unwrap_or(3),
            ..Default::default()
        };
        let mut args = args.skip(1);
        while let Some(arg) = args.next() {
            let b = arg.as_bytes();
            match b {
                b"--" => {
                    o.files.extend(args);
                    break;
                }
                b"-h" | b"-H" | b"--help" => {
                    writeln!(io::stdout(),"Usage: {name} [-dctqkf] [-o FILE] [INPUT ...]\nCompress files to .zst or decode with -d. Use - for standard input.\n-c writes to stdout, -t checks frames, and --rm removes successful inputs.")?;
                    return Ok(None);
                }
                b"-V" | b"--version" => {
                    writeln!(
                        io::stdout(),
                        "{name} (Wonderland) {}",
                        env!("CARGO_PKG_VERSION")
                    )?;
                    return Ok(None);
                }
                b"--decompress" | b"--uncompress" => o.decode = true,
                b"--compress" | b"--format=zstd" => o.decode = false,
                b"--keep" => o.remove = false,
                b"--rm" => o.remove = true,
                b"--stdout" | b"--to-stdout" => o.stdout = true,
                b"--force" => o.force = true,
                b"--quiet" => o.quiet = true,
                b"--test" => o.test = true,
                b"--check" => o.checksum = true,
                b"--no-check" => o.checksum = false,
                b"--fast" => o.level = -1,
                _ if b.starts_with(b"--fast=") => {
                    o.level = -level(&b[7..])
                        .filter(|n| (1..=131072).contains(n))
                        .ok_or_else(|| bad("invalid fast level"))?
                }
                b"--single-thread" | b"--no-progress" | b"--ultra" => {}
                _ if b.starts_with(b"-") && b.len() > 1 => {
                    let mut s = &b[1..];
                    while let Some((&flag, rest)) = s.split_first() {
                        s = rest;
                        match flag {
                            b'd' => o.decode = true,
                            b'z' => o.decode = false,
                            b'c' => o.stdout = true,
                            b'k' => o.remove = false,
                            b't' => o.test = true,
                            b'C' => o.checksum = true,
                            b'q' => o.quiet = true,
                            b'f' => o.force = true,
                            b'r' => o.recursive = true,
                            b'o' => {
                                o.output = Some(if s.is_empty() {
                                    args.next().ok_or_else(|| bad("missing output path"))?
                                } else {
                                    OsStr::from_bytes(s).to_owned()
                                });
                                break;
                            }
                            b'0'..=b'9' => {
                                let digits =
                                    1 + s.iter().take_while(|v| v.is_ascii_digit()).count();
                                o.level = level(&b[b.len() - s.len() - 1..][..digits])
                                    .filter(|n| *n <= 22)
                                    .ok_or_else(|| bad("invalid compression level"))?;
                                s = &s[digits - 1..];
                            }
                            _ => return Err(bad("Incorrect parameters")),
                        }
                    }
                }
                _ => o.files.push(arg),
            }
        }
        if o.test {
            o.decode = true;
            o.remove = false
        }
        if o.files.is_empty() {
            o.files.push("-".into())
        }
        if o.output.as_deref() == Some(OsStr::new("-")) {
            o.stdout = true;
            o.output = None
        }
        if o.output.is_some() && (o.files.len() != 1 || o.stdout || o.recursive) {
            return Err(bad("ambiguous output path"));
        }
        Ok(Some(o))
    }
    fn convert(&self, input: impl Read, mut out: impl Write) -> Result<()> {
        if self.decode {
            let mut input = BufReader::new(input);
            if self.force && self.stdout && !self.test {
                let prefix = input.fill_buf()?;
                if !prefix.starts_with(b"\x28\xb5\x2f\xfd")
                    && !matches!(prefix, [0x50..=0x5f, 0x2a, 0x4d, 0x18, ..])
                {
                    io::copy(&mut input, &mut out)?;
                    return out.flush();
                }
            }
            bu_zstd::decode(input, out)
        } else {
            bu_zstd::encode(input, out, self.level, self.checksum)
        }
    }
    fn one(&self, path: &OsStr) -> Result<()> {
        let stdin = path == "-";
        if !stdin && self.recursive && fs::symlink_metadata(path)?.is_dir() {
            for entry in fs::read_dir(path)?.collect::<Result<Vec<_>>>()? {
                self.one(entry.path().as_os_str())?
            }
            return Ok(());
        }
        let input: Box<dyn Read> = if stdin {
            if !self.force && io::stdin().is_terminal() {
                return Err(bad("refusing terminal input"));
            }
            Box::new(io::stdin().lock())
        } else {
            Box::new(File::open(path)?)
        };
        if self.test {
            return self.convert(input, io::sink());
        }
        if self.stdout || (stdin && self.output.is_none()) {
            if !self.decode && !self.force && io::stdout().is_terminal() {
                return Err(bad("refusing terminal output"));
            }
            return self.convert(input, io::stdout().lock());
        }
        let dest = if let Some(d) = &self.output {
            PathBuf::from(d)
        } else if self.decode {
            let b = path.as_bytes();
            let mut p = PathBuf::from(OsStr::from_bytes(
                b.strip_suffix(b".zst")
                    .or_else(|| b.strip_suffix(b".tzst"))
                    .ok_or_else(|| bad("unknown suffix"))?,
            ));
            if b.ends_with(b".tzst") {
                p.as_mut_os_string().push(".tar")
            }
            p
        } else {
            let mut p = path.to_owned();
            p.push(".zst");
            PathBuf::from(p)
        };
        if let Ok(m) = fs::symlink_metadata(&dest) {
            if !self.force || !m.is_file() {
                return Err(bad("output already exists"));
            }
            if !stdin {
                let src = fs::metadata(path)?;
                if src.dev() == m.dev() && src.ino() == m.ino() {
                    return Err(bad("input and output are the same file"));
                }
            }
        }
        let temp = dest.with_file_name(format!(".zstd-{}", std::process::id()));
        if temp == dest {
            return Err(bad("reserved temporary path"));
        }
        let (guard, mut f) = bu_sys::ScratchFile::create_with_mode(temp, if !stdin { 0o600 } else { 0o666 })?;
        self.convert(input, &mut f)?;
        if !stdin {
            f.set_permissions(fs::Permissions::from_mode(
                fs::metadata(path)?.mode() & 0o777,
            ))?;
        }
        f.sync_all()?;
        drop(f);
        if self.force {
            fs::rename(guard.path(), &dest)?
        } else {
            fs::hard_link(guard.path(), &dest)?
        }
        if self.remove && !stdin {
            fs::remove_file(Path::new(path))?
        }
        Ok(())
    }
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    run("zstd", argv)
}
pub fn run(name: &str, argv: impl Iterator<Item = OsString>) -> ExitCode {
    let o = match Options::parse(name, argv) {
        Ok(Some(o)) => o,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{name}: {e}");
            return ExitCode::FAILURE;
        }
    };
    let mut status = ExitCode::SUCCESS;
    for path in &o.files {
        if let Err(e) = o.one(path) {
            if !o.quiet {
                let _ = io::stderr().write_all(
                    &[
                        name.as_bytes(),
                        b": ",
                        path.as_bytes(),
                        b": ",
                        e.to_string().as_bytes(),
                        b"\n",
                    ]
                    .concat(),
                );
            }
            status = ExitCode::FAILURE
        }
    }
    status
}
