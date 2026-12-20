//! The Plural-Forms field of a catalog's header, from "Additional functions for
//! plural forms" in the GNU gettext manual. The expression is C's, with decimal
//! numbers and `n`. It comes from a file, so nesting has a limit.

/// Languages need a handful of levels.
const DEPTH_LIMIT: usize = 100;

/// Which form the header selects for `n`. A field that is missing or malformed
/// selects as English does. A division by 0 gives no form.
pub fn form(header: &[u8], n: u64) -> Option<usize> {
    let (forms, value) = declared(header, n).unwrap_or((2, Some(u64::from(n != 1))));
    let value = value?;
    // A value past the number of forms takes the first, as the reference does.
    Some(if value < forms { value as usize } else { 0 })
}

/// The number of forms, and the value of the expression.
fn declared(header: &[u8], n: u64) -> Option<(u64, Value)> {
    let forms = after(header, b"nplurals=")?.trim_ascii_start();
    let mut forms = Parser { rest: forms, n };
    let forms = forms.number()?;
    let text = after(header, b"plural=")?;
    let end = text.iter().position(|b| matches!(b, b';' | b'\n' | 0));
    let mut parser = Parser {
        rest: &text[..end.unwrap_or(text.len())],
        n,
    };
    let value = parser.choice(DEPTH_LIMIT)?;
    parser.peek().is_none().then_some((forms, value))
}

/// The text behind the first `key`.
pub fn after<'a>(text: &'a [u8], key: &[u8]) -> Option<&'a [u8]> {
    let start = text.windows(key.len()).position(|part| part == key)?;
    Some(&text[start + key.len()..])
}

/// Empty after a division by 0, which only counts where C evaluates it.
type Value = Option<u64>;

/// Evaluates while it parses, since each expression is used once. An empty outer
/// result is a syntax error.
struct Parser<'a> {
    rest: &'a [u8],
    n: u64,
}

/// Each operator of two operands, with its precedence. One that starts another
/// comes after it.
const OPERATORS: [(&[u8], u8); 13] = [
    (b"||", 1),
    (b"&&", 2),
    (b"==", 3),
    (b"!=", 3),
    (b"<=", 4),
    (b">=", 4),
    (b"<", 4),
    (b">", 4),
    (b"+", 5),
    (b"-", 5),
    (b"*", 6),
    (b"/", 6),
    (b"%", 6),
];

impl Parser<'_> {
    fn peek(&mut self) -> Option<u8> {
        self.rest = self.rest.trim_ascii_start();
        self.rest.first().copied()
    }
    fn take(&mut self, byte: u8) -> Option<()> {
        (self.peek()? == byte).then(|| self.rest = &self.rest[1..])
    }
    fn number(&mut self) -> Option<u64> {
        let len = self.rest.iter().take_while(|b| b.is_ascii_digit()).count();
        let (digits, rest) = self.rest.split_at(len);
        self.rest = rest;
        // Arithmetic is that of an unsigned long, which wraps.
        let value = digits.iter().fold(0u64, |value, b| {
            value.wrapping_mul(10).wrapping_add(u64::from(b - b'0'))
        });
        (len != 0).then_some(value)
    }

    /// `condition ? value : value`, or just a value.
    fn choice(&mut self, depth: usize) -> Option<Value> {
        let depth = depth.checked_sub(1)?;
        let condition = self.operation(1, depth)?;
        if self.take(b'?').is_none() {
            return Some(condition);
        }
        let yes = self.choice(depth)?;
        self.take(b':')?;
        let no = self.choice(depth)?;
        Some(condition.and_then(|condition| if condition != 0 { yes } else { no }))
    }

    /// Operators of at least this precedence, from left to right.
    fn operation(&mut self, lowest: u8, depth: usize) -> Option<Value> {
        let mut left = self.operand(depth)?;
        loop {
            self.peek();
            let found = OPERATORS.iter().find(|o| self.rest.starts_with(o.0));
            let Some(&(name, level)) = found.filter(|o| o.1 >= lowest) else {
                return Some(left);
            };
            self.rest = &self.rest[name.len()..];
            let right = self.operation(level + 1, depth)?;
            left = apply(name, left, right);
        }
    }

    fn operand(&mut self, depth: usize) -> Option<Value> {
        let mut nots = 0usize;
        while self.take(b'!').is_some() {
            nots += 1;
        }
        let value = match self.peek()? {
            b'n' => {
                self.take(b'n')?;
                Some(self.n)
            }
            b'(' => {
                self.take(b'(')?;
                let value = self.choice(depth)?;
                self.take(b')')?;
                value
            }
            _ => Some(self.number()?),
        };
        Some(match nots {
            0 => value,
            _ => value.map(|value| u64::from((value == 0) == (nots % 2 == 1))),
        })
    }
}

fn apply(name: &[u8], left: Value, right: Value) -> Value {
    let left = left?;
    match (name, left) {
        (b"||", 1..) => return Some(1),
        (b"&&", 0) => return Some(0),
        _ => {}
    }
    let right = right?;
    Some(match name {
        b"||" | b"&&" => (right != 0).into(),
        b"==" => (left == right).into(),
        b"!=" => (left != right).into(),
        b"<=" => (left <= right).into(),
        b">=" => (left >= right).into(),
        b"<" => (left < right).into(),
        b">" => (left > right).into(),
        b"+" => left.wrapping_add(right),
        b"-" => left.wrapping_sub(right),
        b"*" => left.wrapping_mul(right),
        b"/" => left.checked_div(right)?,
        _ => left.checked_rem(right)?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn select(expression: &str, n: u64) -> Option<usize> {
        form(format!("nplurals=9; plural={expression};").as_bytes(), n)
    }

    /// The expected forms are the rules that the manual gives for each language.
    #[test]
    fn languages_of_the_manual() {
        let russian =
            "n%10==1 && n%100!=11 ? 0 : n%10>=2 && n%10<=4 && (n%100<10 || n%100>=20) ? 1 : 2";
        let arabic =
            "n==0 ? 0 : n==1 ? 1 : n==2 ? 2 : n%100>=3 && n%100<=10 ? 3 : n%100>=11 ? 4 : 5";
        let cases: [(&str, &[(u64, usize)]); 4] = [
            ("0", &[(0, 0), (1, 0), (2, 0)]),
            ("n>1", &[(0, 0), (1, 0), (2, 1), (u64::MAX, 1)]),
            (
                russian,
                &[(1, 0), (11, 2), (21, 0), (3, 1), (13, 2), (104, 1), (0, 2)],
            ),
            (
                arabic,
                &[(0, 0), (1, 1), (2, 2), (110, 3), (99, 4), (102, 5)],
            ),
        ];
        for (expression, forms) in cases {
            for &(n, expected) in forms {
                assert_eq!(select(expression, n), Some(expected), "{expression}, {n}");
            }
        }
    }

    /// The reference gives the same answers, apart from division by 0, where
    /// it is killed by a signal.
    #[test]
    fn expressions_follow_c() {
        for (expression, expected) in [
            ("7-4-2", Some(1)),
            ("2*3%4", Some(2)),
            ("3>2>1", Some(0)),
            ("2==2==1", Some(1)),
            ("!n+1", Some(1)),
            ("!!n+1", Some(2)),
            ("(n-3)>5", Some(1)),
            ("\tn\t==\t2", Some(1)),
            ("2==18446744073709551618", Some(1)),
            ("n/0", None),
            ("n%(n-n)", None),
            ("n==2 ? 3 : n/0", Some(3)),
            ("n==2 || n/0", Some(1)),
            ("n==3 && n/0", Some(0)),
            ("n==3 || n/0", None),
            ("9", Some(0)),
        ] {
            assert_eq!(select(expression, 2), expected, "{expression}");
        }
    }

    #[test]
    fn a_malformed_field_selects_as_english_does() {
        let nested = |depth| format!("{}2{}", "(".repeat(depth), ")".repeat(depth));
        assert_eq!(select(&nested(50), 1), Some(2));
        let hostile = ["(", "!(", "n?", "n?n:", "1+(", "1||("].map(|part| part.repeat(1 << 18));
        let malformed = ["", "n==", "2 bogus", "n&1", "-n+4", "(2", "n?1", "0x2", "m"];
        let malformed = malformed.map(str::to_owned).into_iter().chain(hostile);
        for expression in malformed.chain([nested(1 << 18)]) {
            let start = &expression[..expression.len().min(9)];
            assert_eq!(select(&expression, 1), Some(0), "{start}");
            assert_eq!(select(&expression, 2), Some(1), "{start}");
        }
        for header in ["", "plural=0;", "nplurals=3;", "nplurals = 3; plural=2;"] {
            assert_eq!(form(header.as_bytes(), 5), Some(1), "{header}");
        }
    }
}
