//! The filter language of the commands that list objects: scols-filter(5).
//! A command gives the columns it knows and says which of them hold numbers.
#![forbid(unsafe_code)]
use bu_regex::{Options, Regex};
use std::{
    cmp::Ordering,
    io::{self, Result},
};
fn bad() -> io::Error {
    io::Error::other("invalid filter expression")
}
enum Value {
    /// A column, and whether it holds numbers.
    Field(String, bool),
    Literal(Vec<u8>),
    Numeric(Vec<u8>),
}
impl Value {
    fn numeric(&self) -> bool {
        match self {
            Self::Numeric(_) => true,
            Self::Field(_, numeric) => *numeric,
            Self::Literal(_) => false,
        }
    }
    fn bytes(&self, get: &impl Fn(&str) -> Vec<u8>) -> Vec<u8> {
        match self {
            Self::Field(k, _) => get(k),
            Self::Literal(v) | Self::Numeric(v) => v.clone(),
        }
    }
}
enum Op {
    Eq,
    Ne,
    Lt,
    Gt,
    Le,
    Ge,
}
enum Node {
    Or(Box<Node>, Box<Node>),
    And(Box<Node>, Box<Node>),
    Not(Box<Node>),
    Truth(Value),
    Compare(Value, Op, Value),
    Match(Value, Box<Regex>, bool),
}
fn integer(v: &[u8]) -> Option<u64> {
    let s = std::str::from_utf8(v).ok()?;
    if let Ok(n) = s.parse() {
        return Some(n);
    }
    let s = s.strip_suffix("iB").unwrap_or(s);
    let power = b"KMGTPEZY"
        .iter()
        .position(|x| Some(x) == s.as_bytes().last())?;
    s[..s.len() - 1]
        .parse::<u64>()
        .ok()?
        .checked_mul(1024u64.checked_pow(power as u32 + 1)?)
}
fn number(v: &[u8]) -> Option<f64> {
    if v.contains(&b'.') {
        return std::str::from_utf8(v)
            .ok()?
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite());
    }
    integer(v).map(|n| n as f64)
}
impl Node {
    fn test(&self, get: &impl Fn(&str) -> Vec<u8>) -> Result<bool> {
        Ok(match self {
            Self::Or(a, b) => a.test(get)? || b.test(get)?,
            Self::And(a, b) => a.test(get)? && b.test(get)?,
            Self::Not(a) => !a.test(get)?,
            Self::Truth(a) => !matches!(a.bytes(get).as_slice(), b"" | b"0" | b"false"),
            Self::Match(a, re, neg) => re.is_match_bytes(&a.bytes(get)).map_err(|_| bad())? != *neg,
            Self::Compare(a, op, b) => {
                let (x, y) = (a.bytes(get), b.bytes(get));
                let cmp = if !a.numeric() && !b.numeric() {
                    x.cmp(&y)
                } else if let (Some(m), Some(n)) = (integer(&x), integer(&y)) {
                    m.cmp(&n)
                } else if let (Some(m), Some(n)) = (number(&x), number(&y)) {
                    m.partial_cmp(&n).unwrap_or(Ordering::Equal)
                } else {
                    return Ok(matches!(op, Op::Ne));
                };
                match op {
                    Op::Eq => cmp.is_eq(),
                    Op::Ne => cmp.is_ne(),
                    Op::Lt => cmp.is_lt(),
                    Op::Le => cmp.is_le(),
                    Op::Ge => cmp.is_ge(),
                    Op::Gt => cmp.is_gt(),
                }
            }
        })
    }
}
/// The name of the column a word gives, and whether it holds numbers.
type Columns<'a> = &'a dyn Fn(&[u8]) -> Result<(String, bool)>;
struct Parser<'a>(&'a [u8], Columns<'a>);
impl Parser<'_> {
    fn eat(&mut self, t: &[u8]) -> bool {
        self.0 = self.0.trim_ascii_start();
        let Some(head) = self.0.get(..t.len()) else {
            return false;
        };
        if !head.eq_ignore_ascii_case(t)
            || t[0].is_ascii_alphabetic()
                && self.0.get(t.len()).is_some_and(u8::is_ascii_alphanumeric)
        {
            return false;
        }
        self.0 = &self.0[t.len()..];
        true
    }
    fn value(&mut self) -> Result<Value> {
        self.0 = self.0.trim_ascii_start();
        if let [q @ (b'\'' | b'"'), tail @ ..] = self.0 {
            let n = tail.iter().position(|c| c == q).ok_or_else(bad)?;
            self.0 = &tail[n + 1..];
            return Ok(Value::Literal(tail[..n].to_vec()));
        }
        let n = self
            .0
            .iter()
            .take_while(|c| c.is_ascii_alphanumeric() || b"_.%:/-".contains(c))
            .count();
        let (word, rest) = self.0.split_at(n);
        self.0 = rest;
        if word.eq_ignore_ascii_case(b"true") || word.eq_ignore_ascii_case(b"false") {
            return Ok(Value::Literal(word.to_ascii_lowercase()));
        }
        if word.first().is_some_and(u8::is_ascii_digit) && number(word).is_some() {
            return Ok(Value::Numeric(word.to_vec()));
        }
        let (name, numeric) = self.1(word)?;
        Ok(Value::Field(name, numeric))
    }
    fn expr(&mut self, level: u8, depth: u8) -> Result<Node> {
        if depth > 48 {
            return Err(bad());
        }
        if level < 2 {
            let mut a = self.expr(level + 1, depth)?;
            while if level == 0 {
                self.eat(b"||") || self.eat(b"or")
            } else {
                self.eat(b"&&") || self.eat(b"and")
            } {
                let b = Box::new(self.expr(level + 1, depth)?);
                a = if level == 0 {
                    Node::Or(Box::new(a), b)
                } else {
                    Node::And(Box::new(a), b)
                };
            }
            return Ok(a);
        }
        if self.eat(b"!") || self.eat(b"not") {
            return Ok(Node::Not(Box::new(self.expr(2, depth + 1)?)));
        }
        if self.eat(b"(") {
            let a = self.expr(0, depth + 1)?;
            if !self.eat(b")") {
                return Err(bad());
            }
            return Ok(a);
        }
        let left = self.value()?;
        let neg = self.eat(b"!~");
        if neg || self.eat(b"=~") {
            let Value::Literal(s) = self.value()? else {
                return Err(bad());
            };
            let re = Regex::new_bytes(
                &s,
                Options {
                    extended: true,
                    ..Default::default()
                },
            )
            .map_err(|_| bad())?;
            return Ok(Node::Match(left, Box::new(re), neg));
        }
        for (symbol, word, op) in [
            ("==", "eq", Op::Eq),
            ("!=", "ne", Op::Ne),
            (">=", "ge", Op::Ge),
            ("<=", "le", Op::Le),
            (">", "gt", Op::Gt),
            ("<", "lt", Op::Lt),
        ] {
            if self.eat(symbol.as_bytes()) || self.eat(word.as_bytes()) {
                return Ok(Node::Compare(left, op, self.value()?));
            }
        }
        Ok(Node::Truth(left))
    }
}
pub struct Filter(Node);
impl Filter {
    /// Whether a row passes. `get` gives its value for a column.
    pub fn test(&self, get: &impl Fn(&str) -> Vec<u8>) -> Result<bool> {
        self.0.test(get)
    }
}
pub fn parse(s: &[u8], columns: Columns<'_>) -> Result<Filter> {
    if s.len() > 4096 {
        return Err(bad());
    }
    let mut p = Parser(s, columns);
    let node = p.expr(0, 0)?;
    if !p.0.trim_ascii().is_empty() {
        return Err(bad());
    }
    Ok(Filter(node))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn column(word: &[u8]) -> Result<(String, bool)> {
        let name = String::from_utf8_lossy(word).to_uppercase();
        match name.as_str() {
            "PID" | "FD" | "INODE" => Ok((name, true)),
            "NAME" => Ok((name, false)),
            _ => Err(bad()),
        }
    }
    #[test]
    fn typed_filter() {
        let parse = |text: &[u8]| parse(text, &column);
        let q = parse(b"!(PID < 20 or FD != 1) and NAME =~ '^a\xff'").unwrap();
        for (pid, ok) in [("9", false), ("20", true)] {
            let get = |name: &str| match name {
                "PID" => pid.as_bytes().to_vec(),
                "FD" => b"1".to_vec(),
                "NAME" => b"a\xffz".to_vec(),
                _ => panic!(),
            };
            assert_eq!(q.test(&get).unwrap(), ok);
        }
        assert!(parse(b"PID == 1 or UNKNOWN").is_err());
        let large = parse(b"INODE == 9007199254740993").unwrap();
        assert!(!large.test(&|_| b"9007199254740992".to_vec()).unwrap());
        let named = parse(b"NAME == '01'").unwrap();
        assert!(!named.test(&|_| b"1".to_vec()).unwrap());
    }
}
