use super::*;
use std::{ffi::OsString, io::Read, os::unix::ffi::OsStringExt};
use Expr::*;

fn number(s: &str) -> Result<Number> {
    let digits = s.strip_prefix(['+', '-']).unwrap_or(s);
    let n = digits
        .parse::<u64>()
        .map_err(|_| format!("invalid argument ‘{s}’"))?;
    Ok(Number(s.chars().next().unwrap(), i128::from(n)))
}
struct Parser<'a> {
    args: &'a [OsString],
    plan: Plan,
    syntax: &'a str,
    delete: bool,
    prune: bool,
    explicit_depth: bool,
    files: bool,
    prompt: bool,
}
impl<'a> Parser<'a> {
    fn peek(&self) -> &'a str {
        self.args.first().and_then(|a| a.to_str()).unwrap_or("")
    }
    fn take(&mut self, op: &str) -> Result<&'a str> {
        self.operand(op)?
            .to_str()
            .ok_or_else(|| format!("invalid text for {op}"))
    }
    fn operand(&mut self, op: &str) -> Result<&'a OsStr> {
        let (word, rest) = self
            .args
            .split_first()
            .ok_or_else(|| format!("missing argument to ‘{op}’"))?;
        self.args = rest;
        Ok(word)
    }
    fn expression(&mut self, prec: u8, nesting: usize) -> Result<Expr> {
        if nesting > 256 {
            return Err("expression too deeply nested".into());
        }
        if prec == 3 {
            let op = self.take("expression")?;
            return match op {
                "!" | "-not" => Ok(Not(Box::new(self.expression(3, nesting + 1)?))),
                "(" => {
                    let x = self.expression(0, nesting + 1)?;
                    if self.take("(")? != ")" {
                        return Err("expected ')'".into());
                    }
                    Ok(x)
                }
                ")" | "," | "-a" | "-and" | "-o" | "-or" => {
                    Err(format!("unexpected operator ‘{op}’"))
                }
                _ => self.primary(op),
            };
        }
        let mut terms = vec![self.expression(prec + 1, nesting)?];
        while !self.args.is_empty() && self.peek() != ")" {
            let rank = match self.peek() {
                "," => 0,
                "-o" | "-or" => 1,
                _ => 2,
            };
            if rank != prec {
                break;
            }
            if rank < 2 || matches!(self.peek(), "-a" | "-and") {
                self.args = &self.args[1..]
            }
            terms.push(self.expression(prec + 1, nesting)?);
        }
        if terms.len() == 1 {
            return Ok(terms.pop().unwrap());
        }
        // Reorder only contiguous runs of pure predicates. Output, errors and
        // traversal controls are barriers even at the highest optimization level.
        if prec != 0 {
            let level = self.plan.level;
            for run in terms.split_mut(|x| cost(x, level).is_none()) {
                run.sort_by_key(|x| cost(x, level));
            }
        }
        Ok(match prec {
            0 => Comma(terms),
            1 => Or(terms),
            _ => And(terms),
        })
    }
    fn primary(&mut self, op: &str) -> Result<Expr> {
        match op {
            "-false" => return Ok(Const(false)),
            "-true" | "-noleaf" | "-warn" | "-nowarn" => (),
            "-maxdepth" | "-mindepth" => {
                let v = self
                    .take(op)?
                    .parse()
                    .map_err(|_| format!("{op} requires a non-negative integer"))?;
                if op == "-maxdepth" {
                    self.plan.max = v
                } else {
                    self.plan.min = v
                }
            }
            "-depth" | "-d" => {
                self.plan.depth = true;
                self.explicit_depth = true
            }
            "-daystart" => self.plan.daystart = true,
            "-mount" | "-xdev" => self.plan.walk.one_file_system = true,
            "-ignore_readdir_race" | "-noignore_readdir_race" => {
                self.plan.ignore_race = op == "-ignore_readdir_race"
            }
            "-follow" => self.plan.walk.follow = Follow::Logical,
            "-files0-from" => {
                if self.files || !self.plan.roots.is_empty() {
                    return Err("cannot combine -files0-from with other starting points".into());
                }
                let file = self.operand(op)?;
                let mut data = vec![];
                bu_io::input(file)
                    .and_then(|mut f| f.read_to_end(&mut data))
                    .map_err(|e| e.to_string())?;
                self.files = true;
                for path in data.split_inclusive(|&b| b == 0) {
                    let name = path.strip_suffix(&[0]).unwrap_or(path);
                    if name.is_empty() {
                        return Err("invalid zero-length file name".into());
                    }
                    self.plan
                        .roots
                        .push(OsString::from_vec(name.to_vec()).into());
                }
            }
            "-regextype" => {
                self.syntax = self.take(op)?;
                if !matches!(
                    self.syntax,
                    "emacs"
                        | "findutils-default"
                        | "posix-basic"
                        | "posix-extended"
                        | "posix-awk"
                        | "awk"
                        | "egrep"
                        | "grep"
                        | "posix-egrep"
                        | "gnu-awk"
                        | "sed"
                        | "ed"
                        | "posix-minimal-basic"
                ) {
                    return Err(format!("Unknown regular expression type ‘{}’", self.syntax));
                }
            }
            "-regex" | "-iregex" => {
                let mut pattern = self.operand(op)?.as_bytes().to_vec();
                let basic = matches!(
                    self.syntax,
                    "emacs"
                        | "findutils-default"
                        | "grep"
                        | "posix-basic"
                        | "sed"
                        | "ed"
                        | "posix-minimal-basic"
                );
                if matches!(self.syntax, "emacs" | "findutils-default") {
                    pattern = emacs(&pattern)
                }
                let re = bu_regex::Regex::new_bytes(
                    &pattern,
                    bu_regex::Options {
                        extended: !basic,
                        icase: op == "-iregex",
                        sed: self.syntax == "sed",
                        ..Default::default()
                    },
                )
                .map_err(|e| {
                    format!(
                        "failed to compile regular expression ‘{}’: {e}",
                        pattern.diagnostic()
                    )
                })?;
                return Ok(Expr::Regex(Box::new(re)));
            }
            "-name" | "-iname" | "-path" | "-ipath" | "-wholename" | "-iwholename" | "-lname"
            | "-ilname" => {
                let fold = op.starts_with("-i");
                let p = self.operand(op)?;
                return Ok(Glob(
                    op.trim_start_matches('-').trim_start_matches('i').into(),
                    p.into(),
                    fold,
                ));
            }
            "-type" | "-xtype" => {
                let types = self.take(op)?;
                if !types
                    .split(',')
                    .all(|s| s.len() == 1 && "bcdflps".contains(s))
                {
                    return Err(format!("Unknown argument to {op}: {types}"));
                }
                return Ok(Type(op == "-xtype", types.into()));
            }
            "-size" => {
                let v = self.take(op)?;
                let unit = match v.as_bytes().last() {
                    Some(b'c') => 1,
                    Some(b'w') => 2,
                    Some(b'b') => 512,
                    Some(b'k') => 1024,
                    Some(b'M') => 1 << 20,
                    Some(b'G') => 1 << 30,
                    _ => return Ok(Size(number(v)?, 512)),
                };
                return Ok(Size(number(&v[..v.len() - 1])?, unit));
            }
            "-perm" => {
                let v = self.take(op)?;
                let mode = v.strip_prefix(['-', '/']).unwrap_or(v);
                let bits = chown::mode(mode, 0, false, 0)
                    .filter(|_| !mode.is_empty())
                    .ok_or_else(|| format!("invalid mode ‘{v}’"))?;
                return Ok(Perm(v.chars().next().unwrap(), bits));
            }
            "-user" | "-group" => {
                let name = self.take(op)?;
                let user = op == "-user";
                let id = if user {
                    chown::user(name).map(|p| p.0)
                } else {
                    chown::group(name)
                }
                .ok_or_else(|| format!("‘{name}’ is not a known {}", &op[1..]))?;
                return Ok(Count(
                    if user { "-uid" } else { "-gid" }.into(),
                    Number('=', id.into()),
                ));
            }
            "-nouser" | "-nogroup" => return Ok(Unknown(op == "-nouser")),
            "-uid" | "-gid" | "-links" | "-inum" => {
                return Ok(Count(op.into(), number(self.take(op)?)?))
            }
            "-readable" => return Ok(Access(bu_sys::R_OK)),
            "-writable" => return Ok(Access(bu_sys::W_OK)),
            "-executable" => return Ok(Access(bu_sys::X_OK)),
            "-fstype" => return Ok(Filesystem(self.take(op)?.into())),
            "-empty" => return Ok(Empty),
            "-samefile" => {
                let m = self.reference(op)?;
                return Ok(Same(m.dev(), m.ino()));
            }
            "-used" => return Ok(Used(number(self.take(op)?)?)),
            "-mtime" | "-mmin" | "-atime" | "-amin" | "-ctime" | "-cmin" => {
                let minute = op.ends_with("min");
                let unit = if minute { 60 } else { 86400 } * 1_000_000_000i128;
                let n = number(self.take(op)?)?;
                let mut base = nanos(self.plan.now);
                if self.plan.daystart {
                    let z = &self.plan.zone;
                    let midnight = z
                        .parse("00:00", self.plan.now)
                        .map_err(|_| "invalid day start")?;
                    base = nanos(midnight) + 86_400_000_000_000;
                    if !minute {
                        base -= 1;
                    }
                }
                // -N compares elapsed time directly. Exact and +N count
                // the minute in progress as minute one.
                if minute && n.0 != '-' {
                    base += unit - 1;
                }
                return Ok(Age(op.as_bytes()[1] as char, n, base, unit));
            }
            "-newer" | "-anewer" | "-cnewer" => {
                let m = self.reference(op)?;
                return Ok(Newer(
                    if op == "-newer" {
                        'm'
                    } else {
                        op.as_bytes()[1] as char
                    },
                    stamp(&m, 'm').ok_or("invalid timestamp")?,
                ));
            }
            _ if op.starts_with("-newer") && op.len() == 8 => {
                let x = op.as_bytes()[6] as char;
                let y = op.as_bytes()[7] as char;
                if !"acmB".contains(x) || !"acmBt".contains(y) {
                    return Err(format!("invalid predicate ‘{op}’"));
                }
                let t = if y == 't' {
                    let input = self.take(op)?;
                    self.plan.zone.parse(input, self.plan.now).map_err(|_| {
                        format!("I cannot figure out how to interpret ‘{input}’ as a date or time")
                    })?
                } else {
                    stamp(&self.reference(op)?, y)
                        .ok_or("cannot determine birth time of reference file")?
                };
                return Ok(Newer(x, t));
            }
            "-quit" => return Ok(Quit),
            "-prune" => {
                self.prune = true;
                return Ok(Prune);
            }
            "-delete" => {
                self.delete = true;
                self.plan.depth = true;
                self.plan.implicit = false;
                return Ok(Delete);
            }
            "-exec" | "-execdir" | "-ok" | "-okdir" => {
                self.plan.implicit = false;
                let ask = op.starts_with("-ok");
                self.prompt |= ask;
                let mut words: Vec<OsString> = vec![];
                loop {
                    let w = self.operand(op)?;
                    if w == ";" || !ask && w == "+" && words.last().is_some_and(|s| s == "{}") {
                        return action::Exec::new(words, op.ends_with("dir"), ask, w == "+")
                            .map(Exec);
                    }
                    words.push(w.into())
                }
            }
            "-print" | "-print0" | "-printf" | "-ls" | "-fprint" | "-fprint0" | "-fprintf"
            | "-fls" => {
                self.plan.implicit = false;
                let file = if op.starts_with("-f") {
                    Some(self.operand(op)?)
                } else {
                    None
                };
                let fmt = if op.ends_with("printf") {
                    Some(self.take(op)?)
                } else {
                    None
                };
                return output::Output::new(op, file, fmt).map(Output);
            }
            "-help" | "--help" | "-version" | "--version" => return Err(op.into()),
            _ => return Err(format!("unknown predicate ‘{op}’")),
        }
        Ok(Const(true))
    }
    fn reference(&mut self, op: &str) -> Result<Metadata> {
        let path = Path::new(self.operand(op)?);
        metadata(path, self.plan.follow(0), true)
            .map_err(|e| format!("‘{}’: {}", path.display(), bu_diag::file_error(&e)))
    }
}
use std::ffi::OsStr;
fn cost(x: &Expr, level: u8) -> Option<u8> {
    match x {
        Const(_) | Glob(..) => Some(0),
        Expr::Regex(_) => Some(1),
        Type(false, _) if level >= 2 => Some(2),
        Size(..) | Count(..) | Perm(..) | Newer(..) | Age(..) | Same(..) | Type(false, _) => {
            Some(3)
        }
        Unknown(_) | Access(_) | Filesystem(_) | Type(true, _) if level == 3 => Some(4),
        _ => None,
    }
}
// Emacs grouping and alternation use BRE backslashes, but + and ? do not.
fn emacs(pattern: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut bracket = false;
    let mut chars = pattern.iter().copied();
    while let Some(c) = chars.next() {
        if c == b'\\' {
            if let Some(next) = chars.next() {
                if !matches!(next, b'+' | b'?') {
                    out.push(c)
                }
                out.push(next);
                continue;
            }
        }
        if c == b'[' {
            bracket = true
        } else if c == b']' {
            bracket = false
        }
        if !bracket && matches!(c, b'+' | b'?') {
            out.push(b'\\')
        }
        out.push(c)
    }
    out
}
pub(super) fn parse(mut args: &[OsString]) -> Result<std::result::Result<(Plan, Expr), ExitCode>> {
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_err(|e| e.to_string())?;
    let mut plan = Plan {
        walk: Default::default(),
        min: 0,
        max: usize::MAX,
        depth: false,
        ignore_race: false,
        level: 1,
        zone: Zone::load(env::var("TZ").ok().as_deref()).unwrap_or_else(|_| Zone::utc()),
        now: Timestamp::new(now.as_secs() as i64, now.subsec_nanos())
            .map_err(|_| "invalid system time")?,
        daystart: false,
        roots: vec![],
        implicit: true,
    };
    while let Some(a) = args.first() {
        match a.to_str().unwrap_or("") {
            "-P" => plan.walk.follow = Follow::Physical,
            "-H" => plan.walk.follow = Follow::Arguments,
            "-L" => plan.walk.follow = Follow::Logical,
            "--" => {
                args = &args[1..];
                break;
            }
            s if s.starts_with("-O") => {
                plan.level = s[2..]
                    .parse::<u8>()
                    .ok()
                    .filter(|&n| n <= 3)
                    .ok_or("invalid optimisation level")?
                    .max(1)
            }
            _ => break,
        }
        args = &args[1..]
    }
    while let Some(a) = args.first() {
        if a.as_bytes().starts_with(b"-") && a != "-" || matches!(a.to_str(), Some("!" | "(")) {
            break;
        }
        plan.roots.push(a.into());
        args = &args[1..];
    }
    let mut p = Parser {
        args,
        plan,
        syntax: "emacs",
        prune: false,
        delete: false,
        explicit_depth: false,
        files: false,
        prompt: false,
    };
    let expr = if args.is_empty() {
        Const(true)
    } else {
        match p.expression(0, 0) {
            Err(s) if matches!(s.as_str(), "-help" | "--help") => {
                return Ok(Err(DIAG.help(HELP, 0)))
            }
            Err(s) if matches!(s.as_str(), "-version" | "--version") => {
                return Ok(Err(DIAG.version(env!("CARGO_PKG_VERSION"), 0)))
            }
            other => other?,
        }
    };
    if !p.args.is_empty() {
        return Err(format!("unexpected ‘{}’", p.peek()));
    }
    if p.prune && p.delete && !p.explicit_depth {
        return Err("The -delete action automatically turns on -depth, but -prune does nothing when -depth is in effect.  If you want to carry on anyway, just explicitly use the -depth option.".into());
    }
    if p.files && p.prompt {
        return Err("Option -files0-from is incompatible with -ok and -okdir".into());
    }
    if !p.files && p.plan.roots.is_empty() {
        p.plan.roots.push(".".into())
    }
    Ok(Ok((p.plan, expr)))
}

#[test]
fn minute_windows() {
    for (args, age, expected) in [
        ("-mmin -1", 30, true),
        ("-amin -60", 3570, true),
        ("-cmin -1", 61, false),
        ("-mmin 1", 30, true),
        ("-mmin +1", 30, false),
        ("-daystart -mmin -1", 43200, false),
        ("-daystart -mmin +1", 43200, true),
    ] {
        let words: Vec<_> = args.split_whitespace().map(OsString::from).collect();
        let (plan, expr) = parse(&words).unwrap().unwrap();
        let term = match &expr {
            And(terms) => terms.last().unwrap(),
            other => other,
        };
        let Age(_, n, base, unit) = term else {
            panic!("{args}")
        };
        let end = if plan.daystart {
            nanos(plan.zone.parse("00:00", plan.now).unwrap()) + 86_400_000_000_000
        } else {
            nanos(plan.now)
        };
        let stamp = end - age * 1_000_000_000i128;
        assert_eq!(n.test((base - stamp).div_euclid(*unit)), expected, "{args}");
    }
}
