#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::{self, Write};
use std::process::ExitCode;

const HELP: &str = r#"Usage: uniq [OPTION]... [INPUT [OUTPUT]]
  -NUM skips fields. +NUM skips characters in traditional mode.
Compare neighboring records. Print the first of each run by default.
  -c count records   -d repeated runs only   -u singletons only
  -D print every duplicate   --all-repeated[=none|prepend|separate]
  --group[=separate|prepend|append|both] delimit all runs
  -f N skip fields   -s N skip bytes   -w N compare at most N bytes
  -i fold case       -z end records with NUL
  --help  Show usage     --version  Show release
"#;
const OPTIONS: &[Spec] = &[
    Spec::new("count", Some('c'), Arg::Flag),
    Spec::new("repeated", Some('d'), Arg::Flag),
    Spec::new("duplicates", Some('D'), Arg::Flag),
    Spec::new("all-repeated", None, Arg::Optional),
    Spec::new("group", None, Arg::Optional),
    Spec::new("skip-fields", Some('f'), Arg::Required),
    Spec::new("skip-chars", Some('s'), Arg::Required),
    Spec::new("check-chars", Some('w'), Arg::Required),
    Spec::new("ignore-case", Some('i'), Arg::Flag),
    Spec::new("unique", Some('u'), Arg::Flag),
    Spec::new("zero-terminated", Some('z'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    let diag = Diagnostics("uniq");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let mut args: Vec<_> = argv.skip(1).collect();

    let plus = matches!(
        std::env::var("_POSIX2_VERSION").as_deref(),
        Ok("199209" | "200809")
    );
    let mut value = false;
    let mut input = false;
    for word in &mut args {
        if value {
            value = false;
            continue;
        }
        if word == "--" {
            break;
        }
        let raw = word.as_encoded_bytes();
        match raw {
            [sign @ (b'-' | b'+'), digits @ ..]
                if !digits.is_empty()
                    && digits.iter().all(u8::is_ascii_digit)
                    && (*sign == b'-' || (plus && !input)) =>
            {
                let flag = if *sign == b'-' { 'f' } else { 's' };
                *word = format!("-{flag}{}", &word.to_str().unwrap()[1..]).into();
            }
            [b'-', b'-', long @ ..] => {
                value = !long.contains(&b'=')
                    && matches!(bu_opt::long_option(OPTIONS, long), Ok((_, Arg::Required)))
            }
            [b'-', short @ ..] if !short.is_empty() => {
                value = short.iter().position(|b| b"fsw".contains(b)) == Some(short.len() - 1)
            }
            _ => {
                input = true;
                if std::env::var_os("POSIXLY_CORRECT").is_some() {
                    break;
                }
            }
        }
    }
    let parsed = match bu_opt::getopt_long(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => return diag.usage(e, 1),
    };
    for o in &parsed.options {
        match o.name {
            "help" => return diag.help(HELP, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    match run(parsed) {
        Ok(status) => status.into(),
        Err(e) => diag.error(e, 1),
    }
}

use std::fs::File;
use std::io::{BufRead, BufReader};

#[derive(Default)]
struct Compare {
    fields: usize,
    skip: usize,
    width: Option<usize>,
    fold: bool,
}
impl Compare {
    fn key<'a>(&self, mut s: &'a [u8]) -> &'a [u8] {
        for _ in 0..self.fields {
            while matches!(s.first(), Some(b' ' | b'\t' | b'\n')) {
                s = &s[1..]
            }
            if s.is_empty() {
                break;
            }
            let end = s
                .iter()
                .position(|b| matches!(b, b' ' | b'\t' | b'\n'))
                .unwrap_or(s.len());
            s = &s[end..]
        }
        s = s.get(self.skip..).unwrap_or_default();
        &s[..self.width.unwrap_or(s.len()).min(s.len())]
    }
    fn same(&self, a: &[u8], b: &[u8]) -> bool {
        let (a, b) = (self.key(a), self.key(b));
        if self.fold {
            a.eq_ignore_ascii_case(b)
        } else {
            a == b
        }
    }
}

fn run(p: bu_opt::Parsed) -> io::Result<u8> {
    let mut cmp = Compare::default();
    let (mut count, mut repeated, mut single, mut all, mut group) =
        (false, false, false, false, false);
    let mut method = "none";
    let mut method_arg = None;
    let mut end = b'\n';
    for o in p.options {
        let val = o.value.map(|x| x.to_str().unwrap_or_default());
        let number = || {
            val.unwrap_or_default().parse::<usize>().map_err(|_| {
                io::Error::other(format!(
                    "invalid number: ‘{}’",
                    bu_diag::option_value(o.value.unwrap())
                ))
            })
        };
        match o.name {
            "count" => count = true,
            "unique" => single = true,
            "repeated" => repeated = true,
            "duplicates" | "all-repeated" => {
                all = true;
                method_arg = o.value;
                method = val.unwrap_or("none")
            }
            "group" => {
                group = true;
                method_arg = o.value;
                method = val.unwrap_or("separate")
            }
            "ignore-case" => cmp.fold = true,
            "skip-fields" => cmp.fields = number()?,
            "skip-chars" => cmp.skip = number()?,
            "check-chars" => cmp.width = Some(number()?),
            "zero-terminated" => end = 0,
            _ => {}
        }
    }
    if group && (count || repeated || single || all) {
        return Err(io::Error::other("grouping and printing repeat counts/repeated lines/unique lines are mutually exclusive"));
    }
    if all && count {
        return Err(io::Error::other(
            "printing all duplicated lines and repeat counts is meaningless",
        ));
    }
    if !method.is_empty() {
        if let Some(full) = ["prepend", "separate", "append", "both", "none"]
            .into_iter()
            .find(|v| v.starts_with(method))
        {
            method = full;
        }
    }
    if !(matches!(method, "prepend" | "separate")
        || group && matches!(method, "both" | "append")
        || !group && method == "none")
    {
        let (name, choices) = if group {
            (
                "group",
                "  - ‘prepend’\n  - ‘append’\n  - ‘separate’\n  - ‘both’",
            )
        } else {
            ("all-repeated", "  - ‘none’\n  - ‘prepend’\n  - ‘separate’")
        };
        Diagnostics("uniq").usage(
            format!(
                "invalid argument ‘{}’ for ‘--{name}’\nValid arguments are:\n{choices}",
                bu_diag::option_value(method_arg.unwrap_or_default())
            ),
            1,
        );
        return Ok(1);
    }
    if p.operands.len() > 2 {
        return Err(io::Error::other(format!(
            "extra operand ‘{}’",
            bu_quote::diagnostic(p.operands[2])
        )));
    }
    let input: Box<dyn BufRead> = match p.operands.first() {
        Some(&path) if path != "-" => Box::new(BufReader::new(File::open(path).map_err(|e| {
            io::Error::other(format!(
                "{}: {}",
                bu_diag::input_name(path),
                bu_diag::file_error(&e)
            ))
        })?)),
        _ => Box::new(io::stdin().lock()),
    };
    let emit = |out: &mut dyn Write| -> io::Result<()> {
        let mut first = None::<Vec<u8>>;
        let mut n = 0u64;
        let mut printed = false;
        let line = |w: &mut dyn Write, s: &[u8]| w.write_all(s).and_then(|()| w.write_all(&[end]));
        // Plain uniq can publish the first record without waiting for a duplicate.
        let immediate = !(count || repeated || single || all || group);
        for item in input.split(end).map(Some).chain(std::iter::once(None)) {
            let current = item.transpose()?;
            if let Some(prev) = &first {
                if let Some(next) = &current {
                    if cmp.same(prev, next) {
                        n += 1;
                        if all && single {
                            line(out, prev)?;
                            first = current;
                        } else if group || all {
                            if all && n == 2 {
                                if method == "prepend" || method == "separate" && printed {
                                    line(out, &[])?
                                }
                                line(out, prev)?;
                                printed = true;
                            }
                            line(out, next)?
                        }
                        continue;
                    }
                }
                if !(immediate || all || group || repeated && n == 1 || single && n > 1) {
                    if count {
                        write!(out, "{n:7} ")?
                    }
                    line(out, prev)?
                }
                if matches!(method, "append" | "both") {
                    line(out, &[])?
                }
            }
            if let Some(next) = &current {
                if immediate {
                    line(out, next)?;
                } else if group {
                    if method == "prepend"
                        || method == "both" && !printed
                        || method == "separate" && printed
                    {
                        line(out, &[])?
                    }
                    line(out, next)?;
                    printed = true;
                }
            }
            first = current;
            n = 1;
        }
        Ok(())
    };
    if let Some(&path) = p.operands.get(1).filter(|s| **s != "-") {
        bu_io::buffered(File::create(path)?, |w| emit(w))?
    } else {
        bu_io::stdout(|w| emit(w))?
    }
    Ok(0)
}
