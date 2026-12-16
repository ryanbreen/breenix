use super::Result;
use std::rc::Rc;

pub enum Expr {
    Literal(String),
    Var(String),
    Index(String, Box<Expr>),
    Array(String),
    Call(String, Vec<Expr>),
    Group(Box<Expr>),
    Unary(String, Box<Expr>, bool),
    Binary(String, Box<Expr>, Box<Expr>),
    Text(String),
}
pub struct Param {
    pub name: String,
    pub array: bool,
    pub reference: bool,
}
pub struct Function {
    pub params: Vec<Param>,
    pub locals: Vec<Param>,
    pub body: Vec<Stmt>,
    pub void: bool,
}
pub enum Stmt {
    Block(Vec<Stmt>),
    If(Expr, Box<Stmt>, Option<Box<Stmt>>),
    Loop(Option<Expr>, Option<Expr>, Option<Expr>, Box<Stmt>),
    Define(String, Rc<Function>),
    Return(Option<Expr>),
    Print(Vec<Expr>),
    Command(String),
    Eval(Expr),
}
pub fn assignment(op: &str) -> bool {
    matches!(op, "=" | "+=" | "-=" | "*=" | "/=" | "%=" | "^=")
}
#[derive(Default)]
pub struct Lexer {
    pub tokens: Vec<String>,
    pub illegal: Vec<u8>,
    comment: bool,
    string: Option<String>,
    depth: i32,
    continued_number: bool,
}
impl Lexer {
    pub fn line(&mut self, line: &[u8], strict: bool) -> bool {
        let mut chars = line.iter().copied().map(char::from).peekable();
        while let Some(c) = chars.next() {
            if self.comment {
                if c == '*' && chars.next_if_eq(&'/').is_some() {
                    self.comment = false
                }
                continue;
            }
            if let Some(s) = &mut self.string {
                if c == '"' {
                    self.tokens.push(self.string.take().unwrap())
                } else {
                    s.push(c)
                }
                continue;
            }
            let resume = std::mem::take(&mut self.continued_number);
            let mut token = c.to_string();
            match c {
                '/' if chars.next_if_eq(&'*').is_some() => {
                    self.comment = true;
                    continue;
                }
                '#' if !strict => break,
                '"' => {
                    self.string = Some(token);
                    continue;
                }
                '\\' if chars.peek() == Some(&'\n') => return false,
                c if c.is_ascii_whitespace() => continue,
                '{' => self.depth += 1,
                '}' => self.depth -= 1,
                'a'..='z' => {
                    while let Some(x) =
                        chars.next_if(|x| x.is_ascii_lowercase() || x.is_ascii_digit() || *x == '_')
                    {
                        token.push(x)
                    }
                }
                '0'..='9' | 'A'..='Z' | '.' => {
                    if resume {
                        token = self.tokens.pop().unwrap();
                        token.push(c);
                    }
                    while let Some(x) =
                        chars.next_if(|x| x.is_ascii_digit() || x.is_ascii_uppercase() || *x == '.')
                    {
                        token.push(x)
                    }
                    self.continued_number = chars.clone().eq("\\\n".chars());
                    if self.continued_number {
                        self.tokens.push(token);
                        return false;
                    }
                }
                c if !c.is_ascii() => {
                    self.illegal.push(c as u8);
                    continue;
                }
                _ => {
                    if let Some(x) = chars.next_if(|x| {
                        *x == '=' && "+-*/%^<>!=".contains(c) || *x == c && "+-&|".contains(c)
                    }) {
                        token.push(x)
                    }
                }
            }
            self.tokens.push(token)
        }
        if self.string.is_some() || self.comment {
            return false;
        }
        if self.depth > 0 {
            self.tokens.push(";".into());
            return false;
        }
        // A completed header still needs a statement. An ordinary call
        // ending in ')' must execute immediately, even on an interactive pipe.
        if self.tokens.last().is_some_and(|s| s == ")") {
            if let Some(i) = opening_paren(&self.tokens, self.tokens.len() - 1) {
                let before = &self.tokens[..i];
                if matches!(
                    before.last().map(String::as_str),
                    Some("if" | "while" | "for")
                ) || matches!(before, [.., keyword, _] if keyword == "define")
                    || matches!(before, [.., keyword, modifier, _] if keyword == "define" && modifier == "void")
                {
                    return false;
                }
            }
        }
        self.depth = 0;
        true
    }
}
// A POSIX condition allows a single comparison, in the middle clause
// for a for-loop. Track parentheses separately from transaction boundaries.
fn condition(words: &[String]) -> bool {
    let mut depth = 0;
    let mut start = None;
    let mut clause = 0;
    let mut seen = false;
    for (i, word) in words.iter().enumerate() {
        match word.as_str() {
            "(" => {
                depth += 1;
                if i > 0 && matches!(words[i - 1].as_str(), "if" | "while" | "for") {
                    start = Some((depth, words[i - 1] == "for"));
                    clause = 0;
                    seen = false;
                }
            }
            ")" => {
                if start.is_some_and(|(d, _)| d == depth) {
                    start = None
                }
                depth -= 1;
            }
            ";" => {
                clause += 1;
                seen = false;
            }
            "<" | ">" | "<=" | ">=" | "==" | "!=" => seen = true,
            _ => (),
        }
    }
    start.is_some_and(|(_, is_for)| !seen && (!is_for || clause == 1))
}
fn in_for(words: &[String], index: usize) -> bool {
    opening_paren(words, index).is_some_and(|i| i > 0 && words[i - 1] == "for")
}
fn opening_paren(words: &[String], index: usize) -> Option<usize> {
    let mut nested = 0;
    for i in (0..index).rev() {
        match words[i].as_str() {
            ")" => nested += 1,
            "(" if nested == 0 => return Some(i),
            "(" => nested -= 1,
            _ => (),
        }
    }
    None
}
pub fn extension(words: &[String], index: usize) -> Option<String> {
    let word = words[index].as_str();
    let prev = index.checked_sub(1).map(|i| words[i].as_str());
    match word {
        ";" if (prev == Some("(") && index >= 2 && words[index - 2] == "for")
            || prev == Some(";") && in_for(words, index) =>
        {
            Some("Missing expression in for statement".into())
        }
        ")" if prev == Some(";") && in_for(words, index) => {
            Some("Missing expression in for statement".into())
        }
        "*" if matches!(prev, Some("(" | ",")) => Some("variable array parameter".into()),
        "return"
            if words
                .get(index + 1)
                .is_some_and(|s| !matches!(s.as_str(), "(" | ";" | "}")) =>
        {
            Some("return expression requires parenthesis".into())
        }
        "auto" | "break" | "define" | "for" | "if" | "ibase" | "length" | "obase" | "quit"
        | "return" | "scale" | "sqrt" | "while" => None,
        "<" | ">" | "<=" | ">=" | "==" | "!=" if !condition(&words[..index]) => {
            Some("comparison in expression".into())
        }
        "read" => Some("read function".into()),
        "print" | "halt" | "else" | "continue" | "void" | "limits" | "warranty" => {
            Some(format!("{word} statement"))
        }
        "." | "last" => Some("Last variable".into()),
        "&&" | "||" | "!" => Some(format!("{word} operator")),
        s if s.len() > 1 && s.as_bytes()[0].is_ascii_lowercase() => {
            Some(format!("multiple letter name - {s}"))
        }
        _ => None,
    }
}
struct Parser<'a> {
    words: &'a [String],
    at: usize,
}
pub fn parse(words: &[String]) -> Result<Vec<Stmt>> {
    let mut p = Parser { words, at: 0 };
    let list = p.list()?;
    if p.at != words.len() {
        return Err("syntax error".into());
    }
    Ok(list)
}
impl<'a> Parser<'a> {
    fn peek(&self) -> &'a str {
        self.words.get(self.at).map_or("", String::as_str)
    }
    fn take(&mut self) -> Result<&'a str> {
        let s = self.peek();
        if s.is_empty() {
            return Err("syntax error".into());
        }
        self.at += 1;
        Ok(s)
    }
    fn eat(&mut self, s: &str) -> bool {
        if self.peek() == s {
            self.at += 1;
            true
        } else {
            false
        }
    }
    fn need(&mut self, s: &str) -> Result<()> {
        if self.eat(s) {
            Ok(())
        } else {
            Err("syntax error".into())
        }
    }
    fn expr(&mut self, min: u8) -> Result<Expr> {
        let first = self.take()?;
        let mut x = match first {
            "(" => {
                let e = self.expr(1)?;
                self.need(")")?;
                Expr::Group(Box::new(e))
            }
            "-" | "!" | "++" | "--" => Expr::Unary(
                first.into(),
                Box::new(self.expr(if first == "!" { 4 } else { 9 })?),
                false,
            ),
            "." => Expr::Var("last".into()),
            s if s.starts_with('"') => Expr::Text(s[1..].into()),
            s if s.as_bytes()[0].is_ascii_lowercase() => {
                if self.eat("(") {
                    let mut args = vec![];
                    if !self.eat(")") {
                        loop {
                            args.push(self.expr(1)?);
                            if !self.eat(",") {
                                break;
                            }
                        }
                        self.need(")")?
                    }
                    Expr::Call(s.into(), args)
                } else if matches!(s, "read" | "random") {
                    return Err("syntax error".into());
                } else if self.eat("[") {
                    if self.eat("]") {
                        Expr::Array(s.into())
                    } else {
                        let i = self.expr(1)?;
                        self.need("]")?;
                        Expr::Index(s.into(), Box::new(i))
                    }
                } else {
                    Expr::Var(s.into())
                }
            }
            s if s.starts_with('.')
                || s.as_bytes()[0].is_ascii_digit()
                || s.as_bytes()[0].is_ascii_uppercase() =>
            {
                Expr::Literal(s.into())
            }
            _ => return Err("syntax error".into()),
        };
        loop {
            let op = self.peek();
            let p = match op {
                "||" => 1,
                "&&" => 2,
                "<" | ">" | "<=" | ">=" | "==" | "!=" => 4,
                s if assignment(s) => 5,
                "+" | "-" => 6,
                "*" | "/" | "%" => 7,
                "^" => 8,
                "++" | "--" => 10,
                _ => break,
            };
            // An assignment binds to the adjacent lvalue even inside a sum.
            if p < min && !(assignment(op) && matches!(x, Expr::Var(_) | Expr::Index(..))) {
                break;
            }
            self.at += 1;
            if p == 10 {
                x = Expr::Unary(op.into(), Box::new(x), true);
                continue;
            }
            let y = self.expr(if p == 5 || p == 8 { p } else { p + 1 })?;
            x = Expr::Binary(op.into(), Box::new(x), Box::new(y))
        }
        Ok(x)
    }
    fn list(&mut self) -> Result<Vec<Stmt>> {
        let mut list = vec![];
        while !matches!(self.peek(), "" | "}") {
            if self.eat(";") {
                continue;
            }
            list.push(self.stmt()?);
            if !matches!(self.peek(), "" | "}" | ";") {
                return Err("syntax error".into());
            }
        }
        Ok(list)
    }
    fn params(&mut self) -> Result<Vec<Param>> {
        let mut params: Vec<Param> = vec![];
        loop {
            let reference = self.eat("*");
            let name = self.take()?.to_owned();
            if matches!(
                name.as_str(),
                "scale" | "ibase" | "obase" | "read" | "length" | "sqrt"
            ) || !name.as_bytes()[0].is_ascii_lowercase()
            {
                return Err("syntax error".into());
            }
            let array = self.eat("[");
            if array {
                self.need("]")?
            }
            if params.iter().any(|p| p.name == name && p.array == array) {
                return Err("duplicate parameter names".into());
            }
            params.push(Param {
                name,
                array,
                reference,
            });
            if !self.eat(",") {
                break;
            }
        }
        Ok(params)
    }
    fn optional(&mut self, end: &str) -> Result<Option<Expr>> {
        if self.eat(end) {
            return Ok(None);
        }
        let x = self.expr(1)?;
        self.need(end)?;
        Ok(Some(x))
    }
    fn body(&mut self) -> Result<Box<Stmt>> {
        while self.eat(";") {}
        Ok(Box::new(self.stmt()?))
    }
    fn stmt(&mut self) -> Result<Stmt> {
        let word = self.peek();
        Ok(match word {
            "{" => {
                self.at += 1;
                let v = self.list()?;
                self.need("}")?;
                Stmt::Block(v)
            }
            "define" => {
                self.at += 1;
                let void = self.eat("void");
                let name = self.take()?.into();
                self.need("(")?;
                let params = if self.peek() == ")" {
                    vec![]
                } else {
                    self.params()?
                };
                self.need(")")?;
                while self.eat(";") {}
                self.need("{")?;
                while self.eat(";") {}
                let locals = if self.eat("auto") {
                    self.params()?
                } else {
                    vec![]
                };
                let body = self.list()?;
                self.need("}")?;
                Stmt::Define(
                    name,
                    Rc::new(Function {
                        params,
                        locals,
                        body,
                        void,
                    }),
                )
            }
            "if" | "while" => {
                self.at += 1;
                self.need("(")?;
                let cond = self.expr(1)?;
                self.need(")")?;
                let body = self.body()?;
                if word == "while" {
                    Stmt::Loop(None, Some(cond), None, body)
                } else {
                    let after = self.at;
                    while self.eat(";") {}
                    let alt = if self.eat("else") {
                        Some(self.body()?)
                    } else {
                        self.at = after;
                        None
                    };
                    Stmt::If(cond, body, alt)
                }
            }
            "for" => {
                self.at += 1;
                self.need("(")?;
                Stmt::Loop(
                    self.optional(";")?,
                    self.optional(";")?,
                    self.optional(")")?,
                    self.body()?,
                )
            }
            "print" => {
                self.at += 1;
                let mut v = vec![self.expr(1)?];
                while self.eat(",") {
                    v.push(self.expr(1)?)
                }
                Stmt::Print(v)
            }
            "return" => {
                self.at += 1;
                Stmt::Return(if matches!(self.peek(), "" | ";" | "}") {
                    None
                } else {
                    Some(self.expr(1)?)
                })
            }
            "break" | "continue" | "halt" | "quit" | "limits" | "warranty" => {
                Stmt::Command(self.take()?.into())
            }
            _ => Stmt::Eval(self.expr(1)?),
        })
    }
}
