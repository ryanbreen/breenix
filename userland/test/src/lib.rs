//! Expression evaluator shared by test and its closing-bracket form.
use bu_diag::{Diagnostics, SUCCESS, TROUBLE};
use bu_opt::Info;
use bu_quote::Style;
use std::cmp::Ordering;
use std::fs::{self, Metadata};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::process::ExitCode;

const HELP: &str = "\
Usage: [ EXPRESSION ]
Return 0 for true, 1 for false or 2 for an invalid expression.
Separate every operand, operator and bracket with spaces.
  -n STRING, -z STRING         Check for nonempty or empty text
  STRING = STRING              Compare text with =, !=, < or >
  N -eq M                      Compare integers with -eq -ne -lt -le -gt -ge
  -e FILE, -d FILE, -f FILE    Check existence, directory or regular file
  A -ef B, A -nt B, A -ot B    Compare identity or modification times
  ! EXPR, ( EXPR )             Negate or group a condition
  EXPR -a EXPR, EXPR -o EXPR   Combine conditions with AND or OR
  --help, --version            Show this guide or the version without a closing bracket
";

pub fn run(bracket: bool) -> ExitCode {
    let mut args = std::env::args();
    let path = args.next().unwrap_or_default();
    let name = path.rsplit('/').next().unwrap_or_default();
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, TROUBLE);
    }
    let words: Vec<_> = args.collect();
    let mut expr: Vec<_> = words.iter().map(String::as_str).collect();
    if bracket {
        match bu_opt::information(std::env::args_os().skip(1)) {
            Some(Info::Help) => return diag.help(HELP, SUCCESS),
            Some(Info::Version) => {
                return Diagnostics("[").version(env!("CARGO_PKG_VERSION"), SUCCESS)
            }
            None => {}
        }
        if expr.pop() != Some("]") {
            return diag.error("missing ‘]’", TROUBLE);
        }
    }
    match evaluate(&expr) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => diag.error(e, TROUBLE),
    }
}

type Condition = Result<bool, String>;

fn quote(s: &str) -> String {
    Style::Locale.quote(s)
}

fn mtime(file: &Metadata) -> (i64, i64) {
    (file.mtime(), file.mtime_nsec())
}

fn file_pair(a: &str, op: &str, b: &str) -> bool {
    let left = fs::metadata(a).ok();
    let right = fs::metadata(b).ok();
    match op {
        "-ef" => left
            .zip(right)
            .is_some_and(|(x, y)| (x.dev(), x.ino()) == (y.dev(), y.ino())),
        "-nt" => left.as_ref().map(mtime) > right.as_ref().map(mtime),
        "-ot" => left.as_ref().map(mtime) < right.as_ref().map(mtime),
        _ => unreachable!(),
    }
}

fn unary(op: &str, arg: &str) -> Condition {
    match op {
        "-n" => return Ok(!arg.is_empty()),
        "-z" => return Ok(arg.is_empty()),
        "-h" | "-L" => return Ok(fs::symlink_metadata(arg).is_ok_and(|f| f.is_symlink())),
        "-r" => return Ok(bu_sys::access(arg, bu_sys::R_OK).is_ok()),
        "-w" => return Ok(bu_sys::access(arg, bu_sys::W_OK).is_ok()),
        "-x" => return Ok(bu_sys::access(arg, bu_sys::X_OK).is_ok()),
        "-t" => {
            let (negative, digits) = decimal(arg)?;
            let fd = if digits.is_empty() {
                Some(0)
            } else {
                digits.parse::<u32>().ok()
            };
            return Ok(!negative && fd.is_some_and(bu_sys::isatty_fd));
        }
        "-b" | "-c" | "-d" | "-e" | "-f" | "-g" | "-G" | "-k" | "-N" | "-O" | "-p" | "-s"
        | "-S" | "-u" => {}
        _ => return Err(format!("{}: unary operator expected", quote(op))),
    }
    let Ok(f) = fs::metadata(arg) else {
        return Ok(false);
    };
    Ok(match op {
        "-b" => f.file_type().is_block_device(),
        "-c" => f.file_type().is_char_device(),
        "-d" => f.is_dir(),
        "-e" => true,
        "-f" => f.is_file(),
        "-g" => f.mode() & 0o2000 != 0,
        "-G" => f.gid() == bu_sys::effective_gid(),
        "-k" => f.mode() & 0o1000 != 0,
        "-N" => mtime(&f) > (f.atime(), f.atime_nsec()),
        "-O" => f.uid() == bu_sys::user_ids().1,
        "-p" => f.file_type().is_fifo(),
        "-s" => f.len() != 0,
        "-S" => f.file_type().is_socket(),
        "-u" => f.mode() & 0o4000 != 0,
        _ => unreachable!(),
    })
}

// Compare signs and significant digits so integer size is limited only by argv.
fn decimal(input: &str) -> Result<(bool, &str), String> {
    let s = input.trim_ascii();
    let magnitude = s.strip_prefix(['+', '-']).unwrap_or(s);
    if magnitude.is_empty() || !magnitude.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid integer {}", quote(input)));
    }
    let digits = magnitude.trim_start_matches('0');
    Ok((s.starts_with('-') && !digits.is_empty(), digits))
}

fn compare(a: &str, b: &str) -> Result<Ordering, String> {
    let (neg_a, x) = decimal(a)?;
    let (neg_b, y) = decimal(b)?;
    let magnitude = (x.len(), x).cmp(&(y.len(), y));
    Ok(neg_b.cmp(&neg_a).then(if neg_a {
        magnitude.reverse()
    } else {
        magnitude
    }))
}

fn numeric(op: &str) -> bool {
    matches!(op, "-eq" | "-ne" | "-gt" | "-ge" | "-lt" | "-le")
}

fn binary(op: &str) -> bool {
    numeric(op) || matches!(op, "=" | "==" | "!=" | "<" | ">" | "-ef" | "-ot" | "-nt")
}

fn pair(a: &str, op: &str, b: &str) -> Condition {
    Ok(match op {
        "=" | "==" => a == b,
        "!=" => a != b,
        "<" => a < b,
        ">" => a > b,
        "-ef" | "-ot" | "-nt" => file_pair(a, op, b),
        "-eq" => compare(a, b)?.is_eq(),
        "-ne" => compare(a, b)?.is_ne(),
        "-lt" => compare(a, b)?.is_lt(),
        "-le" => compare(a, b)?.is_le(),
        "-gt" => compare(a, b)?.is_gt(),
        "-ge" => compare(a, b)?.is_ge(),
        _ => unreachable!(),
    })
}

fn evaluate(args: &[&str]) -> Condition {
    // Short expressions use argument count to resolve operator-like strings.
    match args {
        [] => return Ok(false),
        [s] => return Ok(!s.is_empty()),
        ["!", s] => return Ok(s.is_empty()),
        [op, s] => return unary(op, s),
        [a, op, b] if binary(op) => return pair(a, op, b),
        ["!", rest @ ..] if args.len() <= 4 => return Ok(!evaluate(rest)?),
        ["(", s, ")"] => return Ok(!s.is_empty()),
        [_, op, _] if !matches!(*op, "-a" | "-o") => {
            return Err(format!("{}: binary operator expected", quote(op)))
        }
        _ => {}
    }
    let mut words = Words(args);
    let value = words.expression(0)?;
    if let Some(arg) = words.0.first() {
        return Err(format!("extra argument {}", quote(arg)));
    }
    Ok(value)
}

struct Words<'a>(&'a [&'a str]);

impl<'a> Words<'a> {
    fn take(&mut self) -> Result<&'a str, String> {
        let (word, rest) = self.0.split_first().ok_or("argument expected")?;
        self.0 = rest;
        Ok(word)
    }

    fn eat(&mut self, token: &str) -> bool {
        if self.0.first() != Some(&token) {
            return false;
        }
        self.0 = &self.0[1..];
        true
    }

    // AND binds tighter than OR. Always parse both sides to detect syntax errors.
    fn expression(&mut self, depth: usize) -> Condition {
        let mut result = false;
        loop {
            let mut term = self.primary(depth)?;
            while self.eat("-a") {
                term &= self.primary(depth)?;
            }
            result |= term;
            if !self.eat("-o") {
                return Ok(result);
            }
        }
    }

    fn comparison(&mut self, left: &str) -> Condition {
        let op = self.take()?;
        if numeric(op) && self.eat("-l") {
            pair(left, op, &self.take()?.len().to_string())
        } else {
            pair(left, op, self.take()?)
        }
    }

    fn primary(&mut self, depth: usize) -> Condition {
        let mut invert = false;
        while self.0.len() > 1 && !binary(self.0[1]) && self.eat("!") {
            invert = !invert;
        }
        let first = self.take()?;
        let value = match self.0 {
            [op, _, ..] if binary(op) => self.comparison(first)?,
            [_, op, ..] if first == "-l" && numeric(op) => {
                let left = self.take()?.len().to_string();
                self.comparison(&left)?
            }
            _ if first == "(" => {
                if depth >= 256 {
                    return Err("too many nested groups".into());
                }
                let group = self.expression(depth + 1)?;
                if !self.eat(")") {
                    return Err("missing ‘)’".into());
                }
                group
            }
            _ if first.starts_with('-') && first.len() == 2 => {
                let arg = self
                    .take()
                    .map_err(|_| format!("missing argument after {}", quote(first)))?;
                unary(first, arg)?
            }
            _ => !first.is_empty(),
        };
        Ok(invert ^ value)
    }
}
