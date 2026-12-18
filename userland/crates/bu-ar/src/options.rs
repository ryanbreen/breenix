//! GNU Binary Utilities, "Controlling ar on the Command Line".
use super::{Error, Result};
use std::ffi::OsString;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::PathBuf;

const HELP: &str = "Usage: ar [-]OP[FLAGS] [OPTIONS] [POSITION] [COUNT] ARCHIVE [MEMBER ...]
  r  add or replace files       q  append without replacing
  d  delete members             m  move members
  t  list names                 p  print member data
  x  extract files              s  rebuild the symbol index
  a  place after POSITION       b, i  place before POSITION
  c  expect creation            v  show actions or details
  D  reproducible (default)     U  store file metadata
  f  shorten names              P  use full paths
  N  select occurrence COUNT    o  restore extraction times
  O  list data offsets          u  replace newer files only (rU)
  S  omit index                 T, --thin  reference external files
  l, --record-libdeps LIST      record linker arguments
  --output DIR                  extract into DIR
  V, --version                  show version
  --help                        show usage
Plugins and alternate BFD targets are unavailable.";

#[derive(Default)]
pub(super) struct Options {
    pub encoder: Option<super::Encoder>,
    pub op: u8,
    pub archive: PathBuf,
    pub inputs: Vec<OsString>,
    pub position: Option<(bool, OsString)>,
    pub instance: Option<usize>,
    pub output: Option<PathBuf>,
    pub deps: Option<Vec<u8>>,
    pub verbose: bool,
    pub create: bool,
    pub preserve: bool,
    pub offsets: bool,
    pub paths: bool,
    pub thin: bool,
    pub truncate: bool,
    pub update: bool,
    pub actual: bool,
    pub index: Option<bool>,
}

impl Options {
    pub fn parse(mut args: impl Iterator<Item = OsString>) -> Result<Option<Self>> {
        let mut opt = Self::default();
        let mut position = None;
        let mut count = false;
        let mut key = false;
        let mut version = false;
        let mut deterministic = false;
        let first = loop {
            let word = args.next().ok_or("missing archive name")?;
            let bytes = word.as_bytes();
            if bytes == b"--" {
                break args.next().ok_or("missing archive name")?;
            }
            if let Some(long) = bytes.strip_prefix(b"--") {
                let mut parts = long.splitn(2, |b| *b == b'=');
                let name = parts.next().unwrap();
                let value = parts.next();
                let mut operand = || {
                    value
                        .map(|s| OsString::from_vec(s.to_vec()))
                        .or_else(|| args.next())
                        .ok_or("missing option argument")
                };
                match name {
                    b"plugin" => return Err("--plugin requires plugin support".into()),
                    b"target" => return Err("--target requires BFD target support".into()),
                    b"output" => opt.output = Some(operand()?.into()),
                    b"record-libdeps" => opt.deps = Some(operand()?.into_vec()),
                    b"thin" if value.is_none() => opt.thin = true,
                    b"help" if value.is_none() => {
                        super::line(HELP.as_bytes())?;
                        return Ok(None);
                    }
                    b"version" if value.is_none() => version = true,
                    _ => return Err(Error::at(bytes, "unknown option")),
                }
            } else if !key && bytes == b"-X32_64" {
                continue;
            } else if !key || bytes.starts_with(b"-") && bytes != b"-" {
                key = true;
                let flags = bytes.strip_prefix(b"-").unwrap_or(bytes);
                for (i, &flag) in flags.iter().enumerate() {
                    match flag {
                        b'd' | b'm' | b'p' | b'q' | b'r' | b't' | b'x' => {
                            if opt.op != 0 {
                                return Err("conflicting operations".into());
                            }
                            opt.op = flag;
                        }
                        b's' => opt.index = Some(true),
                        b'S' => opt.index = Some(false),
                        b'a' | b'b' | b'i' => position = Some(flag == b'a'),
                        b'c' => opt.create = true,
                        b'D' => {
                            deterministic = true;
                            opt.actual = false;
                        }
                        b'U' => {
                            opt.actual = true;
                            deterministic = false;
                        }
                        b'f' => opt.truncate = true,
                        b'l' => {
                            opt.deps = Some(if i + 1 == flags.len() {
                                args.next()
                                    .ok_or("missing library dependencies")?
                                    .into_vec()
                            } else {
                                flags[i + 1..].to_vec()
                            });
                            break;
                        }
                        b'N' => count = true,
                        b'o' => opt.preserve = true,
                        b'O' => opt.offsets = true,
                        b'P' => opt.paths = true,
                        b'T' => opt.thin = true,
                        b'u' => opt.update = true,
                        b'v' => opt.verbose = true,
                        b'V' => version = true,
                        _ => return Err(Error::at(&[flag], "unknown option")),
                    }
                }
            } else {
                break word;
            }
            if version {
                super::line(concat!("ar (Breenix Wonderland) ", env!("CARGO_PKG_VERSION")).as_bytes())?;
                return Ok(None);
            }
        };
        if opt.op == 0 {
            if opt.index != Some(true) {
                return Err("missing operation".into());
            }
            opt.op = b's';
        }
        if opt.update {
            if opt.op != b'r' || deterministic {
                return Err("u requires r without D".into());
            }
            if !opt.actual {
                super::warning(b"`u' modifier ignored since `D' is the default (see `U')")?;
                opt.update = false;
            }
        }
        if opt.op == b'q' && opt.index == Some(true) {
            opt.op = b'r';
        }
        let mut words = std::iter::once(first).chain(args);
        if let Some(after) = position {
            opt.position = Some((after, words.next().ok_or("missing position")?));
        }
        if count {
            if !matches!(opt.op, b'd' | b'x') {
                return Err("N requires d or x".into());
            }
            let n = words.next().ok_or("missing count")?;
            opt.instance = Some(
                n.to_str()
                    .and_then(|s| s.parse().ok())
                    .filter(|n| *n > 0)
                    .ok_or("invalid count")?,
            );
        }
        opt.archive = words.next().ok_or("missing archive name")?.into();
        opt.inputs = words.collect();
        Ok(Some(opt))
    }
}
