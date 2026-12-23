//! Expression evaluator shared by test and its closing-bracket form.
#![forbid(unsafe_code)]
use bu_diag::{Diagnostics, SUCCESS, TROUBLE};
use bu_opt::Info;
use bu_quote::Style;
use std::cmp::Ordering;
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::os::unix::ffi::OsStrExt;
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
  -L FILE, -h FILE             Check for a symbolic link
  -b, -c, -p, -S FILE          Check for a block or character device, pipe, or socket
  -s FILE, -N FILE             Check for a size above zero, or a change since the last read
  -r FILE, -w FILE, -x FILE    Check for read, write, or execute permission
  -O FILE, -G FILE             Check that you, or your group, own a file
  -u FILE, -g FILE, -k FILE    Check for the set-user-ID, set-group-ID, or sticky bit
  -t FD                        Check that a descriptor is open on a terminal
  A -ef B, A -nt B, A -ot B    Compare identity or modification times
  ! EXPR, ( EXPR )             Negate or group a condition
  EXPR -a EXPR, EXPR -o EXPR   Combine conditions with AND or OR
  --help, --version            Show this guide or the version without a closing bracket
";

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args(false, env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    bracket: bool,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let mut args = argv;
    let path = args.next().unwrap_or_default();
    let name = std::path::Path::new(&path)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(if bracket { "[" } else { "test" });
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, TROUBLE);
    }
    let words: Vec<_> = args.collect();
    let mut expr: Vec<_> = words.iter().map(|word| word.as_bytes()).collect();
    if bracket {
        match bu_opt::information(words.iter().cloned()) {
            Some(Info::Help) => return diag.help(HELP, SUCCESS),
            Some(Info::Version) => return Diagnostics("[").version(version, SUCCESS),
            None => {}
        }
        if expr.pop() != Some(b"]".as_slice()) {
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

fn quote(s: &[u8]) -> String {
    String::from_utf8(Style::Locale.quote_bytes(s)).expect("locale quoting escapes invalid bytes")
}

fn mtime(file: &Metadata) -> (i64, i64) {
    (file.mtime(), file.mtime_nsec())
}

/// Compare two files with `-ef`, `-nt`, or `-ot`.
pub fn file_pair(a: &[u8], op: &[u8], b: &[u8]) -> bool {
    let left = fs::metadata(OsStr::from_bytes(a)).ok();
    let right = fs::metadata(OsStr::from_bytes(b)).ok();
    match op {
        b"-ef" => left
            .zip(right)
            .is_some_and(|(x, y)| (x.dev(), x.ino()) == (y.dev(), y.ino())),
        b"-nt" => left.as_ref().map(mtime) > right.as_ref().map(mtime),
        b"-ot" => left.as_ref().map(mtime) < right.as_ref().map(mtime),
        _ => unreachable!(),
    }
}

/// Apply a unary operator such as `-f`. The error says why it cannot be.
pub fn unary(op: &[u8], arg: &[u8]) -> Condition {
    match op {
        b"-n" => return Ok(!arg.is_empty()),
        b"-z" => return Ok(arg.is_empty()),
        b"-h" | b"-L" => {
            return Ok(fs::symlink_metadata(OsStr::from_bytes(arg)).is_ok_and(|f| f.is_symlink()))
        }
        b"-r" => return Ok(bu_sys::check_access(arg, bu_sys::Access::READ).is_ok()),
        b"-w" => return Ok(bu_sys::check_access(arg, bu_sys::Access::WRITE).is_ok()),
        b"-x" => return Ok(bu_sys::check_access(arg, bu_sys::Access::EXECUTE).is_ok()),
        b"-t" => {
            let (negative, digits) = decimal(arg)?;
            let fd = if digits.is_empty() {
                Some(0)
            } else {
                digits.parse::<u32>().ok()
            };
            return Ok(!negative && fd.is_some_and(bu_sys::isatty_fd));
        }
        b"-b" | b"-c" | b"-d" | b"-e" | b"-f" | b"-g" | b"-G" | b"-k" | b"-N" | b"-O" | b"-p"
        | b"-s" | b"-S" | b"-u" => {}
        _ => return Err(format!("{}: unary operator expected", quote(op))),
    }
    let Ok(f) = fs::metadata(OsStr::from_bytes(arg)) else {
        return Ok(false);
    };
    Ok(match op {
        b"-b" => f.file_type().is_block_device(),
        b"-c" => f.file_type().is_char_device(),
        b"-d" => f.is_dir(),
        b"-e" => true,
        b"-f" => f.is_file(),
        b"-g" => f.mode() & 0o2000 != 0,
        b"-G" => f.gid() == bu_sys::effective_gid(),
        b"-k" => f.mode() & 0o1000 != 0,
        b"-N" => mtime(&f) > (f.atime(), f.atime_nsec()),
        b"-O" => f.uid() == bu_sys::user_ids().1,
        b"-p" => f.file_type().is_fifo(),
        b"-s" => f.len() != 0,
        b"-S" => f.file_type().is_socket(),
        b"-u" => f.mode() & 0o4000 != 0,
        _ => unreachable!(),
    })
}

// Compare signs and significant digits so integer size is limited only by argv.
fn decimal(input: &[u8]) -> Result<(bool, &str), String> {
    let s = std::str::from_utf8(input)
        .map_err(|_| format!("invalid integer {}", quote(input)))?
        .trim_ascii();
    let magnitude = s.strip_prefix(['+', '-']).unwrap_or(s);
    if magnitude.is_empty() || !magnitude.bytes().all(|b| b.is_ascii_digit()) {
        return Err(format!("invalid integer {}", quote(input)));
    }
    let digits = magnitude.trim_start_matches('0');
    Ok((s.starts_with('-') && !digits.is_empty(), digits))
}

fn compare(a: &[u8], b: &[u8]) -> Result<Ordering, String> {
    let (neg_a, x) = decimal(a)?;
    let (neg_b, y) = decimal(b)?;
    let magnitude = (x.len(), x).cmp(&(y.len(), y));
    Ok(neg_b.cmp(&neg_a).then(if neg_a {
        magnitude.reverse()
    } else {
        magnitude
    }))
}

fn numeric(op: &[u8]) -> bool {
    matches!(op, b"-eq" | b"-ne" | b"-gt" | b"-ge" | b"-lt" | b"-le")
}

fn binary(op: &[u8]) -> bool {
    numeric(op)
        || matches!(
            op,
            b"=" | b"==" | b"!=" | b"<" | b">" | b"-ef" | b"-ot" | b"-nt"
        )
}

fn pair(a: &[u8], op: &[u8], b: &[u8]) -> Condition {
    Ok(match op {
        b"=" | b"==" => a == b,
        b"!=" => a != b,
        b"<" => a < b,
        b">" => a > b,
        b"-ef" | b"-ot" | b"-nt" => file_pair(a, op, b),
        b"-eq" => compare(a, b)?.is_eq(),
        b"-ne" => compare(a, b)?.is_ne(),
        b"-lt" => compare(a, b)?.is_lt(),
        b"-le" => compare(a, b)?.is_le(),
        b"-gt" => compare(a, b)?.is_gt(),
        b"-ge" => compare(a, b)?.is_ge(),
        _ => unreachable!(),
    })
}

fn evaluate(args: &[&[u8]]) -> Condition {
    // Short expressions use argument count to resolve operator-like strings.
    match args {
        [] => return Ok(false),
        [s] => return Ok(!s.is_empty()),
        [b"!", s] => return Ok(s.is_empty()),
        [left, op] if binary(op) && !left.starts_with(b"-") => {
            return Err(format!("missing argument after {}", quote(op)))
        }
        [op, s] => return unary(op, s),
        [a, op, b] if binary(op) => return pair(a, op, b),
        [b"!", rest @ ..] if args.len() <= 4 => return Ok(!evaluate(rest)?),
        [b"(", s, b")"] => return Ok(!s.is_empty()),
        [_, op, _] if !matches!(*op, b"-a" | b"-o") => {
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

struct Words<'a>(&'a [&'a [u8]]);

impl<'a> Words<'a> {
    fn take(&mut self) -> Result<&'a [u8], String> {
        let (word, rest) = self.0.split_first().ok_or("argument expected")?;
        self.0 = rest;
        Ok(word)
    }

    fn eat(&mut self, token: &[u8]) -> bool {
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
            while self.eat(b"-a") {
                term &= self.primary(depth)?;
            }
            result |= term;
            if !self.eat(b"-o") {
                return Ok(result);
            }
        }
    }

    fn comparison(&mut self, left: &[u8]) -> Condition {
        let op = self.take()?;
        if numeric(op) && self.eat(b"-l") {
            pair(left, op, self.take()?.len().to_string().as_bytes())
        } else {
            pair(left, op, self.take()?)
        }
    }

    fn primary(&mut self, depth: usize) -> Condition {
        let mut invert = false;
        while self.0.len() > 1 && !binary(self.0[1]) && self.eat(b"!") {
            invert = !invert;
        }
        let first = self.take()?;
        let value = match self.0 {
            // The word in a group can look like an operator.
            [word, b")", rest @ ..] if first == b"(" => {
                self.0 = rest;
                !word.is_empty()
            }
            [op, _, ..] if binary(op) => self.comparison(first)?,
            [_, op, ..] if first == b"-l" && numeric(op) => {
                let left = self.take()?.len().to_string();
                self.comparison(left.as_bytes())?
            }
            _ if first == b"(" => {
                if depth >= 256 {
                    return Err("too many nested groups".into());
                }
                let group = self.expression(depth + 1)?;
                if !self.eat(b")") {
                    return Err("missing ‘)’".into());
                }
                group
            }
            _ if first.starts_with(b"-") && first.len() == 2 => {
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
