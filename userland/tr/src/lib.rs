#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::{self, Write};
use std::process::ExitCode;

const HELP: &str = r#"Usage: tr [OPTION]... ARRAY1 [ARRAY2]
Translate bytes using paired arrays of literals, ranges, escapes and classes.
  -c, -C complement the first array   -d delete its members
  -s squeeze adjacent copies from the last array after processing
  -t stop translation at the shorter array
Use [:lower:] [:upper:] to capitalize, or [x*] to fill with x.
  --help  Show usage     --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("complement", Some('c'), Arg::Flag),
    Spec::new("", Some('C'), Arg::Flag),
    Spec::new("delete", Some('d'), Arg::Flag),
    Spec::new("squeeze-repeats", Some('s'), Arg::Flag),
    Spec::new("truncate-set1", Some('t'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

#[derive(Debug)]
struct Reported;
impl std::fmt::Display for Reported {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("invalid range")
    }
}
impl std::error::Error for Reported {}
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("tr");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();

    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.report_help(HELP, 0),
            "version" => return diag.report_version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => status.into(),
        Err(e) if e.get_ref().is_some_and(|e| e.is::<Reported>()) => ExitCode::FAILURE,
        Err(e) => diag.error(e, 1),
    }
}

use bu_bytes::ByteSlice;
use bu_locale::Class::*;
use std::io::Read;
use std::os::unix::ffi::OsStrExt;

fn byte(s: &mut &[u8]) -> u8 {
    let b = s[0];
    *s = &s[1..];
    if b != b'\\' || s.is_empty() {
        return b;
    }
    if matches!(s[0], b'0'..=b'7') {
        let mut n = 0u16;
        for _ in 0..3 {
            let Some(&d @ b'0'..=b'7') = s.first() else {
                break;
            };
            if n * 8 + u16::from(d - b'0') > 255 {
                break;
            }
            n = n * 8 + u16::from(d - b'0');
            *s = &s[1..];
        }
        return n as u8;
    }
    let escaped = s[0];
    *s = &s[1..];
    match escaped {
        b'a' => 7,
        b'b' => 8,
        b'f' => 12,
        b'n' => 10,
        b'r' => 13,
        b't' => 9,
        b'v' => 11,
        c => c,
    }
}

fn expand(
    mut s: &[u8],
    target: Option<usize>,
    translate: bool,
    classes: &mut Vec<(usize, bool)>,
) -> io::Result<Vec<u8>> {
    let mut v = Vec::new();
    let mut fill = None;
    while !s.is_empty() {
        if let Some(rest) = s.strip_prefix(b"[:") {
            if let Some(end) = rest.windows(2).position(|w| w == b":]") {
                let name = std::str::from_utf8(&rest[..end])
                    .map_err(|_| io::Error::other("invalid character class"))?;
                let class = match name {
                    "alnum" => Alnum,
                    "alpha" => Alpha,
                    "blank" => Blank,
                    "cntrl" => Cntrl,
                    "digit" => Digit,
                    "graph" => Graph,
                    "lower" => Lower,
                    "print" => Print,
                    "punct" => Punct,
                    "space" => Space,
                    "upper" => Upper,
                    "xdigit" => Xdigit,
                    _ => {
                        return Err(io::Error::other(format!(
                            "invalid character class ‘{name}’"
                        )))
                    }
                };
                if translate && target.is_some() && !matches!(name, "lower" | "upper") {
                    return Err(io::Error::other("when translating, the only character classes that may appear in\nstring2 are 'upper' and 'lower'"));
                }
                if matches!(name, "lower" | "upper") {
                    classes.push((v.len(), name == "upper"));
                }
                v.extend((0..=127u8).filter(|&b| class.matches(char::from(b))));
                s = &rest[end + 2..];
                continue;
            }
        }
        if let Some(mut rest) = s.strip_prefix(b"[=") {
            if let Some(end) = rest.windows(2).position(|w| w == b"=]") {
                if translate && target.is_some() {
                    return Err(io::Error::other(
                        "[=c=] expressions may not appear in string2 when translating",
                    ));
                }
                let mut item = &rest[..end];
                if !item.is_empty() {
                    byte(&mut item);
                }
                if end == 0 || !item.is_empty() {
                    return Err(io::Error::other(format!(
                        "{}: equivalence class operand must be a single character",
                        rest[..end].diagnostic()
                    )));
                }
            }
            if !rest.is_empty() {
                let b = byte(&mut rest);
                if let Some(tail) = rest.strip_prefix(b"=]") {
                    v.push(b);
                    s = tail;
                    continue;
                }
            }
        }
        if let Some(mut rest) = s.strip_prefix(b"[") {
            if !rest.is_empty() {
                let b = byte(&mut rest);
                if let Some(count) = rest.strip_prefix(b"*") {
                    if let Some(end) = count.iter().position(|&c| c == b']') {
                        let digits = std::str::from_utf8(&count[..end])
                            .map_err(|_| io::Error::other("invalid repeat count"))?;
                        let n = if digits.is_empty() {
                            0
                        } else {
                            usize::from_str_radix(
                                digits,
                                if digits.starts_with('0') { 8 } else { 10 },
                            )
                            .map_err(|_| io::Error::other("invalid repeat count"))?
                        };
                        if n == 0 {
                            if target.is_none() || fill.replace((v.len(), b)).is_some() {
                                return Err(io::Error::other("invalid [c*] repeat construct"));
                            }
                        } else {
                            v.try_reserve(n).map_err(io::Error::other)?;
                            v.resize(v.len() + n, b);
                        }
                        s = &count[end + 1..];
                        continue;
                    }
                }
            }
        }
        let a = byte(&mut s);
        if s.len() > 1 && s[0] == b'-' {
            s = &s[1..];
            let b = byte(&mut s);
            if b < a {
                let mut err = io::stderr().lock();
                err.write_all(b"tr: range-endpoints of '")?;
                for endpoint in [a, b'-', b] {
                    if endpoint.is_ascii_graphic() || endpoint == b' ' {
                        err.write_all(&[endpoint])?;
                    } else {
                        write!(err, "\\{endpoint:03o}")?;
                    }
                }
                err.write_all(b"' are in reverse collating sequence order\n")?;
                return Err(io::Error::other(Reported));
            }
            v.extend(a..=b);
        } else {
            v.push(a)
        }
    }
    if let Some((at, b)) = fill {
        let n = target.unwrap().saturating_sub(v.len());
        v.splice(at..at, std::iter::repeat_n(b, n));
    }
    Ok(v)
}
fn run(p: bu_opt::Parsed) -> io::Result<u8> {
    let has = |name| p.options.iter().any(|o| o.name == name);
    let (delete, squeeze) = (has("delete"), has("squeeze-repeats"));
    let translate = !delete && (!squeeze || p.operands.len() > 1);
    let need = if translate || delete && squeeze { 2 } else { 1 };
    if p.operands.len() != need {
        return Err(io::Error::other(
            if p.operands.len() < need {
                "missing operand".to_owned()
            } else {
                format!(
                    "extra operand ‘{}’",
                    p.operands[need].as_bytes().diagnostic()
                )
            } + "\nTry 'tr --help' for more information.",
        ));
    }
    let (mut left, mut right) = (Vec::new(), Vec::new());
    let mut a = expand(p.operands[0].as_bytes(), None, translate, &mut left)?;
    if has("complement") || has("") {
        let mut set = [false; 256];
        for b in a {
            set[b as usize] = true
        }
        a = (0..=255u8).filter(|&b| !set[b as usize]).collect()
    }
    let b = if need == 2 {
        expand(
            p.operands[1].as_bytes(),
            Some(a.len()),
            translate,
            &mut right,
        )?
    } else {
        Vec::new()
    };
    if translate && !right.is_empty() {
        if !has("truncate-set1")
            && a.len() > b.len()
            && right.last().is_some_and(|(i, _)| i + 26 == b.len())
        {
            return Err(io::Error::other("when translating with string1 longer than string2,\nthe latter string must not end with a character class"));
        }
        if right.iter().any(|&(i, upper)| !left.contains(&(i, !upper))) {
            return Err(io::Error::other(
                "misaligned [:upper:] and/or [:lower:] construct",
            ));
        }
    }
    let mut map: [Option<u8>; 256] = std::array::from_fn(|i| Some(i as u8));
    let mut squash = [false; 256];
    if squeeze {
        for &c in if need == 2 { &b } else { &a } {
            squash[c as usize] = true
        }
    }
    if translate && has("truncate-set1") {
        a.truncate(b.len())
    }
    for (i, c) in a.into_iter().enumerate() {
        if delete {
            map[c as usize] = None
        } else if translate {
            map[c as usize] = Some(*b.get(i).or(b.last()).ok_or_else(|| {
                io::Error::other("when not truncating set1, string2 must be non-empty")
            })?)
        }
    }
    let mut input = io::stdin().lock();
    bu_io::stdout(|w| {
        let mut buf = [0; 16384];
        let mut last = None;
        loop {
            let n = input.read(&mut buf)?;
            if n == 0 {
                return Ok(());
            }
            let mut used = 0;
            for i in 0..n {
                if let Some(c) = map[buf[i] as usize] {
                    if last != Some(c) || !squash[c as usize] {
                        buf[used] = c;
                        used += 1;
                        last = Some(c)
                    }
                }
            }
            w.write_all(&buf[..used])?
        }
    })?;
    Ok(0)
}
