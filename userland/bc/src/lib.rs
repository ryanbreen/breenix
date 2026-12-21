#![forbid(unsafe_code)]
mod math;
mod parser;
use bu_diag::Diagnostics;
use bu_num::Number as N;
use bu_opt::{Arg, Spec};
use parser::{Expr, Function, Stmt};
use std::{
    cell::RefCell,
    collections::HashMap,
    ffi::OsStr,
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    rc::Rc,
};
const DIM_MAX: i64 = 16_777_215;
type Result<T> = std::result::Result<T, String>;
fn num(n: impl ToString) -> N {
    n.to_string().parse().unwrap()
}
fn integer(n: &N) -> Result<i64> {
    n.rescale(0)
        .to_string()
        .parse()
        .map_err(|_| "integer out of range".into())
}
fn arithmetic(e: bu_num::Error) -> String {
    match e {
        bu_num::Error::DivisionByZero => "Divide by zero".into(),
        bu_num::Error::NegativeRoot => "Square root of a negative number".into(),
        bu_num::Error::InvalidNumber => "Invalid number".into(),
        bu_num::Error::InvalidBase => "Invalid base".into(),
        _ => "Number out of range".into(),
    }
}
type Array = Rc<RefCell<HashMap<i64, N>>>;
#[derive(Default)]
struct Scope {
    vars: HashMap<String, N>,
    arrays: HashMap<String, Array>,
}
enum Location {
    Scalar(usize, String),
    Element(Array, i64),
}
enum Flow {
    Next,
    Break,
    Continue,
    Return(N),
    Halt,
}
#[derive(Default)]
struct Machine {
    scopes: Vec<Scope>,
    functions: HashMap<String, Rc<Function>>,
    scale: usize,
    ibase: u32,
    obase: u32,
    width: usize,
    column: usize,
    address: usize,
    function: String,
    period: Option<(usize, N)>,
    unavailable: bool,
    call_base: Option<u32>,
    math: bool,
    strict: bool,
    warn: bool,
    halt: bool,
}
impl Machine {
    fn runtime(&self, kind: &str, message: &str) {
        eprintln!(
            "Runtime {kind} (func={}, adr={}): {message}",
            self.function, self.address
        );
    }
    fn setting(&self, name: &str, n: &N, min: i64, max: i64) -> Result<i64> {
        let value = integer(n)?;
        let adjusted = value.clamp(min, max);
        if value != adjusted {
            let reason = if value < 0 {
                format!("negative {name}")
            } else if value < min {
                format!("{name} too small")
            } else {
                format!("{name} too large")
            };
            self.runtime("warning", &format!("{reason}, set to {adjusted}"));
        }
        Ok(adjusted)
    }
    fn array(&mut self, name: &str) -> Array {
        if let Some(a) = self.scopes.iter().rev().find_map(|s| s.arrays.get(name)) {
            return a.clone();
        }
        self.scopes[0]
            .arrays
            .entry(name.into())
            .or_default()
            .clone()
    }
    fn locate(&mut self, e: &Expr) -> Result<Location> {
        match e {
            Expr::Var(name) => Ok(Location::Scalar(
                self.scopes
                    .iter()
                    .rposition(|s| s.vars.contains_key(name))
                    .unwrap_or(0),
                name.clone(),
            )),
            Expr::Index(name, i) => {
                let index = integer(&self.eval(i)?)?;
                if !(0..=DIM_MAX).contains(&index) {
                    return Err("Array subscript out of bounds".into());
                }
                Ok(Location::Element(self.array(name), index))
            }
            _ => Err("invalid assignment".into()),
        }
    }
    fn load(&self, l: &Location) -> N {
        match l {
            Location::Element(a, i) => a.borrow().get(i).cloned().unwrap_or_default(),
            Location::Scalar(i, s) => match s.as_str() {
                "ibase" => num(self.ibase),
                "obase" => num(self.obase),
                "scale" => num(self.scale),
                _ => self.scopes[*i].vars.get(s).cloned().unwrap_or_default(),
            },
        }
    }
    fn store(&mut self, l: Location, n: N) -> Result<()> {
        match l {
            Location::Element(a, i) => {
                a.borrow_mut().insert(i, n);
            }
            Location::Scalar(i, s) => match s.as_str() {
                "scale" => self.scale = self.setting("scale", &n, 0, i32::MAX.into())? as usize,
                "ibase" => {
                    self.ibase =
                        self.setting("ibase", &n, 2, if self.strict { 16 } else { 36 })? as u32
                }
                "obase" => self.obase = self.setting("obase", &n, 2, i32::MAX.into())? as u32,
                _ => {
                    self.scopes[i].vars.insert(s, n);
                }
            },
        }
        Ok(())
    }
    fn binary(&self, op: &str, x: N, y: N) -> Result<N> {
        Ok(match op {
            "+" => x.add(&y),
            "-" => x.sub(&y),
            "*" => x.mul(&y, self.scale),
            "/" => x.div(&y, self.scale).map_err(arithmetic)?,
            "%" => x.rem(&y, self.scale).map_err(arithmetic)?,
            "^" => {
                if y.scale() > 0 {
                    self.runtime("warning", "non-zero scale in exponent");
                }
                x.pow(integer(&y)?, self.scale).map_err(arithmetic)?
            }
            _ => num(u8::from(match op {
                "==" => x == y,
                "!=" => x != y,
                "<" => x < y,
                ">" => x > y,
                "<=" => x <= y,
                ">=" => x >= y,
                "&&" | "||" => !y.is_zero(),
                _ => return Err("invalid operator".into()),
            })),
        })
    }
    fn eval(&mut self, e: &Expr) -> Result<N> {
        match e {
            Expr::Literal(s) => {
                // Diagnostic offsets count the compact 0/1 instructions, or
                // the literal opcode, digits and terminator for other constants.
                self.address += if matches!(s.as_str(), "0" | "1") {
                    1
                } else {
                    s.len() + 2
                };
                N::from_bc(s, self.call_base.unwrap_or(self.ibase)).map_err(arithmetic)
            }
            Expr::Group(inner) => self.eval(inner),
            Expr::Var(_) | Expr::Index(..) => {
                let l = self.locate(e)?;
                self.address += 2;
                Ok(self.load(&l))
            }
            Expr::Unary(op, arg, post) => match op.as_str() {
                "-" => {
                    let n = self.eval(arg)?;
                    self.address += 1;
                    Ok(N::default().sub(&n))
                }
                "!" => Ok(num(u8::from(self.eval(arg)?.is_zero()))),
                _ => {
                    let l = self.locate(arg)?;
                    let x = self.load(&l);
                    let y = if op == "++" {
                        x.add(&num(1))
                    } else {
                        x.sub(&num(1))
                    };
                    self.store(l, y.clone())?;
                    Ok(if *post { x } else { y })
                }
            },
            Expr::Binary(op, a, b) if parser::assignment(op) => {
                let l = self.locate(a)?;
                let x = self.load(&l);
                let y = self.eval(b)?;
                let v = if op == "=" {
                    y
                } else {
                    self.binary(&op[..1], x, y)?
                };
                self.address += 2;
                self.store(l, v.clone())?;
                Ok(v)
            }
            Expr::Binary(op, a, b) => {
                let x = self.eval(a)?;
                if op == "&&" && x.is_zero() {
                    return Ok(num(0));
                }
                if op == "||" && !x.is_zero() {
                    return Ok(num(1));
                }
                let y = self.eval(b)?;
                self.address += 1;
                self.binary(op, x, y)
            }
            Expr::Call(name, args) => self.call(name, args),
            _ => Err("expected a number".into()),
        }
    }
    fn call(&mut self, name: &str, args: &[Expr]) -> Result<N> {
        if let Some(f) = self.functions.get(name).cloned() {
            if f.params.len() != args.len() {
                return Err("Parameter number mismatch".into());
            }
            let mut frame = Scope::default();
            for (p, arg) in f.params.iter().zip(args) {
                if p.array {
                    let Expr::Array(s) = arg else {
                        return Err("expected array".into());
                    };
                    let a = self.array(s);
                    frame.arrays.insert(
                        p.name.clone(),
                        if p.reference {
                            a
                        } else {
                            Rc::new(RefCell::new(a.borrow().clone()))
                        },
                    );
                } else {
                    frame.vars.insert(p.name.clone(), self.eval(arg)?);
                }
            }
            for p in &f.locals {
                if p.array {
                    frame.arrays.insert(p.name.clone(), Array::default());
                } else {
                    frame.vars.insert(p.name.clone(), N::default());
                }
            }
            self.scopes.push(frame);
            let base = self.call_base.replace(self.ibase);
            let caller = std::mem::replace(&mut self.function, name.into());
            let offset = std::mem::take(&mut self.address);
            let flow = self.list(&f.body);
            if flow.is_ok() {
                self.function = caller;
                self.address = offset + 3 + args.len();
            }
            self.call_base = base;
            self.scopes.pop();
            return match flow? {
                Flow::Return(v) => Ok(v),
                Flow::Halt => {
                    self.halt = true;
                    Ok(N::default())
                }
                _ => Ok(N::default()),
            };
        }
        let v = args
            .iter()
            .map(|e| self.eval(e))
            .collect::<Result<Vec<_>>>()?;
        self.address += 2;
        match (name, v.as_slice()) {
            ("random", []) => {
                use std::hash::{BuildHasher, RandomState};
                Ok(num(RandomState::new().hash_one(()) & 0x7fff_ffff))
            }
            ("read", []) => {
                let _ = io::stdout().flush();
                let mut line = Vec::new();
                io::stdin()
                    .lock()
                    .read_until(b'\n', &mut line)
                    .map_err(|e| bu_diag::file_error(&e))?;
                let line = line.trim_ascii();
                let (sign, body) = if let Some(rest) = line.strip_prefix(b"-") {
                    (1, rest)
                } else {
                    (0, line)
                };
                let digits = body
                    .split(|b| !matches!(b, b'0'..=b'9' | b'A'..=b'Z' | b'.'))
                    .next()
                    .unwrap();
                if digits.is_empty() {
                    return Ok(N::default());
                }
                N::from_bc(
                    std::str::from_utf8(&line[..digits.len() + sign]).unwrap(),
                    self.ibase,
                )
                .map_err(arithmetic)
            }
            ("length", [x]) => Ok(num(x
                .to_string()
                .bytes()
                .filter(u8::is_ascii_digit)
                .count()
                .max(x.scale()))),
            ("scale", [x]) => Ok(num(x.scale())),
            ("sqrt", [x]) => x.sqrt(self.scale).map_err(arithmetic),
            _ if self.math => math::evaluate(name, &v, self.scale, &mut self.period),
            _ => Err(format!("Function {name} not defined.")),
        }
    }
    fn display(&mut self, n: N) -> Result<()> {
        let raw = n.bc(self.obase, 0).map_err(arithmetic)?;
        let width = match self.width {
            0 => usize::MAX,
            1 | 2 => 68,
            v => v - 2,
        };
        let mut out = io::stdout().lock();
        for &b in raw.as_bytes() {
            if self.column >= width {
                let _ = out.write_all(b"\\\n");
                self.column = 0;
            }
            let _ = out.write_all(&[b]);
            self.column += 1;
        }
        self.scopes[0].vars.insert("last".into(), n);
        Ok(())
    }
    fn text(&mut self, s: &str) {
        let bytes: Vec<_> = s.chars().map(|c| c as u8).collect();
        for b in &bytes {
            if *b == b'\n' {
                self.column = 0;
            } else {
                self.column += 1;
            }
        }
        let _ = io::stdout().write_all(&bytes);
    }
    fn list(&mut self, body: &[Stmt]) -> Result<Flow> {
        for stmt in body {
            let flow = self.execute(stmt)?;
            if self.halt {
                return Ok(Flow::Halt);
            }
            if !matches!(flow, Flow::Next) {
                return Ok(flow);
            }
        }
        Ok(Flow::Next)
    }
    fn execute(&mut self, s: &Stmt) -> Result<Flow> {
        match s {
            Stmt::Block(v) => return self.list(v),
            Stmt::If(cond, body, alt) => {
                if !self.eval(cond)?.is_zero() {
                    return self.execute(body);
                }
                if let Some(other) = alt {
                    return self.execute(other);
                }
            }
            Stmt::Loop(start, cond, step, body) => {
                if let Some(e) = start {
                    self.eval(e)?;
                }
                loop {
                    if let Some(e) = cond {
                        if self.eval(e)?.is_zero() {
                            break;
                        }
                    }
                    match self.execute(body)? {
                        Flow::Break => break,
                        Flow::Next | Flow::Continue => (),
                        other => return Ok(other),
                    }
                    if let Some(e) = step {
                        self.eval(e)?;
                    }
                }
            }
            Stmt::Define(name, f) => {
                self.functions.insert(name.clone(), f.clone());
            }
            Stmt::Return(v) => {
                return Ok(Flow::Return(match v {
                    Some(e) => self.eval(e)?,
                    None => N::default(),
                }))
            }
            Stmt::Command(cmd) => match cmd.as_str() {
                "break" => return Ok(Flow::Break),
                "continue" => return Ok(Flow::Continue),
                "halt" | "quit" => return Ok(Flow::Halt),
                "limits" => self.text(&format!(
                    "BC_BASE_MAX     = 2147483647\n\
BC_DIM_MAX      = {DIM_MAX}\n\
BC_SCALE_MAX    = 2147483647\n\
BC_STRING_MAX   = 2147483647\n"
                )),
                "warranty" => self.text("Breenix Wonderland bc is supplied without warranty.\n"),
                _ => unreachable!(),
            },
            Stmt::Print(items) => {
                for e in items {
                    if let Expr::Text(s) = e {
                        self.text(&escaped(s))
                    } else {
                        let n = self.eval(e)?;
                        self.display(n)?
                    }
                }
            }
            Stmt::Eval(Expr::Text(s)) => self.text(s),
            Stmt::Eval(e) => {
                let n = self.eval(e)?;
                let silent = match e {
                    Expr::Binary(op, ..) => parser::assignment(op),
                    Expr::Call(s, _) => self.functions.get(s).is_some_and(|f| f.void),
                    _ => false,
                };
                if !silent && !self.halt {
                    self.display(n)?;
                    self.text("\n")
                }
            }
        }
        Ok(Flow::Next)
    }
    fn file(&mut self, path: &OsStr) -> Result<bool> {
        let Ok(mut f) = bu_io::input(path) else {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"File ");
            let _ = err.write_all(path.as_bytes());
            let _ = writeln!(err, " is unavailable.");
            self.unavailable = true;
            return Ok(true);
        };
        let label = if path == "-" {
            b"(standard_in)".as_slice()
        } else {
            path.as_bytes()
        };
        let report = |row: usize, msg: &str| {
            let mut err = io::stderr().lock();
            let _ = err.write_all(label);
            let _ = writeln!(err, " {row}: {msg}");
        };
        let mut lexer = parser::Lexer::default();
        let mut illegal_list = false;
        let mut line = Vec::new();
        let mut number = 0;
        loop {
            line.clear();
            if f.read_until(b'\n', &mut line).map_err(|e| e.to_string())? == 0 {
                break;
            }
            number += 1;
            let complete = lexer.line(&line, self.strict);
            for b in lexer.illegal.drain(..) {
                illegal_list = true;
                report(number, &format!("illegal character: \\{b:03o}"));
            }
            if !complete {
                continue;
            }
            let tokens = std::mem::take(&mut lexer.tokens);
            if std::mem::take(&mut illegal_list) {
                continue;
            }
            if tokens.iter().any(|s| s == "quit") {
                return Ok(true);
            }
            // A definition ends at its closing brace. Ordinary statement
            // lists still require a newline, even at end of input.
            if !line.ends_with(b"\n")
                && !tokens.is_empty()
                && !matches!(&tokens[..], [first, .., last] if first == "define" && last == "}")
            {
                report(number, "syntax error");
                break;
            }
            if self.strict || self.warn {
                let mut rejected = false;
                for (i, word) in tokens.iter().enumerate() {
                    if word == "#" {
                        report(number, "illegal character: #");
                        rejected = true;
                        continue;
                    }
                    if let Some(msg) = parser::extension(&tokens, i) {
                        let row = number
                            + usize::from(
                                word == "!"
                                    || msg == "comparison in expression"
                                    || i + 1 == tokens.len() && msg.starts_with("multiple letter"),
                            );
                        if self.strict {
                            report(row, &format!("Error: {msg}"));
                            rejected = true;
                            continue;
                        }
                        report(row, &format!("(Warning) {msg}"));
                    }
                }
                if rejected {
                    continue;
                }
            }
            self.address = 0;
            self.function = "(main)".into();
            match parser::parse(&tokens) {
                Err(msg) => {
                    // A bad auto declaration leaves the closing brace unmatched.
                    if msg == "syntax error"
                        && tokens.iter().any(|t| t == "auto")
                        && tokens.last().is_some_and(|t| t == "}")
                    {
                        report(number, &msg);
                    }
                    let row = number + usize::from(tokens.last().is_some_and(|t| t == "read"));
                    report(row, &msg);
                }
                Ok(body) => match self.list(&body) {
                    Ok(Flow::Halt) => return Ok(true),
                    Err(msg) => self.runtime("error", &msg),
                    Ok(Flow::Return(_)) => report(number + 1, "Return outside of a function."),
                    Ok(Flow::Break) => report(number, "Break outside a for/while"),
                    Ok(Flow::Continue) => report(number, "Continue outside a for"),
                    _ => (),
                },
            }
        }
        if !lexer.tokens.is_empty() {
            report(number, "syntax error")
        }
        Ok(false)
    }
}
fn escaped(s: &str) -> String {
    let mut out = String::new();
    let mut it = s.chars();
    while let Some(c) = it.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        out.push(match it.next() {
            Some('a') => '\x07',
            Some('b') => '\x08',
            Some('f') => '\x0c',
            Some('n') => '\n',
            Some('r') => '\r',
            Some('q') => '"',
            Some('t') => '\t',
            Some('\\') => '\\',
            _ => continue,
        })
    }
    out
}
fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> Result<ExitCode> {
    let d = Diagnostics("bc");
    let mut args: Vec<std::ffi::OsString> = std::env::var_os("BC_ENV_ARGS")
        .unwrap_or_default()
        .as_bytes()
        .split(u8::is_ascii_whitespace)
        .filter(|s| !s.is_empty())
        .map(|s| OsStr::from_bytes(s).to_owned())
        .collect();
    args.extend(argv.skip(1));
    let table = [
        ("help", 'h'),
        ("version", 'v'),
        ("interactive", 'i'),
        ("mathlib", 'l'),
        ("quiet", 'q'),
        ("standard", 's'),
        ("warn", 'w'),
    ]
    .map(|(s, c)| Spec::new(s, Some(c), Arg::Flag));
    let opts = match bu_opt::getopt_native(&table, &args) {
        Ok(opts) => opts,
        Err(message) => {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"bc: ");
            let _ = err.write_all(message.as_bytes());
            let _ = writeln!(err);
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut m = Machine {
        ibase: 10,
        obase: 10,
        scopes: vec![Scope::default()],
        strict: std::env::var_os("POSIXLY_CORRECT").is_some(),
        width: std::env::var_os("BC_LINE_LENGTH")
            .and_then(|s| {
                let bytes = s.as_bytes().trim_ascii_start();
                let n = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
                std::str::from_utf8(&bytes[..n]).ok()?.parse().ok()
            })
            .unwrap_or(70),
        ..Default::default()
    };
    let mut interactive = bu_sys::isatty_fd(0);
    let mut quiet = false;
    for o in opts.options {
        match o.name {
            "help" => return Ok(d.help(HELP, 0)),
            "version" => return Ok(d.version(env!("CARGO_PKG_VERSION"), 0)),
            "mathlib" => {
                m.math = true;
                m.scale = 20
            }
            "interactive" => interactive = true,
            "quiet" => quiet = true,
            "warn" => m.warn = true,
            "standard" => m.strict = true,
            _ => unreachable!(),
        }
    }
    if interactive && !quiet {
        let _ = writeln!(
            io::stdout(),
            "{}",
            bu_diag::version_line("bc", env!("CARGO_PKG_VERSION"))
        );
    }
    for path in opts.operands {
        if m.file(path)? {
            return Ok(u8::from(m.unavailable).into());
        }
    }
    m.file("-".as_ref())?;
    Ok(ExitCode::SUCCESS)
}
const HELP: &str = "Usage: bc [OPTIONS] [FILE]...
Evaluate calculator statements in each file and then on standard input.
  -l, --mathlib      enable s c a l e j and start at scale 20
  -q, --quiet        omit the greeting
  -s, --standard     require POSIX syntax
  -w, --warn         flag extensions
  -i, --interactive  show the greeting on a pipe
";
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return Diagnostics("bc").error(e, 1);
    }
    run(argv).unwrap_or_else(|e| Diagnostics("bc").error(e, 1))
}
