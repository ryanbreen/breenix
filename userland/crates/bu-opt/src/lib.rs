//! Table-driven option parsing. Pass arguments after argv[0].
#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Arg {
    Flag,
    Required,
    Optional,
}

#[derive(Clone, Copy)]
pub struct Spec {
    long: bool,
    name: &'static str,
    short: Option<char>,
    arg: Arg,
}

impl Spec {
    pub const fn new(name: &'static str, short: Option<char>, arg: Arg) -> Self {
        Self {
            name,
            short,
            arg,
            long: !name.is_empty(),
        }
    }
    /// Keep the dispatch key out of the long-option namespace.
    pub const fn short_only(name: &'static str, short: char) -> Self {
        Self {
            name,
            short: Some(short),
            arg: Arg::Flag,
            long: false,
        }
    }
    /// A short option that takes a value, with no long spelling.
    pub const fn short_value(name: &'static str, short: char) -> Self {
        Self {
            name,
            short: Some(short),
            arg: Arg::Required,
            long: false,
        }
    }
    /// A short option that takes an attached value, with no long spelling.
    pub const fn short_optional(name: &'static str, short: char) -> Self {
        Self {
            name,
            short: Some(short),
            arg: Arg::Optional,
            long: false,
        }
    }
}

impl Spec {
    /// The key that a parsed option carries.
    pub const fn name(&self) -> &'static str {
        self.name
    }
}

/// The options that a command's --help leaves out, for the command's own test.
pub fn unlisted(table: &[Spec], help: &str) -> Vec<String> {
    let listed = |option: &str| {
        help.split(|c: char| c.is_whitespace() || ",[=".contains(c))
            .any(|word| word == option)
    };
    table
        .iter()
        .flat_map(|s| {
            let long = s.long.then(|| format!("--{}", s.name));
            long.into_iter().chain(s.short.map(|c| format!("-{c}")))
        })
        .filter(|option| !listed(option))
        .collect()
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

fn quoted(prefix: &str, word: &[u8], suffix: &str) -> OsString {
    let mut message = OsString::from(prefix);
    message.push(OsStr::from_bytes(word));
    message.push(suffix);
    message
}
fn long(table: &[Spec], word: &[u8]) -> Result<usize, OsString> {
    let prefix = word.split(|&b| b == b'=').next().unwrap();
    if let Some(index) = table
        .iter()
        .position(|s| s.long && s.name.is_ascii() && s.name.as_bytes() == prefix)
    {
        return Ok(index);
    }
    let mut matches = table
        .iter()
        .enumerate()
        .filter(|(_, s)| s.long && s.name.is_ascii() && s.name.as_bytes().starts_with(prefix));
    let Some((index, first)) = matches.next() else {
        return Err(quoted("unrecognized option '--", word, "'"));
    };
    let mut names = vec![first.name];
    names.extend(matches.map(|(_, s)| s.name));
    if names.len() > 1 {
        return Err(quoted(
            "option '--",
            word,
            &format!("' is ambiguous; possibilities: '--{}'", names.join("' '--")),
        ));
    }
    Ok(index)
}

/// Resolve a wrapper's long option before it decides whether to forward it.
/// The word excludes the leading double dash and may include an attached value.
pub fn long_option(table: &[Spec], word: &[u8]) -> Result<(&'static str, Arg), OsString> {
    let spec = &table[long(table, word)?];
    Ok((spec.name, spec.arg))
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
    parse_native(table, args, stop_at_operand, |_| false)
        .map_err(|e| e.as_bytes().diagnostic().to_string())
}

/// File commands write getopt diagnostics verbatim, including the offending byte.
pub fn getopt_native<'a>(table: &[Spec], args: &'a [OsString]) -> Result<Parsed<'a>, OsString> {
    parse_native(
        table,
        args,
        std::env::var_os("POSIXLY_CORRECT").is_some(),
        |_| false,
    )
}

pub fn parse_native<'a>(
    table: &[Spec],
    args: &'a [OsString],
    stop_at_operand: bool,
    operand: impl Fn(&[u8]) -> bool,
) -> Result<Parsed<'a>, OsString> {
    let mut result = Parsed::default();
    read(table, args, stop_at_operand, operand, &mut result).map(|()| result)
}

/// For a command that acts on its options in order: what comes before an error
/// is given with it.
pub fn getopt_partial<'a>(
    table: &[Spec],
    args: &'a [OsString],
) -> (Parsed<'a>, Result<(), OsString>) {
    partial(table, args, std::env::var_os("POSIXLY_CORRECT").is_some())
}

/// [`getopt_partial`] for a command that runs another: options end at the
/// first operand.
pub fn getopt_leading<'a>(
    table: &[Spec],
    args: &'a [OsString],
) -> (Parsed<'a>, Result<(), OsString>) {
    partial(table, args, true)
}

fn partial<'a>(
    table: &[Spec],
    args: &'a [OsString],
    stop_at_operand: bool,
) -> (Parsed<'a>, Result<(), OsString>) {
    let mut parsed = Parsed::default();
    let result = read(table, args, stop_at_operand, |_| false, &mut parsed);
    (parsed, result)
}

fn read<'a>(
    table: &[Spec],
    args: &'a [OsString],
    stop_at_operand: bool,
    operand: impl Fn(&[u8]) -> bool,
    result: &mut Parsed<'a>,
) -> Result<(), OsString> {
    let mut words = args.iter().map(OsString::as_os_str);
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if word == "-" || !word.as_bytes().starts_with(b"-") || operand(word.as_bytes()) {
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
                    return Err(format!("option '--{name}' doesn't allow an argument").into())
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
            while let Some((&byte, rest)) = cluster.split_first() {
                let ch = char::from(byte);
                let spec = table
                    .iter()
                    .find(|s| ch.is_ascii() && s.short == Some(ch))
                    .ok_or_else(|| quoted("invalid option -- '", &cluster[..1], "'"))?;
                cluster = rest;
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
    Ok(())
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
