//! AWK syntax. A slash starts an ERE only where an operand is expected.
//! Infix binding powers follow the GNU Awk User's Guide, section 6.5.
use super::{raw, ByteSlice, ByteString, Unit};
use std::collections::HashMap;

#[derive(Clone, Debug, Default)]
pub struct Program {
    pub rules: Vec<(Pattern, Vec<Stmt>)>,
    pub functions: HashMap<String, (Vec<String>, Vec<Stmt>)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Pattern {
    Begin,
    End,
    BeginFile,
    EndFile,
    Always,
    Test(Expr),
    Range(Expr, Expr),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Expr {
    Num(String),
    Str(Vec<u8>),
    Regex(Vec<u8>),
    Var(String),
    Field(Box<Expr>),
    Index(Box<Expr>, Vec<Expr>),
    Call(String, Vec<Expr>),
    Unary(String, Box<Expr>),
    Binary(String, Box<Expr>, Box<Expr>),
    Ternary(Box<Expr>, Box<Expr>, Box<Expr>),
    Getline(Option<Box<Expr>>, Option<(String, Box<Expr>)>),
    Tuple(Vec<Expr>),
}

#[derive(Clone, Debug, PartialEq)]
pub enum Stmt {
    Located(usize, Box<Stmt>),
    Expr(Expr),
    Print(bool, Vec<Expr>, Option<(String, Expr)>),
    If(Expr, Vec<Stmt>, Vec<Stmt>),
    While(Expr, Vec<Stmt>),
    Do(Vec<Stmt>, Expr),
    For(Option<Expr>, Option<Expr>, Option<Expr>, Vec<Stmt>),
    ForIn(String, Expr, Vec<Stmt>),
    Switch(Expr, Vec<(Option<Expr>, Vec<Stmt>)>),
    Break,
    Continue,
    Return(Option<Expr>),
    Next,
    NextFile,
    Exit(Option<Expr>),
    Delete(Expr),
}

type Parsed<T> = Result<T, String>;

pub fn unescape(s: &[u8], bytes: bool) -> Vec<u8> {
    escapes(s, false, bytes, None)
}

fn escapes(s: &[u8], ere: bool, bytes: bool, location: Option<(&[u8], usize)>) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut chars = s.iter().copied().peekable();
    while let Some(c) = chars.next() {
        if c != b'\\' {
            out.push(c);
            continue;
        }
        let Some(next) = chars.next() else {
            out.push(b'\\');
            break;
        };
        let decoded = match next {
            b'\n' => continue,
            b'a' => b'\x07',
            b'b' => b'\x08',
            b'f' => b'\x0c',
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'v' => b'\x0b',
            b'x' | b'u' | b'0'..=b'7' => {
                let (radix, n, mut code) = match next {
                    b'x' => (16, 2, None),
                    b'u' => (16, 8, None),
                    _ => (8, 2, char::from(next).to_digit(8)),
                };
                for _ in 0..n {
                    let Some(d) = chars.peek().and_then(|x| char::from(*x).to_digit(radix)) else {
                        break;
                    };
                    chars.next();
                    code = Some(code.unwrap_or(0) * radix + d);
                }
                if let Some(v) = code {
                    if next == b'u' {
                        if bytes {
                            out.push(u8::try_from(v).unwrap_or(b'?'));
                            continue;
                        }
                        let c = char::from_u32(v).unwrap_or_else(|| {
                            if let Some((program,line))=location {
                                eprintln!("{}: cmd. line:{line}: warning: invalid \x60\\u' escape sequence",program.diagnostic());
                            }
                            '?'
                        });
                        out.extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
                        continue;
                    }
                    v as u8
                } else {
                    next
                }
            }
            other => {
                if ere && other != b'/' {
                    out.push(b'\\')
                }
                other
            }
        };
        out.push(decoded);
    }
    out
}

// bu-regex uses POSIX bracket syntax. Quote escaped members as
// single collating elements so even ']' and '-' retain literal meaning.
pub(super) fn regex_pattern(s: &[u8], bytes: bool) -> Vec<u8> {
    // Both computed patterns and slash literals get one ERE escape pass.
    let s = escapes(s, true, bytes, None);
    let mut out = ByteString::default();
    let mut chars = s.units().peekable();
    let mut class = false;
    let mut first = false;
    while let Some(unit) = chars.next() {
        let c = unit.scalar();
        if c == Some('\\') {
            if let Some(escaped) = chars.next() {
                if class {
                    out.extend_from_slice(b"[.");
                    out.push_unit(escaped);
                    out.extend_from_slice(b".]");
                    first = false;
                } else {
                    out.push(b'\\');
                    out.push_unit(if escaped == Unit::Scalar('y') {
                        Unit::Scalar('b')
                    } else {
                        escaped
                    });
                }
                continue;
            }
        } else if class {
            if c == Some('[') && matches!(chars.peek(), Some(Unit::Scalar(':' | '.' | '='))) {
                out.push(b'[');
                let marker = chars.next().unwrap();
                out.push_unit(marker);
                for ch in chars.by_ref() {
                    out.push_unit(ch);
                    if ch == marker {
                        break;
                    }
                }
                if chars.next_if_eq(&Unit::Scalar(']')).is_some() {
                    out.push(b']')
                }
                first = false;
                continue;
            }
            if c == Some(']') && !first {
                class = false
            }
            first = first && c == Some('^');
        } else if c == Some('[') {
            class = true;
            first = true;
        }
        out.push_unit(unit);
    }
    out.0
}

fn id_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}
fn name(s: &str) -> bool {
    s.as_bytes().first().copied().is_some_and(id_start)
}

fn number_len(s: &str) -> usize {
    if s.starts_with("0x") || s.starts_with("0X") {
        return 2 + s.bytes().skip(2).take_while(u8::is_ascii_hexdigit).count();
    }
    let digits = |i| s.bytes().skip(i).take_while(u8::is_ascii_digit).count();
    let mut n = digits(0);
    if s[n..].starts_with('.') {
        n += 1 + digits(n + 1)
    }
    if s[n..].starts_with(['e', 'E']) {
        let i = n + 1 + usize::from(s[n + 1..].starts_with(['+', '-']));
        let m = digits(i);
        if m > 0 {
            n = i + m
        }
    }
    n
}

// Keep the unconsumed slice at the current token. Depending on context,
// "/=" may be a single operator or the start of a regexp matching "=".
#[derive(Clone, Copy)]
struct Parser<'a> {
    lines_at: &'a [usize],
    program_name: &'a [u8],
    source_len: usize,
    traditional: bool,
    posix: bool,
    bytes: bool,
    rest: &'a str,
    tok: &'a str,
    space: bool,
    depth: usize,
    action: &'static str,
}

impl<'a> Parser<'a> {
    fn scan(&mut self, mut s: &'a str) {
        self.space = false;
        loop {
            let trimmed = s.trim_start_matches([' ', '\t', '\r', '\x0c', '\x0b']);
            self.space |= trimmed.len() != s.len();
            if let Some(next) = trimmed.strip_prefix("\\\n") {
                s = next
            } else if trimmed.starts_with('#') {
                s = &trimmed[trimmed.find('\n').unwrap_or(trimmed.len())..]
            } else {
                s = trimmed;
                break;
            }
        }
        self.rest = s;
        let b = s.as_bytes();
        let len = if s.is_empty() {
            0
        } else if id_start(b[0]) {
            s.bytes()
                .take_while(|&x| id_start(x) || x.is_ascii_digit())
                .count()
        } else if b[0].is_ascii_digit() || b[0] == b'.' && b.get(1).is_some_and(u8::is_ascii_digit)
        {
            number_len(s)
        } else {
            [
                "**=", "**", "==", "!=", "<=", ">=", "++", "--", "&&", "||", "!~", "+=", "-=",
                "*=", "/=", "%=", "^=", ">>", "|&",
            ]
            .into_iter()
            .find(|op| s.starts_with(op))
            .map_or_else(|| s.chars().next().unwrap().len_utf8(), str::len)
        };
        self.tok = &s[..len];
    }

    fn literal(&mut self, ere: bool) -> Parsed<Vec<u8>> {
        let body = &self.rest[1..];
        let mut escaped = false;
        let mut class = false;
        let mut first = false;
        let mut named = false;
        for (i, c) in body.char_indices() {
            if escaped {
                escaped = false;
                first = false;
                continue;
            }
            if c == '\n' {
                break;
            }
            if c == '\\' {
                escaped = true;
                continue;
            }
            if class {
                if body[i..].starts_with("[:") {
                    named = true
                }
                if c == ']' && !first {
                    if named {
                        named = false
                    } else {
                        class = false
                    }
                }
                first = first && c == '^';
            } else if ere && c == '[' {
                class = true;
                first = true
            } else if c == if ere { '/' } else { '"' } {
                self.scan(&body[i + 1..]);
                return Ok(if ere {
                    raw(&body[..i])
                } else {
                    let line = self
                        .lines_at
                        .partition_point(|&start| start <= self.source_len - body.len());
                    escapes(
                        &raw(&body[..i]),
                        false,
                        self.bytes,
                        Some((self.program_name, line)),
                    )
                });
            }
        }
        Err(if ere {
            "unterminated regexp"
        } else {
            "unterminated string"
        }
        .into())
    }

    fn pop(&mut self) -> &'a str {
        let t = self.tok;
        self.scan(&self.rest[t.len()..]);
        t
    }
    fn eat(&mut self, t: &str) -> bool {
        if self.tok == t {
            self.pop();
            true
        } else {
            false
        }
    }
    fn need(&mut self, t: &str) -> Parsed<()> {
        if self.eat(t) {
            Ok(())
        } else {
            Err(format!("expected '{t}'"))
        }
    }
    fn ident(&mut self) -> Parsed<String> {
        if name(self.tok) {
            Ok(self.pop().to_owned())
        } else {
            Err("expected identifier".into())
        }
    }
    fn lines(&mut self) {
        while self.eat("\n") {}
    }
    fn separators(&mut self) {
        while self.eat(";") || self.eat("\n") {}
    }
    fn end(&self) -> bool {
        matches!(self.tok, ";" | "\n" | "}" | "")
    }

    fn expr_list(&mut self, close: &str) -> Parsed<Vec<Expr>> {
        let mut items = Vec::new();
        if !self.eat(close) {
            loop {
                items.push(self.expr()?);
                if self.eat(close) {
                    break;
                }
                self.need(",")?;
                self.lines();
            }
        }
        Ok(items)
    }

    fn getline(&mut self, pipe: Option<(String, Box<Expr>)>) -> Parsed<Expr> {
        let target = if self.tok == "$" || name(self.tok) {
            let value = self.expression(15, false)?;
            if !lvalue(&value) {
                return Err("invalid getline target".into());
            }
            Some(Box::new(value))
        } else {
            None
        };
        let redir = if pipe.is_none() && self.eat("<") {
            Some(("<".into(), Box::new(self.expression(10, false)?)))
        } else {
            pipe
        };
        Ok(Expr::Getline(target, redir))
    }

    fn atom(&mut self, printing: bool) -> Parsed<Expr> {
        match self.tok {
            "\"" => Ok(Expr::Str(self.literal(false)?)),
            "/" | "/=" => Ok(Expr::Regex(self.literal(true)?)),
            "(" => {
                self.pop();
                let mut args = self.expr_list(")")?;
                match args.len() {
                    0 => Err("empty expression".into()),
                    1 => Ok(args.remove(0)),
                    _ => Ok(Expr::Tuple(args)),
                }
            }
            "$" => {
                self.pop();
                Ok(Expr::Field(Box::new(self.expression(15, printing)?)))
            }
            "-" | "+" | "!" | "++" | "--" => {
                let op = self.pop();
                let modify = op.len() == 2;
                let x = self.expression(if modify { 14 } else { 12 }, printing)?;
                if modify && !lvalue(&x) {
                    return Err("invalid increment target".into());
                }
                Ok(Expr::Unary(op.into(), Box::new(x)))
            }
            "getline" => {
                self.pop();
                self.getline(None)
            }
            s if name(s) => {
                self.pop();
                let builtin = matches!(
                    s,
                    "atan2"
                        | "cos"
                        | "sin"
                        | "exp"
                        | "log"
                        | "sqrt"
                        | "int"
                        | "rand"
                        | "srand"
                        | "length"
                        | "index"
                        | "substr"
                        | "match"
                        | "split"
                        | "sub"
                        | "gsub"
                        | "sprintf"
                        | "tolower"
                        | "toupper"
                        | "close"
                        | "system"
                        | "fflush"
                        | "gensub"
                        | "asort"
                        | "asorti"
                        | "patsplit"
                        | "strtonum"
                        | "strftime"
                        | "systime"
                        | "mktime"
                        | "and"
                        | "or"
                        | "xor"
                        | "compl"
                        | "lshift"
                        | "rshift"
                        | "isarray"
                        | "typeof"
                );
                if (builtin || !self.space) && self.eat("(") {
                    Ok(Expr::Call(s.into(), self.expr_list(")")?))
                } else if s == "length" {
                    Ok(Expr::Call(s.into(), Vec::new()))
                } else {
                    Ok(Expr::Var(s.into()))
                }
            }
            s if s.starts_with(|c: char| c.is_ascii_digit())
                || s.starts_with('.') && s.len() > 1 =>
            {
                self.pop();
                let number = if s.starts_with("0x") || s.starts_with("0X") {
                    u128::from_str_radix(&s[2..], 16)
                        .map_err(|_| "invalid hexadecimal constant")?
                        .to_string()
                } else if s.starts_with('0')
                    && s.len() > 1
                    && s.bytes().all(|x| matches!(x, b'0'..=b'7'))
                {
                    u128::from_str_radix(s, 8)
                        .map_err(|_| "invalid octal constant")?
                        .to_string()
                } else {
                    s.to_owned()
                };
                Ok(Expr::Num(number))
            }
            _ => Err("syntax error".into()),
        }
    }
    fn expr(&mut self) -> Parsed<Expr> {
        self.expression(1, false)
    }

    fn expression(&mut self, min: u8, printing: bool) -> Parsed<Expr> {
        self.enter()?;
        let mut left = self.atom(printing)?;
        // Left-associative chains create nested evaluation and drop frames
        // without recursively calling the parser.
        let mut chain = 0;
        loop {
            let op = self.tok;
            if printing && redirect(op) {
                break;
            }
            let power = match op {
                "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=" | "**=" => 1,
                "?" => 2,
                "||" => 3,
                "&&" => 4,
                "in" => 5,
                "~" | "!~" => 6,
                "==" | "!=" | "<" | ">" | "<=" | ">=" | "|" | "|&" => 8,
                "+" | "-" => 10,
                "*" | "/" | "%" => 11,
                "^" | "**" => 13,
                "++" | "--" => 14,
                "[" => 16,
                "else" | "case" | "default" | "while" | "break" | "continue" | "print"
                | "printf" | "return" | "exit" | "next" | "nextfile" | "delete" | "if" | "for"
                | "switch" | "do" => break,
                "\"" | "$" | "(" | "!" => 9,
                s if name(s) || s.starts_with(|c: char| c.is_ascii_digit() || c == '.') => 9,
                _ => break,
            };
            if power < min {
                break;
            }
            if (self.traditional && op == "|&") || (self.posix && matches!(op, "**" | "**=")) {
                return Err("syntax error".into());
            }
            chain += 1;
            if chain > 1024 {
                return Err("expression too long".into());
            }
            if power != 9 {
                self.pop();
            }
            if matches!(power, 1 | 14) && !lvalue(&left) {
                return Err("invalid assignment target".into());
            }
            left = match op {
                "[" => {
                    if self.traditional && matches!(left, Expr::Index(..)) {
                        return Err("syntax error".into());
                    }
                    let keys = self.expr_list("]")?;
                    if keys.is_empty() {
                        return Err("empty subscript".into());
                    }
                    Expr::Index(Box::new(left), keys)
                }
                "++" | "--" => Expr::Unary(format!("post{op}"), Box::new(left)),
                "?" => {
                    self.lines();
                    let yes = self.expression(1, printing)?;
                    self.need(":")?;
                    self.lines();
                    let no = self.expression(1, printing)?;
                    Expr::Ternary(Box::new(left), Box::new(yes), Box::new(no))
                }
                "|" | "|&" => {
                    self.need("getline")?;
                    self.getline(Some((op.into(), Box::new(left))))?
                }
                _ => {
                    if matches!(op, "&&" | "||") {
                        self.lines()
                    }
                    let right = self.expression(
                        if matches!(power, 1 | 13) {
                            power
                        } else {
                            power + 1
                        },
                        printing,
                    )?;
                    let op = match op {
                        "**" => "^",
                        "**=" => "^=",
                        _ if power == 9 => " ",
                        _ => op,
                    };
                    Expr::Binary(op.into(), Box::new(left), Box::new(right))
                }
            }
        }
        self.depth -= 1;
        Ok(left)
    }
    fn enter(&mut self) -> Parsed<()> {
        if self.depth >= 128 {
            return Err("too much nesting".into());
        }
        self.depth += 1;
        Ok(())
    }

    fn block(&mut self) -> Parsed<Vec<Stmt>> {
        self.need("{")?;
        let mut out = Vec::new();
        self.separators();
        while !self.eat("}") {
            out.extend(self.statement()?);
            self.separators();
        }
        Ok(out)
    }
    fn condition(&mut self) -> Parsed<Expr> {
        self.need("(")?;
        let e = self.expr()?;
        self.need(")")?;
        Ok(e)
    }
    fn statement(&mut self) -> Parsed<Vec<Stmt>> {
        self.enter()?;
        self.lines();
        let result = match self.tok {
            "{" => self.block()?,
            ";" => {
                self.pop();
                Vec::new()
            }
            _ => {
                let offset = self.source_len - self.rest.len();
                let stmt = self.single()?;
                if self.lines_at.is_empty() {
                    vec![stmt]
                } else {
                    let line = self.lines_at.partition_point(|&start| start <= offset);
                    vec![Stmt::Located(line, Box::new(stmt))]
                }
            }
        };
        self.depth -= 1;
        Ok(result)
    }
    fn single(&mut self) -> Parsed<Stmt> {
        match self.tok {
            "if" => {
                let mut arms = Vec::new();
                let mut no = loop {
                    self.pop();
                    let test = self.condition()?;
                    let yes = self.statement()?;
                    arms.push((test, yes));
                    self.lines();
                    if !self.eat("else") {
                        break Vec::new();
                    }
                    self.lines();
                    if self.tok != "if" {
                        break self.statement()?;
                    }
                    if arms.len() >= 512 {
                        return Err("too much nesting".into());
                    }
                };
                while let Some((test, yes)) = arms.pop() {
                    let branch = Stmt::If(test, yes, no);
                    if arms.is_empty() {
                        return Ok(branch);
                    }
                    no = vec![branch];
                }
                unreachable!()
            }
            "while" => {
                self.pop();
                return Ok(Stmt::While(self.condition()?, self.statement()?));
            }
            "for" => {
                self.pop();
                self.need("(")?;
                let init = self.before(";")?;
                if self.eat(")") {
                    if let Some(Expr::Binary(op, key, array)) = init {
                        if let ("in", Expr::Var(k)) = (op.as_str(), *key) {
                            return Ok(Stmt::ForIn(k, *array, self.statement()?));
                        }
                    }
                    return Err("invalid for loop".into());
                }
                self.need(";")?;
                let test = self.before(";")?;
                self.need(";")?;
                let step = self.before(")")?;
                self.need(")")?;
                return Ok(Stmt::For(init, test, step, self.statement()?));
            }
            "switch" => {
                if self.traditional {
                    return Err("syntax error".into());
                }
                self.pop();
                let x = self.condition()?;
                self.lines();
                self.need("{")?;
                self.separators();
                let mut arms = Vec::new();
                while !self.eat("}") {
                    let label = if self.eat("default") {
                        None
                    } else {
                        self.need("case")?;
                        Some(self.expr()?)
                    };
                    self.need(":")?;
                    self.separators();
                    let mut arm = Vec::new();
                    while !matches!(self.tok, "}" | "case" | "default") {
                        arm.extend(self.statement()?);
                        self.separators()
                    }
                    arms.push((label, arm));
                }
                return Ok(Stmt::Switch(x, arms));
            }
            _ => {}
        }
        let stmt = match self.tok {
            "do" => {
                self.pop();
                let body = self.statement()?;
                self.lines();
                self.need("while")?;
                Stmt::Do(body, self.condition()?)
            }
            "print" | "printf" => {
                let formatted = self.pop() == "printf";
                let mut args = Vec::new();
                if !self.end() && !redirect(self.tok) {
                    loop {
                        match self.expression(1, true)? {
                            Expr::Tuple(items) => args.extend(items),
                            x => args.push(x),
                        }
                        if !self.eat(",") {
                            break;
                        }
                        self.lines();
                    }
                }
                let redir = if redirect(self.tok) {
                    Some((self.pop().into(), self.expression(3, false)?))
                } else {
                    None
                };
                Stmt::Print(formatted, args, redir)
            }
            "return" | "exit" => {
                let returning = self.pop() == "return";
                let e = if self.end() { None } else { Some(self.expr()?) };
                if returning && self.action != "function" {
                    return Err("error: \x60return' used outside function context".into());
                }
                if returning {
                    Stmt::Return(e)
                } else {
                    Stmt::Exit(e)
                }
            }
            "delete" => {
                self.pop();
                Stmt::Delete(self.expr()?)
            }
            "next" => {
                self.pop();
                if matches!(self.action, "BEGIN" | "END") {
                    return Err(format!("error: \x60next' used in {} action", self.action));
                }
                Stmt::Next
            }
            "nextfile" => {
                self.pop();
                Stmt::NextFile
            }
            "break" => {
                self.pop();
                Stmt::Break
            }
            "continue" => {
                self.pop();
                Stmt::Continue
            }
            _ => Stmt::Expr(self.expr()?),
        };
        if !self.end() {
            return Err("expected end of statement".into());
        }
        self.eat(";");
        Ok(stmt)
    }
    fn before(&mut self, t: &str) -> Parsed<Option<Expr>> {
        if self.tok == t {
            Ok(None)
        } else {
            self.expr().map(Some)
        }
    }
    fn program(&mut self) -> Parsed<Program> {
        let mut result = Program::default();
        self.separators();
        while !self.tok.is_empty() {
            if self.eat("function") || (!self.posix && self.eat("func")) {
                self.action = "function";
                let id = self.ident()?;
                self.need("(")?;
                let mut params = Vec::new();
                if !self.eat(")") {
                    loop {
                        let arg = self.ident()?;
                        if params.contains(&arg) {
                            return Err(format!("duplicate parameter {arg}"));
                        }
                        params.push(arg);
                        if self.eat(")") {
                            break;
                        }
                        self.need(",")?;
                        self.lines()
                    }
                }
                self.lines();
                if result
                    .functions
                    .insert(id.clone(), (params, self.block()?))
                    .is_some()
                {
                    return Err(format!("duplicate function {id}"));
                }
            } else {
                self.action = match self.tok {
                    "BEGIN" => "BEGIN",
                    "END" => "END",
                    _ => "",
                };
                let pattern = match self.tok {
                    "BEGIN" => {
                        self.pop();
                        Pattern::Begin
                    }
                    "END" => {
                        self.pop();
                        Pattern::End
                    }
                    "BEGINFILE" if !self.traditional => {
                        self.pop();
                        Pattern::BeginFile
                    }
                    "ENDFILE" if !self.traditional => {
                        self.pop();
                        Pattern::EndFile
                    }
                    "{" => Pattern::Always,
                    _ => {
                        let first = self.expr()?;
                        if self.eat(",") {
                            self.lines();
                            Pattern::Range(first, self.expr()?)
                        } else {
                            Pattern::Test(first)
                        }
                    }
                };
                let action =
                    if matches!(pattern, Pattern::Test(_) | Pattern::Range(_, _)) && self.end() {
                        vec![Stmt::Print(false, Vec::new(), None)]
                    } else {
                        self.lines();
                        self.block()?
                    };
                result.rules.push((pattern, action));
            }
            self.separators();
        }
        Ok(result)
    }
}

fn lvalue(e: &Expr) -> bool {
    matches!(e, Expr::Var(_) | Expr::Field(_) | Expr::Index(_, _))
}
fn redirect(s: &str) -> bool {
    matches!(s, ">" | ">>" | "|" | "|&")
}

pub fn parse(source: &str) -> Parsed<Program> {
    parse_mode(source, &[], false, false, false, b"awk")
}

pub fn compile(cfg: &super::cli::Config) -> Parsed<Program> {
    let mut starts = vec![0];
    starts.extend(cfg.source.match_indices('\n').map(|(i, _)| i + 1));
    parse_mode(
        &cfg.source,
        &starts,
        cfg.traditional,
        cfg.posix,
        cfg.bytes,
        cfg.args.first().map_or(b"awk", Vec::as_slice),
    )
}

fn parse_mode(
    source: &str,
    lines_at: &[usize],
    traditional: bool,
    posix: bool,
    bytes: bool,
    program_name: &[u8],
) -> Parsed<Program> {
    let mut p = Parser {
        program_name,
        lines_at,
        source_len: source.len(),
        traditional,
        posix,
        bytes,
        rest: "",
        tok: "",
        depth: 0,
        action: "",
        space: false,
    };
    p.scan(source);
    p.program().map_err(|err| {
        let line = 1 + source[..source.len() - p.rest.len()]
            .bytes()
            .filter(|&b| b == b'\n')
            .count();
        format!("cmd. line:{line}: {err}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn division_ere_and_concatenation() {
        let p = parse(r#"/[/]x/,/end/ { print $1/2 ":" -3^2, $2 ~ /=/ > f }"#).unwrap();
        let (Pattern::Range(Expr::Regex(a), _), body) = &p.rules[0] else {
            panic!()
        };
        assert_eq!(a, b"[/]x");
        let Stmt::Print(false, args, Some((redirect, _))) = &body[0] else {
            panic!()
        };
        assert_eq!(redirect, ">");
        assert!(
            matches!(&args[0],Expr::Binary(op,l,_) if op==" " && matches!(**l,Expr::Binary(ref div,_,_) if div=="/"))
        );
        assert!(
            matches!(&args[1],Expr::Binary(_,_,r) if matches!(**r,Expr::Regex(ref s) if s==b"="))
        );
    }

    #[test]
    fn pipe_and_loop_boundaries() {
        let p = parse(
            r#"BEGIN { while (("sort" |& getline a[i]) > 0)
                if (i++ % 2) print (a[i] > limit); else break
                for (k in a) delete a[k]
            }"#,
        )
        .unwrap();
        assert!(
            matches!(&p.rules[0].1[..],[Stmt::While(_,body),Stmt::ForIn(_,_,_)] if matches!(&body[..],[Stmt::If(_,_,other)] if other==&[Stmt::Break]))
        );
        assert!(parse("{ print /unterminated }").is_err());
        assert!(parse("BEGIN { 1 = x }").is_err());
    }
}
