//! Interfaces from less(1) OPTIONS and more(1) OPTIONS and ENVIRONMENT.
use super::Mode;
use std::{
    env,
    ffi::OsString,
    io,
    os::unix::ffi::{OsStrExt, OsStringExt},
};

#[derive(Default)]
pub(crate) struct Options {
    pub more: bool,
    pub color: bool,
    pub chop: bool,
    pub number: bool,
    pub quit: bool,
    pub primary: bool,
    pub smart: bool,
    pub end: bool,
    pub follow: bool,
    pub hint: bool,
    pub no_pause: bool,
    pub logical: bool,
    pub clear: bool,
    pub over: bool,
    pub squeeze: bool,
    pub lines: Option<usize>,
    pub start: usize,
    pub pattern: Option<Vec<u8>>,
    pub files: Vec<OsString>,
}

const LESS: &str = "Usage: less [OPTIONS] [+G|+F] [FILE ...]
Read pages from files or standard input. Space advances, b goes back.
Use g and G for the ends, / and ? to search, n and N to repeat, q to quit.
  -R  display ANSI colors   -S  clip long lines    -N  number lines
  -F  quit if one page fits -X  stay on this screen
  -i  ignore case for lowercase patterns
  +G  start at the end      +F  watch incoming text";
const MORE: &str = "Usage: more [OPTIONS] [+LINE|+/PATTERN] [FILE ...]
Read a page at a time. Press Space for a page, Enter for a line or q to quit.
  -n N, -N  set page length   -s  collapse blank lines
  -l  ignore page breaks      -f  count unwrapped lines
  -d  show key hints          -e  leave at end of input
  -p  clear between pages     -c  overwrite from the top
  -u  accepted for compatibility";

fn positive(value: &[u8]) -> io::Result<usize> {
    std::str::from_utf8(value)
        .ok()
        .and_then(|s| s.parse().ok())
        .filter(|&n| n > 0)
        .ok_or_else(|| io::Error::other("expected a positive line count"))
}

impl Options {
    pub fn parse(mode: Mode) -> io::Result<Option<Self>> {
        let more = mode == Mode::More;
        let mut opt = Self {
            more,
            primary: more,
            quit: more && env::var_os("POSIXLY_CORRECT").is_none(),
            ..Self::default()
        };
        let defaults = env::var_os(if more { "MORE" } else { "LESS" }).unwrap_or_default();
        let mut args = defaults
            .as_bytes()
            .split(u8::is_ascii_whitespace)
            .filter(|a| !a.is_empty())
            .map(|a| {
                // LESS accepts bare option groups such as FRX. Keep argv
                // operands and explicit + commands unchanged.
                if !more && !matches!(a[0], b'-' | b'+') {
                    OsString::from_vec([&b"-"[..], a].concat())
                } else {
                    OsString::from_vec(a.to_vec())
                }
            })
            .chain(env::args_os().skip(1));
        while let Some(arg) = args.next() {
            let bytes = arg.as_bytes();
            match bytes {
                b"--" => {
                    opt.files.extend(args);
                    break;
                }
                b"--help" | b"-h" => {
                    println!("{}", if more { MORE } else { LESS });
                    return Ok(None);
                }
                b"--version" | b"-V" => {
                    println!("{} (Breenix) {}", mode.name(), env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                b"+F" if !more => {
                    opt.follow = true;
                    opt.end = true;
                }
                b"+G" if !more => {
                    opt.follow = false;
                    opt.end = true;
                }
                [b'+', b'/', pattern @ ..] if more => opt.pattern = Some(pattern.to_vec()),
                [b'+', n @ ..] if more => opt.start = positive(n)? - 1,
                [b'-', b'0'..=b'9', ..] if more => opt.lines = Some(positive(&bytes[1..])?),
                b"-" => opt.files.push(arg),
                [b'-', flags @ ..] => {
                    let flags: &[u8] = match (more, flags) {
                        (false, b"-RAW-CONTROL-CHARS") => b"R",
                        (false, b"-chop-long-lines") => b"S",
                        (false, b"-LINE-NUMBERS") => b"N",
                        (false, b"-quit-if-one-screen") => b"F",
                        (false, b"-no-init") => b"X",
                        (false, b"-ignore-case") => b"i",
                        (false, b"-lesskey-file" | b"-lesskey-src") => b"k",
                        (false, [b'-', ..])
                            if flags.windows(5).any(|w| w.eq_ignore_ascii_case(b"mouse"))
                                || flags.starts_with(b"-wheel-lines") =>
                        {
                            let option = std::str::from_utf8(
                                bytes.split(|&c| c == b'=').next().unwrap_or_default(),
                            )
                            .unwrap_or("mouse");
                            return Err(io::Error::other(format!(
                                "{option}: terminal mouse reports are unavailable"
                            )));
                        }
                        (true, b"-silent") => b"d",
                        (true, b"-no-pause") => b"l",
                        (true, b"-exit-on-eof") => b"e",
                        (true, b"-logical") => b"f",
                        (true, b"-clean-print") => b"p",
                        (true, b"-print-over") => b"c",
                        (true, b"-squeeze") => b"s",
                        (true, b"-plain") => b"u",
                        (true, b"-lines") => b"n",
                        (true, s) if s.starts_with(b"-lines=") => {
                            opt.lines = Some(positive(&s[b"-lines=".len()..])?);
                            continue;
                        }
                        _ => flags,
                    };
                    for (i, &flag) in flags.iter().enumerate() {
                        match (more, flag) {
                            (false, b'R') => opt.color = true,
                            (false, b'S') => opt.chop = true,
                            (false, b'N') => opt.number = true,
                            (false, b'F') => opt.quit = true,
                            (false, b'X') => opt.primary = true,
                            (false, b'i') => opt.smart = true,
                            (false, b'k') => {
                                return Err(io::Error::other(
                                    "-k: compiled lesskey format is undocumented",
                                ))
                            }
                            (true, b'd') => opt.hint = true,
                            (true, b'l') => opt.no_pause = true,
                            (true, b'e') => opt.quit = true,
                            (true, b'f') => opt.logical = true,
                            (true, b'p') => opt.clear = true,
                            (true, b'c') => opt.over = true,
                            (true, b's') => opt.squeeze = true,
                            (true, b'u') => (),
                            (true, b'n') => {
                                opt.lines = Some(if i + 1 < flags.len() {
                                    positive(&flags[i + 1..])?
                                } else {
                                    positive(args.next().unwrap_or_default().as_bytes())?
                                });
                                break;
                            }
                            _ => return Err(io::Error::other("unknown option")),
                        }
                    }
                }
                _ => opt.files.push(arg),
            }
        }
        if opt.files.is_empty() {
            opt.files.push("-".into());
        }
        Ok(Some(opt))
    }
}
