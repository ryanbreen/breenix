//! Table-driven option parsing. Pass arguments after argv[0].
use bu_bytes::ByteSlice;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Arg {
    Flag,
    Required,
    Optional,
}

pub struct Spec {
    name: &'static str,
    short: Option<char>,
    arg: Arg,
    short_only: bool,
}

impl Spec {
    pub const fn new(name: &'static str, short: Option<char>, arg: Arg) -> Self {
        Self {
            name,
            short,
            arg,
            short_only: false,
        }
    }

    /// The dispatch name is private and cannot be abbreviated on the command line.
    pub const fn short(name: &'static str, letter: char, arg: Arg) -> Self {
        Self {
            name,
            short: Some(letter),
            arg,
            short_only: true,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct OptionValue<'a> {
    pub name: &'static str,
    pub value: Option<&'a OsStr>,
}

#[derive(Debug, Default)]
pub struct Parsed<'a> {
    pub options: Vec<OptionValue<'a>>,
    pub operands: Vec<&'a OsStr>,
}

fn long(table: &[Spec], word: &[u8]) -> Result<usize, String> {
    let prefix = word.split(|&b| b == b'=').next().unwrap();
    let word = word.diagnostic();
    if let Some(index) = table
        .iter()
        .position(|s| !s.short_only && s.name.is_ascii() && s.name.as_bytes() == prefix)
    {
        return Ok(index);
    }
    let mut matches = table.iter().enumerate().filter(|(_, s)| {
        !prefix.is_empty()
            && !s.short_only
            && s.name.is_ascii()
            && s.name.as_bytes().starts_with(prefix)
    });
    let Some((index, first)) = matches.next() else {
        return Err(format!("unrecognized option '--{word}'"));
    };
    let mut names = vec![first.name];
    names.extend(matches.map(|(_, s)| s.name));
    if names.len() > 1 {
        return Err(format!(
            "option '--{word}' is ambiguous; possibilities: '--{}'",
            names.join("' '--")
        ));
    }
    Ok(index)
}

/// Use GNU ordering unless the environment requests POSIX ordering.
pub fn getopt_long<'a>(table: &[Spec], args: &'a [OsString]) -> Result<Parsed<'a>, String> {
    parse(table, args, std::env::var_os("POSIXLY_CORRECT").is_some())
}

/// Set stop_at_operand for a leading '+' in a short option specification.
/// Preserve order within both lists. A required argument consumes even a
/// literal "--", while an optional argument must share the option's word.
pub fn parse<'a>(
    table: &[Spec],
    args: &'a [OsString],
    stop_at_operand: bool,
) -> Result<Parsed<'a>, String> {
    let mut result = Parsed::default();
    let mut words = args.iter().map(OsString::as_os_str);
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if word == "-" || !word.as_bytes().starts_with(b"-") {
            result.operands.push(word);
            if stop_at_operand {
                break;
            }
            continue;
        }
        if let Some(body) = word.as_bytes().strip_prefix(b"--") {
            let spec = &table[long(table, body)?];
            let name = spec.name;
            let attached = body.splitn(2, |&b| b == b'=').nth(1).map(OsStr::from_bytes);
            let value = match (spec.arg, attached) {
                (Arg::Flag, Some(_)) => {
                    return Err(format!("option '--{name}' doesn't allow an argument"))
                }
                (Arg::Required, None) => Some(
                    words
                        .next()
                        .ok_or_else(|| format!("option '--{name}' requires an argument"))?,
                ),
                _ => attached,
            };
            result.options.push(OptionValue { name, value });
        } else {
            let mut cluster = &word.as_bytes()[1..];
            while let Some(unit) = cluster.units().next() {
                let ch = unit
                    .scalar()
                    .ok_or_else(|| format!("invalid option -- '{}'", cluster[..1].diagnostic()))?;
                cluster = &cluster[unit.width()..];
                let spec = table
                    .iter()
                    .find(|s| ch.is_ascii() && s.short == Some(ch))
                    .ok_or_else(|| format!("invalid option -- '{ch}'"))?;
                let value = match spec.arg {
                    Arg::Flag => None,
                    _ if !cluster.is_empty() => Some(OsStr::from_bytes(cluster)),
                    Arg::Required => Some(
                        words
                            .next()
                            .ok_or_else(|| format!("option requires an argument -- '{ch}'"))?,
                    ),
                    Arg::Optional => None,
                };
                result.options.push(OptionValue {
                    name: spec.name,
                    value,
                });
                if spec.arg != Arg::Flag {
                    break;
                }
            }
        }
    }
    result.operands.extend(words);
    Ok(result)
}

/// Commands such as true and false only accept a single, exact information option.
pub enum Info {
    Help,
    Version,
}
pub fn information(mut args: impl Iterator<Item = std::ffi::OsString>) -> Option<Info> {
    let arg = args.next()?;
    if args.next().is_some() {
        return None;
    }
    match arg.to_str()? {
        "--help" => Some(Info::Help),
        "--version" => Some(Info::Version),
        _ => None,
    }
}

#[test]
fn option_names_are_not_diagnostic_renderings() {
    let table = [
        Spec::new(r"bad\377", None, Arg::Flag),
        Spec::new("path", Some('p'), Arg::Required),
    ];
    let os = OsStr::from_bytes;
    let args = [
        os(b"--path=a\xff").to_owned(),
        os(b"-p\xfe").to_owned(),
        os(b"b\xff").to_owned(),
    ];
    let parsed = parse(&table, &args, false).unwrap();
    assert_eq!(parsed.options[0].value, Some(os(b"a\xff")));
    assert_eq!(parsed.options[1].value, Some(os(b"\xfe")));
    assert_eq!(parsed.operands, [os(b"b\xff")]);
    assert_eq!(
        parse(&table, &[os(b"--bad\xff").to_owned()], false).unwrap_err(),
        r"unrecognized option '--bad\377'"
    );
}
