//! `[[ ... ]]`, as bash(1) describes it under Compound Commands and
//! Conditional Expressions.
use crate::{
    arith,
    ast::*,
    expand::Text,
    pattern::{Charset, Pattern},
    shell::{Flow, Opt, Shell, Variable, OPTIONS},
};
use bu_bytes::ByteSlice;
use bu_diag::TROUBLE;
use bu_regex::{Options, Regex};
use std::cmp::Ordering;

/// Where `=~` puts what its groups matched.
pub const MATCHES: &[u8] = b"BASH_REMATCH";

impl Shell {
    /// Decide an expression: 0 for true, 1 for false, and 2 for a regular
    /// expression that is not valid.
    pub fn condition(&mut self, condition: &Condition) -> Flow<i32> {
        self.decide(condition, false)
    }

    fn decide(&mut self, condition: &Condition, negated: bool) -> Flow<i32> {
        Ok(match condition {
            Condition::Not(inner) => (self.decide(inner, true)? == 0).into(),
            Condition::All(list) => {
                for condition in list {
                    let status = self.decide(condition, false)?;
                    if status != 0 {
                        return Ok(status);
                    }
                }
                0
            }
            Condition::Any(list) => {
                let mut status = 1;
                for condition in list {
                    status = self.decide(condition, false)?;
                    if status == 0 {
                        break;
                    }
                }
                status
            }
            Condition::Unary { operator, word } => {
                let text = self.expand_text(word)?;
                self.trace_test(negated, &[&[b'-', *operator], shown(&text)])?;
                let found = match operator {
                    b'v' => self.has_value(&text)?,
                    _ => self.unary(*operator, &text),
                };
                (!found).into()
            }
            Condition::Binary {
                operator,
                left,
                right,
            } => {
                let left = self.expand_text(left)?;
                let right = self.expand_path(right)?;
                let charset = self.charset();
                let written = match *operator {
                    "=~" => expression(&right),
                    "=" | "==" | "!=" => escaped(&right, charset),
                    _ => right.bytes().to_vec(),
                };
                let words = [shown(&left), operator.as_bytes(), shown(&written)];
                self.trace_test(negated, &words)?;
                let found = match *operator {
                    "=~" => return self.search(&left, &written),
                    "=" | "==" => Pattern::extended(&right, charset).matches(&left),
                    "!=" => !Pattern::extended(&right, charset).matches(&left),
                    "<" => left[..] < *right.bytes(),
                    ">" => left[..] > *right.bytes(),
                    "-nt" | "-ot" | "-ef" => {
                        test_expr::file_pair(&left, operator.as_bytes(), right.bytes())
                    }
                    _ => match self.compare(&left, right.bytes())? {
                        Some(order) => match *operator {
                            "-eq" => order.is_eq(),
                            "-ne" => order.is_ne(),
                            "-lt" => order.is_lt(),
                            "-le" => order.is_le(),
                            "-gt" => order.is_gt(),
                            _ => order.is_ge(),
                        },
                        None => false,
                    },
                };
                (!found).into()
            }
        })
    }

    fn trace_test(&mut self, negated: bool, words: &[&[u8]]) -> Flow {
        if !self.option(Opt::XTrace) {
            return Ok(());
        }
        let start: &[u8] = if negated { b"[[ ! " } else { b"[[ " };
        self.trace(&[start, &words.join(&b' '), b" ]]"].concat())
    }

    fn unary(&self, operator: u8, text: &[u8]) -> bool {
        match operator {
            b'o' => OPTIONS
                .iter()
                .position(|(_, name)| name.as_bytes() == text)
                .is_some_and(|index| self.is_set(index)),
            // There are no name references.
            b'R' => false,
            b'a' => test_expr::unary(b"-e", text).unwrap_or(false),
            // `-t` with something else than a number.
            _ => test_expr::unary(&[b'-', operator], text).unwrap_or(false),
        }
    }

    /// Whether the variable, the positional parameter, or the element of
    /// `BASH_REMATCH` that this names is set.
    fn has_value(&mut self, name: &[u8]) -> Flow<bool> {
        if let Ok(Ok(number)) = std::str::from_utf8(name).map(str::parse::<usize>) {
            return Ok(number <= self.parameters.len());
        }
        let subscript = name.strip_prefix(MATCHES);
        let subscript = subscript.and_then(|text| text.strip_prefix(b"[")?.strip_suffix(b"]"));
        Ok(match subscript {
            Some(b"") => false,
            Some(b"@" | b"*") => !self.matches().is_empty(),
            Some(text) => {
                let index = self.evaluate(text)?;
                index.is_some_and(|index| self.matched(index).is_some())
            }
            None => self.value(name).is_some(),
        })
    }

    fn compare(&mut self, left: &[u8], right: &[u8]) -> Flow<Option<Ordering>> {
        let Some(left) = self.evaluate(left)? else {
            return Ok(None);
        };
        let right = self.evaluate(right)?;
        Ok(right.map(|right| left.cmp(&right)))
    }

    /// Evaluate an arithmetic expression. An error only makes the condition
    /// false, but the script ends if it is one of `set -u` or of an assignment.
    fn evaluate(&mut self, text: &[u8]) -> Flow<Option<i64>> {
        match arith::evaluate(text, self) {
            Ok(value) => Ok(Some(value)),
            Err(message) if message.is_empty() => Err(self.abort()),
            Err(message) if message.ends_with(arith::UNBOUND) => {
                self.error(&message);
                Err(self.abort())
            }
            Err(message) => {
                self.error(&[b"[[: ", &message[..]].concat());
                Ok(None)
            }
        }
    }

    /// Search for a regular expression, and keep what its groups matched.
    fn search(&mut self, text: &[u8], expression: &[u8]) -> Flow<i32> {
        if repeats_nothing(expression) {
            return Ok(TROUBLE.into());
        }
        let bytes = self.charset() == Charset::Bytes;
        let (wide_text, wide_expression) = if bytes {
            (widen(text), widen(expression))
        } else {
            (text.to_vec(), expression.to_vec())
        };
        let options = Options {
            sed: true,
            ..Options::default()
        };
        let found = Regex::new_bytes(&wide_expression, options)
            .and_then(|regex| regex.gnu_captures_at_bytes(&wide_text, 0));
        let groups = match found {
            Ok(groups) => groups,
            Err(error) => {
                if error == bu_regex::Error::Limit {
                    self.error_about(b"[[", &error.to_string());
                }
                return Ok(TROUBLE.into());
            }
        };
        self.matches.clear();
        if self.variables.get(MATCHES).is_none_or(|v| !v.readonly) {
            self.variables.remove(MATCHES);
        }
        let Some(groups) = groups else {
            return Ok(1);
        };
        for group in groups {
            let matched = group.map_or(&b""[..], |range| &wide_text[range]);
            self.matches.push(if bytes {
                narrow(matched)
            } else {
                matched.to_vec()
            });
        }
        if !self.variables.contains_key(MATCHES) {
            let variable = Variable {
                value: self.matches.first().cloned(),
                ..Variable::default()
            };
            self.variables.insert(MATCHES.to_vec(), variable);
        }
        Ok(0)
    }

    /// The elements of `BASH_REMATCH`. The variable has the first one, which
    /// a script can change or unset.
    pub fn matches(&self) -> Vec<Bytes> {
        let Some(first) = self.value(MATCHES) else {
            return Vec::new();
        };
        let rest = self.matches.iter().skip(1).cloned();
        std::iter::once(first).chain(rest).collect()
    }

    /// One of those elements. A negative index counts from the end.
    pub fn matched(&self, index: i64) -> Option<Bytes> {
        let mut elements = self.matches();
        let back = if index < 0 { elements.len() as i64 } else { 0 };
        let index = usize::try_from(index.saturating_add(back)).ok()?;
        elements.get_mut(index).map(std::mem::take)
    }
}

/// A word in a trace, where an empty one needs its quotes.
fn shown(text: &[u8]) -> &[u8] {
    if text.is_empty() {
        b"''"
    } else {
        text
    }
}

/// A pattern as text, with a backslash before each quoted character.
fn escaped(text: &Text, charset: Charset) -> Bytes {
    let mut out = Vec::new();
    for (start, unit) in charset.unit_indices(text.bytes()) {
        if text.is_quoted(start) {
            out.push(b'\\');
        }
        out.extend(&text.bytes()[start..start + unit.width()]);
    }
    out
}

/// A regular expression in which quoted text stands for itself. Between
/// brackets, quotes have no effect.
fn expression(text: &Text) -> Bytes {
    let bytes = text.bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while let Some(&b) = bytes.get(i) {
        let mut end = i + 1;
        if text.is_quoted(i) {
            if b"\\.[()*+?{|^$".contains(&b) {
                out.push(b'\\');
            }
        } else if b == b'\\' {
            end = (i + 2).min(bytes.len());
        } else if b == b'[' {
            end = bracket_end(bytes, i);
        }
        out.extend(&bytes[i..end]);
        i = end;
    }
    out
}

/// Whether an operator such as `*` comes first, where it cannot repeat. POSIX
/// leaves the meaning open, and the library takes it as a character.
fn repeats_nothing(expression: &[u8]) -> bool {
    let mut first = true;
    let mut i = 0;
    while let Some(&b) = expression.get(i) {
        if first && b"*+?{".contains(&b) {
            return true;
        }
        first = b"(|".contains(&b);
        i = match b {
            b'\\' => i + 2,
            b'[' => bracket_end(expression, i),
            _ => i + 1,
        };
    }
    false
}

/// The end of the bracket expression at `start`, or of its first byte.
fn bracket_end(bytes: &[u8], start: usize) -> usize {
    let mut i = start + 1;
    i += usize::from(bytes.get(i) == Some(&b'^'));
    let first = i;
    while let Some(&b) = bytes.get(i) {
        if b == b']' && i > first {
            return i + 1;
        }
        let kind = bytes.get(i + 1).filter(|kind| b":.=".contains(kind));
        if let Some(&kind) = kind.filter(|_| b == b'[') {
            let close = bytes[i + 2..].windows(2).position(|w| w == [kind, b']']);
            i = close.map_or(i + 1, |at| i + at + 4);
        } else {
            i += 1;
        }
    }
    start + 1
}

/// In the POSIX locale a byte that is not ASCII is a character, but in no
/// class. The private use area has room for them.
const WIDE: u32 = 0xE000;

fn widen(text: &[u8]) -> Bytes {
    let wide = |&b: &u8| {
        if b.is_ascii() {
            b.into()
        } else {
            char::from_u32(WIDE + u32::from(b)).unwrap_or_default()
        }
    };
    text.iter().map(wide).collect::<String>().into()
}

fn narrow(text: &[u8]) -> Bytes {
    let units = text.units().filter_map(|unit| unit.scalar());
    units.map(|c| u32::from(c) as u8).collect()
}
