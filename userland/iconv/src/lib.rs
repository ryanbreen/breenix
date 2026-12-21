#![forbid(unsafe_code)]
use bu_locale::charset::{self, Charset, Error};
use bu_opt::{Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io::{self, Read, Write},
    os::{
        fd::AsFd,
        unix::{ffi::OsStrExt, fs::MetadataExt},
    },
    process::ExitCode,
};

#[cfg(test)]
mod tests;

const OPTIONS: &[Spec] = &[
    Spec::new("from-code", Some('f'), Arg::Required),
    Spec::new("to-code", Some('t'), Arg::Required),
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::short_only("discard", 'c'),
    Spec::new("output", Some('o'), Arg::Required),
    Spec::new("silent", Some('s'), Arg::Flag),
    Spec::new("verbose", None, Arg::Flag),
    Spec::new("help", Some('?'), Arg::Flag),
    Spec::new("usage", None, Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const USAGE: &str = "Usage: iconv [-cs] [-f FROM] [-t TO] [-o OUTPUT] [FILE ...]\n";
const HELP: &str = "Usage: iconv [-cs] [-f FROM] [-t TO] [-o OUTPUT] [FILE ...]
Convert each FILE, or standard input for a dash or no operands.
  -f, --from-code=FROM    read this encoding
  -t, --to-code=TO        write this encoding, optionally with //IGNORE or //TRANSLIT
  -c                      drop invalid and unrepresentable characters
  -o, --output=OUTPUT     write to OUTPUT instead of standard output
  -l, --list              show supported character sets
  -s, --silent            accepted for compatibility
      --verbose           identify each input on standard error
  -?, --help              describe the options
      --usage             show the synopsis
  -V, --version           print the release
";

fn bom(name: &str) -> bool {
    ["UTF16", "UTF-16", "UTF32", "UTF-32"]
        .iter()
        .any(|s| s.eq_ignore_ascii_case(name))
}

struct Converter {
    from: Charset,
    to: Charset,
    detect: bool,
    mark: bool,
    discard: bool,
    ignore: bool,
    translit: bool,
    discarded: bool,
}
impl Converter {
    fn new(from: &str, to: &str) -> Option<Self> {
        let mut output = to.split("//");
        let name = output.next()?;
        let mut cv = Self {
            from: Charset::parse(from)?,
            to: Charset::parse(name)?,
            detect: bom(from),
            mark: bom(name),
            discard: false,
            ignore: false,
            translit: false,
            discarded: false,
        };
        for mode in output.flat_map(|s| s.split(',')) {
            cv.ignore |= mode.eq_ignore_ascii_case("IGNORE");
            cv.translit |= mode.eq_ignore_ascii_case("TRANSLIT");
        }
        Some(cv)
    }
    fn convert(&mut self, mut input: impl Read, out: &mut (impl Write + ?Sized)) -> io::Result<()> {
        let mut buf = [0; 8192];
        let mut left = 0;
        let mut pos = 0u64;
        let mut skipped = false;
        let mut encoding = self.from;
        loop {
            let count = input.read(&mut buf[left..])?;
            let end = left + count;
            let mut bytes = &buf[..end];
            if pos == 0 && self.detect && bytes.len() >= encoding.unit_size() {
                let width = encoding.unit_size();
                let big = if width == 2 {
                    Charset::Utf16(true)
                } else {
                    Charset::Utf32(true)
                };
                if big.decode(bytes) == Ok(('\u{feff}', width)) {
                    encoding = big;
                }
                if encoding.decode(bytes) == Ok(('\u{feff}', width)) {
                    bytes = &bytes[width..];
                    pos += width as u64;
                }
            }
            while !bytes.is_empty() {
                let mut tmp = [0; 4];
                let (width, encoded) = match encoding.decode(bytes) {
                    Ok((c, len)) => {
                        let value = self
                            .to
                            .encode(c, &mut tmp)
                            .or_else(|| self.translit.then(|| transliterate(c)));
                        (len, value)
                    }
                    Err(Error::Short) if count > 0 => break,
                    Err(Error::Short) => {
                        return Err(io::Error::other(
                            "incomplete character or shift sequence at end of buffer",
                        ))
                    }
                    Err(Error::Invalid) => (encoding.unit_size(), None),
                };
                if let Some(encoded) = encoded {
                    if self.mark {
                        out.write_all(self.to.encode('\u{feff}', &mut [0; 4]).unwrap())?;
                        self.mark = false;
                    }
                    out.write_all(encoded)?;
                } else if self.discard {
                    self.discarded = true;
                } else {
                    if !self.ignore {
                        return Err(illegal(pos));
                    }
                    skipped = true;
                }
                bytes = &bytes[width..];
                pos += width as u64;
            }
            if count == 0 {
                return if skipped { Err(illegal(pos)) } else { Ok(()) };
            }
            left = bytes.len();
            buf.copy_within(end - left..end, 0);
        }
    }
}
fn illegal(pos: u64) -> io::Error {
    io::Error::other(format!("illegal input sequence at position {pos}"))
}

fn transliterate(c: char) -> &'static [u8] {
    match c {
        'ß' => b"ss",
        '€' => b"EUR",
        '©' => b"(C)",
        '®' => b"(R)",
        '™' => b"(TM)",
        '…' => b"...",
        '–' | '—' => b"-",
        '“' | '”' => b"\"",
        '’' | '‘' => b"'",
        'Æ' => b"AE",
        'æ' => b"ae",
        'Œ' => b"OE",
        'œ' => b"oe",
        'À'..='Å' => b"A",
        'à'..='å' => b"a",
        'Ç' => b"C",
        'ç' => b"c",
        'È'..='Ë' => b"E",
        'è'..='ë' => b"e",
        'Ì'..='Ï' => b"I",
        'ì'..='ï' => b"i",
        'Ñ' => b"N",
        'ñ' => b"n",
        'Ò'..='Ö' | 'Ø' => b"O",
        'ò'..='ö' | 'ø' => b"o",
        'Ù'..='Ü' => b"U",
        'ù'..='ü' => b"u",
        'ý' | 'ÿ' => b"y",
        'Ý' => b"Y",
        'ḃ' => b"b",
        _ => b"?",
    }
}

fn output(path: &OsStr, inputs: &[&OsStr]) -> io::Result<File> {
    // Check the opened file before truncating it. A redirected stdin can
    // refer to the same inode even when no input path was supplied.
    let file = File::options()
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?;
    let dest = file.metadata()?;
    if dest.is_file() {
        for name in inputs {
            let src = if *name == "-" {
                File::from(io::stdin().as_fd().try_clone_to_owned()?).metadata()?
            } else {
                std::fs::metadata(name)?
            };
            if src.dev() == dest.dev() && src.ino() == dest.ino() {
                return Err(io::Error::other("input and output are the same file"));
            }
        }
        file.set_len(0)?;
    }
    Ok(file)
}

pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let diag = bu_diag::Diagnostics("iconv");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
    let mut p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return locale::option_error("iconv", &e),
    };
    let has = |key| p.options.iter().any(|o| o.name == key);
    let val = |key| p.options.iter().rfind(|o| o.name == key)?.value;
    if has("help") {
        return diag.help(HELP, 0);
    }
    if has("usage") {
        return diag.help(USAGE, 0);
    }
    if has("version") {
        return diag.version(env!("CARGO_PKG_VERSION"), 0);
    }
    if has("list") {
        return diag.finish(
            bu_diag::stdout(|out| {
                for name in charset::names() {
                    writeln!(out, "{name}//")?;
                }
                Ok(())
            }),
            0,
        );
    }
    let locale = locale::current_codeset();
    let default = locale.to_str().unwrap_or("\0");
    let code = |key| {
        val(key)
            .filter(|v| !v.is_empty())
            .map_or(default, |v| v.to_str().unwrap_or("\0"))
    };
    let Some(mut cv) = Converter::new(code("from-code"), code("to-code")) else {
        let (side, name) = if Charset::parse(code("from-code")).is_none() {
            ("from", val("from-code"))
        } else {
            ("to", val("to-code"))
        };
        let _=io::stderr().write_all(&[b"iconv: conversion ".as_slice(),side.as_bytes(),b" \x60",name.unwrap_or_default().as_bytes(),b"' is not supported\nTry \x60iconv --help' or \x60iconv --usage' for more information.\n"].concat());
        return ExitCode::FAILURE;
    };
    cv.discard = has("discard");
    if p.operands.is_empty() {
        p.operands.push(OsStr::new("-"));
    }
    let mut failed = false;
    let mut run = |out: &mut dyn Write| -> io::Result<()> {
        for path in &p.operands {
            if has("verbose") {
                let _ = io::stderr().write_all(&[path.as_bytes(), b":\n"].concat());
            }
            let Some(input) = diag.input_result(path, bu_io::input(path), &mut failed) else {
                continue;
            };
            cv.convert(input, out)?;
        }
        Ok(())
    };
    let result = match val("output") {
        Some(path) => match output(path, &p.operands) {
            Ok(file) => bu_io::buffered(file, |out| run(out)),
            Err(e) => return diag.operand(path, bu_diag::file_error(&e)),
        },
        None => bu_diag::stdout(|out| run(out)),
    };
    diag.finish(result, u8::from(failed || cv.discarded))
}
