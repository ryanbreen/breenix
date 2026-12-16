use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use std::io::{self, Write};
use std::process::ExitCode;

const HELP: &str = r#"Usage: uniq [OPTION]... [INPUT [OUTPUT]]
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

fn main() -> ExitCode {
    let diag = Diagnostics("uniq");
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();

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
            while matches!(s.first(), Some(b' ' | b'\t')) {
                s = &s[1..]
            }
            if s.is_empty() {
                break;
            }
            let end = s
                .iter()
                .position(|b| matches!(b, b' ' | b'\t'))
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
    let mut end = b'\n';
    for o in p.options {
        let val = o.value.and_then(|x| x.to_str());
        let number = || {
            val.unwrap_or_default().parse::<usize>().map_err(|_| {
                io::Error::other(format!("invalid number: ‘{}’", val.unwrap_or_default()))
            })
        };
        match o.name {
            "count" => count = true,
            "unique" => single = true,
            "repeated" => repeated = true,
            "duplicates" | "all-repeated" => {
                all = true;
                method = val.unwrap_or("none")
            }
            "group" => {
                group = true;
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
    if !(matches!(method, "prepend" | "separate")
        || group && matches!(method, "both" | "append")
        || !group && method == "none")
    {
        return Err(io::Error::other("invalid grouping method"));
    }
    if p.operands.len() > 2 {
        return Err(io::Error::other(format!(
            "extra operand ‘{}’",
            p.operands[2].to_string_lossy()
        )));
    }
    let input: Box<dyn BufRead> = match p.operands.first() {
        Some(&path) if path != "-" => Box::new(BufReader::new(File::open(path)?)),
        _ => Box::new(io::stdin().lock()),
    };
    let emit = |out: &mut dyn Write| -> io::Result<()> {
        let mut first = None::<Vec<u8>>;
        let mut n = 0u64;
        let mut printed = false;
        let line = |w: &mut dyn Write, s: &[u8]| w.write_all(s).and_then(|()| w.write_all(&[end]));
        // Keep only the first record until a second one proves a duplicate.
        for item in input.split(end).map(Some).chain(std::iter::once(None)) {
            let current = item.transpose()?;
            if let Some(prev) = &first {
                if let Some(next) = &current {
                    if cmp.same(prev, next) {
                        n += 1;
                        if group || all && !single {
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
                if !(all || group || repeated && n == 1 || single && n > 1) {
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
                if group {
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
