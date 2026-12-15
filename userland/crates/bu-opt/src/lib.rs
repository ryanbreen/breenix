//! Table-driven option parsing. Pass arguments after argv[0].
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
}

impl Spec {
    pub const fn new(name: &'static str, short: Option<char>, arg: Arg) -> Self {
        Self { name, short, arg }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct OptionValue<'a> {
    pub name: &'static str,
    pub value: Option<&'a str>,
}

#[derive(Debug, Default)]
pub struct Parsed<'a> {
    pub options: Vec<OptionValue<'a>>,
    pub operands: Vec<&'a str>,
}

fn long(table: &[Spec], word: &str) -> Result<usize, String> {
    let prefix = word.split_once('=').map_or(word, |(name, _)| name);
    if let Some(index) = table.iter().position(|s| s.name == prefix) {
        return Ok(index);
    }
    let mut matches = table
        .iter()
        .enumerate()
        .filter(|(_, s)| !prefix.is_empty() && s.name.starts_with(prefix));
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
pub fn getopt_long<'a>(table: &[Spec], args: &'a [String]) -> Result<Parsed<'a>, String> {
    parse(table, args, std::env::var_os("POSIXLY_CORRECT").is_some())
}

/// Set stop_at_operand for a leading '+' in a short option specification.
/// Preserve order within both lists. A required argument consumes even a
/// literal "--", while an optional argument must share the option's word.
pub fn parse<'a>(
    table: &[Spec],
    args: &'a [String],
    stop_at_operand: bool,
) -> Result<Parsed<'a>, String> {
    let mut result = Parsed::default();
    let mut words = args.iter().map(String::as_str);
    while let Some(word) = words.next() {
        if word == "--" {
            break;
        }
        if word == "-" || !word.starts_with('-') {
            result.operands.push(word);
            if stop_at_operand {
                break;
            }
            continue;
        }
        if let Some(body) = word.strip_prefix("--") {
            let spec = &table[long(table, body)?];
            let name = spec.name;
            let attached = body.split_once('=').map(|(_, v)| v);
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
            let mut cluster = word[1..].chars();
            while let Some(ch) = cluster.next() {
                let spec = table
                    .iter()
                    .find(|s| s.short == Some(ch))
                    .ok_or_else(|| format!("invalid option -- '{ch}'"))?;
                let value = match spec.arg {
                    Arg::Flag => None,
                    _ if !cluster.as_str().is_empty() => Some(cluster.as_str()),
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
