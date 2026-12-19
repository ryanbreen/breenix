#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_num::Number as N;
use bu_opt::{Arg, Spec};
use std::{
    collections::HashMap,
    io::{self, BufRead, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
    rc::Rc,
};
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
        bu_num::Error::DivisionByZero => "divide by zero".into(),
        bu_num::Error::NegativeRoot => "square root of negative number".into(),
        bu_num::Error::InvalidNumber => "invalid number".into(),
        bu_num::Error::InvalidBase => "invalid base".into(),
        _ => "number out of range".into(),
    }
}
#[derive(Clone)]
enum Value {
    Number(N),
    Text(Rc<[u8]>),
}
impl Default for Value {
    fn default() -> Self {
        Self::Number(N::default())
    }
}
#[derive(Default)]
struct Register {
    value: Value,
    array: HashMap<i64, Value>,
}
struct Machine {
    stack: Vec<Value>,
    regs: HashMap<char, Vec<Register>>,
    scale: usize,
    input: u32,
    output: u32,
    width: usize,
    limit: usize,
    warned_ascii: bool,
}
// Unlike bc, dc accumulates even digits larger than the current radix.
fn number(token: &str, base: u32) -> std::result::Result<N, bu_num::Error> {
    let body = token.trim_start_matches('-');
    if body
        .chars()
        .filter_map(|c| c.to_digit(16))
        .all(|d| d < base)
    {
        return N::from_bc(token, base);
    }
    let radix = num(base);
    let mut value = N::default();
    for digit in body.chars().filter_map(|c| c.to_digit(16)) {
        value = value.mul(&radix, 0).add(&num(digit));
    }
    if let Some((_, fraction)) = body.split_once('.') {
        value = value.div(&radix.pow(fraction.len() as i64, 0)?, fraction.len())?;
    }
    Ok(if token.starts_with('-') {
        N::default().sub(&value)
    } else {
        value
    })
}

fn output(bytes: &[u8]) -> Result<()> {
    io::stdout()
        .write_all(bytes)
        .map_err(|_| "write error".into())
}

fn open_error(path: &std::ffi::OsStr) {
    let mut err = io::stderr().lock();
    let _ = err.write_all(b"dc: Could not open file ");
    let _ = err.write_all(path.as_bytes());
    let _ = writeln!(err);
}
fn modexp(mut x: N, exponent: &N, m: &N, scale: usize) -> Result<N> {
    if exponent.is_negative() {
        return Err("negative exponent".into());
    }
    let mut e = exponent.rescale(0);
    // GNU dc applies k at each reduction, including intermediate squares.
    if m.is_zero() {
        return Err("divide by zero".into());
    }
    let mut y = num(1);
    let two = num(2);
    while !e.is_zero() {
        let (q, r) = e.div_rem(&two, 0).map_err(arithmetic)?;
        if !r.is_zero() {
            y = y.mul(&x, scale).rem(m, scale).map_err(arithmetic)?
        }
        e = q;
        x = x.mul(&x, scale).rem(m, scale).map_err(arithmetic)?;
    }
    Ok(y)
}
impl Machine {
    fn push(&mut self, n: N) {
        self.stack.push(Value::Number(n))
    }
    fn pop(&mut self) -> Result<Value> {
        self.stack.pop().ok_or_else(|| "stack empty".into())
    }
    // Compute from borrowed operands. Commit the stack change only on success.
    fn calculate(&mut self, op: char, count: usize) -> Result<()> {
        let start = self.stack.len() - count;
        let mut operands = self.stack[start..].iter().rev().map(|v| match v {
            Value::Number(n) => Ok(n),
            Value::Text(_) => Err("non-numeric value"),
        });
        let b = operands.next().unwrap()?;
        let mut quotient = None;
        let result = if op == 'v' {
            b.sqrt(self.scale).map_err(arithmetic)?
        } else {
            let a = operands.next().unwrap()?;
            match op {
                '+' => a.add(b),
                '-' => a.sub(b),
                '*' => a.mul(b, self.scale),
                '^' => {
                    let exponent = integer(b)?;
                    if exponent == 0 && !b.is_zero() {
                        return Err("exponent too large in raise".into());
                    }
                    if b.scale() != 0 {
                        eprintln!("Runtime warning: non-zero scale in exponent");
                    }
                    a.pow(exponent, self.scale).map_err(arithmetic)?
                }
                '|' => modexp(operands.next().unwrap()?.clone(), a, b, self.scale)?,
                _ => {
                    let (q, r) = a.div_rem(b, self.scale).map_err(arithmetic)?;
                    if op == '/' {
                        q
                    } else {
                        if op == '~' {
                            quotient = Some(q);
                        }
                        r
                    }
                }
            }
        };
        self.stack.truncate(start);
        if let Some(q) = quotient {
            self.push(q);
        }
        self.push(result);
        Ok(())
    }
    fn top(&self) -> Result<&Value> {
        self.stack.last().ok_or_else(|| "stack empty".into())
    }
    fn show(&self, v: &Value) -> Result<()> {
        match v {
            Value::Text(s) => output(s),
            Value::Number(n) => {
                let width = match self.width {
                    0 => 0,
                    1 => 71,
                    n => n.saturating_add(1),
                };
                output(n.bc(self.output, width).map_err(arithmetic)?.as_bytes())
            }
        }
    }
    fn reg(&mut self, name: char) -> &mut Register {
        self.regs
            .entry(name)
            .or_insert_with(|| vec![Register::default()])
            .last_mut()
            .unwrap()
    }
    fn file(&mut self, path: &std::ffi::OsStr, mut f: impl BufRead) -> Result<bool> {
        let mut line = Vec::new();
        let terminal = path == "-" && bu_sys::isatty_fd(0);
        let prompt = std::env::var_os("DC_PROMPT").unwrap_or_default();
        loop {
            if terminal {
                output(prompt.as_bytes())?;
                io::stdout().flush().map_err(|e| e.to_string())?;
            }
            line.clear();
            if f.read_until(b'\n', &mut line).map_err(|e| e.to_string())? == 0 {
                return Ok(false);
            }
            let mut depth = 0usize;
            let mut start = 0;
            loop {
                for &byte in &line[start..] {
                    match byte {
                        b'[' => depth += 1,
                        b']' => depth = depth.saturating_sub(1),
                        b'#' if depth == 0 => break,
                        _ => (),
                    }
                }
                start = line.len();
                if depth == 0 || f.read_until(b'\n', &mut line).map_err(|e| e.to_string())? == 0 {
                    break;
                }
            }
            if self.execute(&line, path == "-" && !terminal)? {
                return Ok(true);
            }
        }
    }
    // Explicit frames keep recursive macros off the Rust call stack. Each
    // cursor is a byte offset just past a command.
    fn execute(&mut self, source: &[u8], piped_program: bool) -> Result<bool> {
        let mut frames = vec![(Rc::<[u8]>::from(source), 0usize, 0usize)];
        while let Some((code, offset, depth)) = frames.pop() {
            let mut it = code[offset..].iter().copied().map(char::from).peekable();

            while let Some(mut c) = it.next() {
                let mut call = None;
                let mut invert = false;
                if c == '!' && it.peek().is_some_and(|x| "<=>".contains(*x)) {
                    invert = true;
                    c = it.next().unwrap()
                }
                // Validate before popping. A recoverable error leaves the stack
                // available for the following commands, including f.
                let needed = match c {
                    '|' => 3,
                    '+' | '-' | '*' | '/' | '%' | '~' | '^' | 'r' | ':' | '<' | '>' | '=' => 2,
                    'p' | 'n' | 'P' | 'a' | 'd' | 'R' | 'v' | 'i' | 'o' | 'k' | 'Z' | 'X' | 's'
                    | 'S' | ';' | 'x' | 'Q' => 1,
                    _ => 0,
                };
                if self.stack.len() < needed {
                    if "sS:;<>=".contains(c) {
                        it.next();
                    }
                    eprintln!("dc: stack empty");
                    continue;
                }
                let name = if "sSlL:;<>=".contains(c) {
                    let Some(name) = it.next() else {
                        eprintln!("dc: missing register");
                        continue;
                    };
                    Some(name)
                } else {
                    None
                };
                let parameter = if "Riko:;Q".contains(c) {
                    let Value::Number(n) = self.top()? else {
                        eprintln!("dc: non-numeric value");
                        continue;
                    };
                    let n = match integer(n) {
                        Ok(n) => n,
                        Err(e) => {
                            eprintln!("dc: {e}");
                            continue;
                        }
                    };
                    self.stack.pop();
                    Some(n)
                } else {
                    None
                };
                match c {
                    c if c.is_ascii_whitespace() => continue,
                    '#' => {
                        it.by_ref().take_while(|&x| x != '\n').for_each(drop);
                    }
                    '!' => {
                        let cmd: Vec<u8> = it
                            .by_ref()
                            .take_while(|&x| x != '\n')
                            .map(|x| x as u8)
                            .collect();
                        io::stdout().flush().map_err(|e| e.to_string())?;
                        std::process::Command::new("/bin/sh")
                            .arg("-c")
                            .arg(std::ffi::OsStr::from_bytes(&cmd))
                            .status()
                            .map_err(|e| e.to_string())?;
                    }
                    '0'..='9' | 'A'..='F' | '_' | '.' => {
                        let mut token = if c == '_' { "-".into() } else { c.to_string() };
                        while let Some(x) = it.next_if(|x| {
                            x.is_ascii_hexdigit() && !x.is_ascii_lowercase()
                                || *x == '.' && !token.contains('.')
                        }) {
                            token.push(x)
                        }
                        match number(&token, self.input) {
                            Ok(n) => self.push(n),
                            Err(e) => eprintln!("dc: {}", arithmetic(e)),
                        }
                    }
                    '[' => {
                        let mut nesting = 1;
                        let mut s = Vec::new();
                        for x in it.by_ref() {
                            if x == '[' {
                                nesting += 1
                            } else if x == ']' {
                                nesting -= 1;
                                if nesting == 0 {
                                    break;
                                }
                            }
                            s.push(x as u8)
                        }
                        self.stack.push(Value::Text(s.into()))
                    }
                    'p' => {
                        self.show(self.top()?)?;
                        output(b"\n")?
                    }
                    'f' => {
                        for v in self.stack.iter().rev() {
                            self.show(v)?;
                            output(b"\n")?
                        }
                    }
                    'n' => {
                        let v = self.pop()?;
                        self.show(&v)?
                    }
                    'P' | 'a' => {
                        let mut bytes = match self.pop()? {
                            Value::Text(s) => s.to_vec(),
                            Value::Number(n) => {
                                let mut x = n.rescale(0);
                                let mut b = Vec::new();
                                loop {
                                    let (q, r) = x.div_rem(&num(256), 0).map_err(arithmetic)?;
                                    b.push(integer(&r)?.unsigned_abs() as u8);
                                    if q.is_zero() || c == 'a' {
                                        break;
                                    }
                                    x = q
                                }
                                b.reverse();
                                b
                            }
                        };
                        if c == 'P' {
                            output(&bytes)?
                        } else {
                            if !self.warned_ascii {
                                eprintln!("dc: warning: 'a' command is deprecated\n\t(contact <bug-dc@gnu.org> if you actually use it)");
                                self.warned_ascii = true;
                            }
                            bytes.resize(1, 0);
                            self.stack.push(Value::Text(bytes.into()))
                        }
                    }
                    'c' => self.stack.clear(),
                    'd' => self.stack.push(self.top()?.clone()),
                    'r' | 'R' => {
                        let n = if c == 'R' { parameter.unwrap() } else { 2 };
                        let count = (n.unsigned_abs() as usize).min(self.stack.len());
                        if count > 1 {
                            let start = self.stack.len() - count;
                            if n > 0 {
                                self.stack[start..].rotate_left(1)
                            } else {
                                self.stack[start..].rotate_right(1)
                            }
                        }
                    }
                    '+' | '-' | '*' | '/' | '%' | '~' | '^' | '|' | 'v' => {
                        if let Err(e) = self.calculate(c, needed) {
                            eprintln!("dc: {e}");
                        }
                    }
                    'i' | 'o' | 'k' => {
                        let n = parameter.unwrap();
                        match c {
                            'i' if (2..=16).contains(&n) => self.input = n as u32,
                            'o' if (2..=i32::MAX.into()).contains(&n) => self.output = n as u32,
                            'k' if (0..=i32::MAX.into()).contains(&n) => self.scale = n as usize,
                            _ => eprintln!("dc: parameter out of range"),
                        }
                    }
                    'I' => self.push(num(self.input)),
                    'O' => self.push(num(self.output)),
                    'K' => self.push(num(self.scale)),
                    'z' => self.push(num(self.stack.len())),
                    'Z' | 'X' => {
                        let n = match self.pop()? {
                            Value::Text(s) => {
                                if c == 'Z' {
                                    s.len()
                                } else {
                                    0
                                }
                            }
                            Value::Number(n) => {
                                if c == 'X' {
                                    n.scale()
                                } else {
                                    n.to_string()
                                        .trim_start_matches(['-', '.', '0'])
                                        .replace('.', "")
                                        .len()
                                        .max(1)
                                }
                            }
                        };
                        self.push(num(n))
                    }
                    's' | 'S' => {
                        let name = name.unwrap();
                        let value = self.pop()?;
                        if c == 's' {
                            self.reg(name).value = value
                        } else {
                            self.regs.entry(name).or_default().push(Register {
                                value,
                                ..Default::default()
                            })
                        }
                    }
                    'l' | 'L' => {
                        let name = name.unwrap();
                        let v = if c == 'l' {
                            self.reg(name).value.clone()
                        } else {
                            let Some(r) = self.regs.get_mut(&name).and_then(Vec::pop) else {
                                eprintln!("dc: register empty");
                                continue;
                            };
                            if self.regs[&name].is_empty() {
                                self.regs.remove(&name);
                            }
                            r.value
                        };
                        self.stack.push(v)
                    }
                    ':' | ';' => {
                        let name = name.unwrap();
                        let index = parameter.unwrap();
                        if index < 0 {
                            eprintln!("dc: negative array index");
                            continue;
                        }
                        if c == ':' {
                            let v = self.pop()?;
                            self.reg(name).array.insert(index, v);
                        } else {
                            let v = self
                                .reg(name)
                                .array
                                .get(&index)
                                .cloned()
                                .unwrap_or_default();
                            self.stack.push(v)
                        }
                    }
                    'x' => match self.pop()? {
                        Value::Text(s) => call = Some(s),
                        v => self.stack.push(v),
                    },
                    '<' | '>' | '=' => {
                        let name = name.unwrap();
                        let [.., Value::Number(y), Value::Number(x)] = &self.stack[..] else {
                            eprintln!("dc: non-numeric value");
                            continue;
                        };
                        let matched = match c {
                            '<' => x < y,
                            '>' => x > y,
                            _ => x == y,
                        };
                        self.stack.truncate(self.stack.len() - 2);
                        if matched != invert {
                            if let Value::Text(s) = &self.reg(name).value {
                                call = Some(s.clone())
                            }
                        }
                    }
                    '?' => {
                        // A piped program has no separate terminal input.
                        // -e and -f leave standard input available for commands.
                        if piped_program {
                            return Ok(true);
                        }
                        io::stdout().flush().map_err(|e| e.to_string())?;
                        let mut line = Vec::new();
                        io::stdin()
                            .lock()
                            .read_until(b'\n', &mut line)
                            .map_err(|e| e.to_string())?;
                        call = Some(line.into())
                    }
                    'q' | 'Q' => {
                        let n = if c == 'q' { 2 } else { parameter.unwrap() };
                        if n > 0 {
                            if n as usize > depth {
                                if c == 'q' {
                                    return Ok(true);
                                }
                                eprintln!("dc: Q command argument exceeded string execution depth");
                                continue;
                            }
                            let target = depth - n as usize;
                            while frames.last().is_some_and(|(_, _, level)| *level > target) {
                                frames.pop();
                            }
                            break;
                        }
                    }
                    c if !c.is_ascii() => eprintln!("dc: 0{:03o} unimplemented", c as u8),
                    _ => eprintln!("dc: '{c}' unimplemented"),
                }
                if let Some(s) = call {
                    if depth >= self.limit {
                        return Err("recursion limit exceeded".into());
                    }
                    let remaining = it.len();
                    // Empty continuations count for Q but need no storage.
                    if remaining != 0 {
                        frames.push((code.clone(), code.len() - remaining, depth));
                    }
                    frames.push((s, 0, depth + 1));
                    break;
                }
            }
        }
        Ok(false)
    }
}
fn run(argv: impl Iterator<Item = std::ffi::OsString>) -> Result<ExitCode> {
    let args: Vec<_> = argv.skip(1).collect();
    let opts = match bu_opt::getopt_native(
        &[
            Spec::new("expression", Some('e'), Arg::Required),
            Spec::new("file", Some('f'), Arg::Required),
            Spec::new("max-recursion", None, Arg::Required),
            Spec::new("version", Some('V'), Arg::Flag),
            Spec::new("help", Some('h'), Arg::Flag),
        ],
        &args,
    ) {
        Ok(opts) => opts,
        Err(message) => {
            let mut err = io::stderr().lock();
            let _ = err.write_all(b"dc: ");
            let _ = err.write_all(message.as_bytes());
            let _ = writeln!(err);
            return Ok(ExitCode::FAILURE);
        }
    };
    let mut m = Machine {
        stack: vec![],
        regs: HashMap::new(),
        scale: 0,
        input: 10,
        output: 10,
        width: std::env::var_os("DC_LINE_LENGTH")
            .and_then(|s| {
                let bytes = s.as_bytes().trim_ascii_start();
                let n = bytes.iter().take_while(|b| b.is_ascii_digit()).count();
                std::str::from_utf8(&bytes[..n]).ok()?.parse().ok()
            })
            .unwrap_or(70),
        limit: usize::MAX,
        warned_ascii: false,
    };
    let mut used = false;
    for o in opts.options {
        let v = o.value.unwrap_or_default();
        match o.name {
            "help" => return Ok(Diagnostics("dc").help(HELP, 0)),
            "version" => return Ok(Diagnostics("dc").version(env!("CARGO_PKG_VERSION"), 0)),
            "max-recursion" => {
                m.limit = v
                    .to_str()
                    .ok_or("invalid recursion depth")?
                    .parse()
                    .map_err(|_| "invalid recursion depth")?
            }
            _ => {
                used = true;
                let quit = if o.name == "expression" {
                    m.execute(v.as_bytes(), false)?
                } else {
                    match bu_io::input(v) {
                        Ok(file) => m.file(v, file)?,
                        Err(_) => {
                            open_error(v);
                            continue;
                        }
                    }
                };
                if quit {
                    return Ok(ExitCode::SUCCESS);
                }
            }
        }
    }
    for path in opts.operands {
        let Ok(input) = bu_io::input(path) else {
            open_error(path);
            continue;
        };
        if m.file(path, input)? {
            return Ok(ExitCode::SUCCESS);
        }
    }
    if !used {
        m.file("-".as_ref(), io::stdin().lock())?;
    }
    Ok(ExitCode::SUCCESS)
}
const HELP: &str = "Usage: dc [-e SCRIPT] [-f FILE]... [FILE]...
Run stack commands in order. Use p to display the top, f for the stack,
[commands]x to run a macro, and q to quit. Use --max-recursion=N to limit nesting.
";
pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    if let Err(e) = bu_sys::default_sigpipe() {
        return Diagnostics("dc").error(e, 1);
    }
    run(argv)
        .and_then(|status| {
            io::stdout()
                .flush()
                .map(|_| status)
                .map_err(|_| "write error".into())
        })
        .unwrap_or_else(|e| Diagnostics("dc").error(e, 1))
}
