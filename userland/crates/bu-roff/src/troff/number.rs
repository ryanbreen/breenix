//! Numeric expressions, registers, and their formats (groff(7), "Numerical
//! expressions" and "Registers").
use super::{
    input::{text, Item, Tok},
    Troff, HORIZONTAL, INCH, VERTICAL,
};

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Register {
    pub value: i64,
    pub step: i64,
    /// Empty for plain digits, or as `.af` was given it.
    pub format: String,
}

impl Troff<'_> {
    /// Parse an expression that starts at `self.tok`, and leave `self.tok`
    /// after it. A problem is reported here and is `None`.
    pub(crate) fn number(&mut self, scale: char) -> Option<i64> {
        self.sum(scale, false)
    }

    /// Like `number`, but a leading sign counts from `old`.
    pub(crate) fn number_from(&mut self, scale: char, old: Option<i64>) -> Option<i64> {
        match (&self.tok, old) {
            (&Tok::Char(sign @ ('+' | '-')), Some(old)) => {
                self.next();
                let n = self.number(scale)?;
                Some(if sign == '+' { old + n } else { old - n })
            }
            _ => self.number(scale),
        }
    }

    fn blanks(&mut self, inside: bool) {
        while inside && self.tok == Tok::Space {
            self.next();
        }
    }

    /// Operators have no precedence and group from the left.
    fn sum(&mut self, scale: char, inside: bool) -> Option<i64> {
        self.blanks(inside);
        let mut left = self.term(scale)?;
        loop {
            self.blanks(inside);
            let Tok::Char(op) = self.tok else {
                return Some(left);
            };
            if !"+-*/%<>=&:".contains(op) {
                return Some(left);
            }
            self.next();
            let second = match (op, &self.tok) {
                ('<' | '>', &Tok::Char(c @ ('=' | '?'))) => c,
                ('=', Tok::Char('=')) => '=',
                _ => ' ',
            };
            if second != ' ' {
                self.next();
            }
            self.blanks(inside);
            let right = self.term(scale)?;
            left = match (op, second) {
                ('+', _) => left.wrapping_add(right),
                ('-', _) => left.wrapping_sub(right),
                ('*', _) => left.wrapping_mul(right),
                ('/' | '%', _) if right == 0 => {
                    let what = if op == '/' { "division" } else { "modulus" };
                    self.say(&format!("error: {what} by zero"));
                    return None;
                }
                ('/', _) => left.wrapping_div(right),
                ('%', _) => left.wrapping_rem(right),
                ('<', '=') => i64::from(left <= right),
                ('>', '=') => i64::from(left >= right),
                ('<', '?') => left.min(right),
                ('>', '?') => left.max(right),
                ('<', _) => i64::from(left < right),
                ('>', _) => i64::from(left > right),
                ('=', _) => i64::from(left == right),
                ('&', _) => i64::from(left > 0 && right > 0),
                _ => i64::from(left > 0 || right > 0),
            };
        }
    }

    fn term(&mut self, scale: char) -> Option<i64> {
        match self.tok {
            Tok::Char('-') => {
                self.next();
                self.term(scale).map(i64::wrapping_neg)
            }
            Tok::Char('+') => {
                self.next();
                self.term(scale)
            }
            Tok::Char('|') => {
                self.next();
                let origin = self.origin;
                self.term(scale).map(|n| n - origin)
            }
            Tok::Char('(') => {
                self.next();
                self.blanks(true);
                let mut scale = scale;
                // `(c;expr)` gives the expression another default unit.
                if let (Tok::Char(unit), true) = (&self.tok, self.peek_is(';')) {
                    if "icpPmnuvMsfz".contains(*unit) {
                        scale = *unit;
                        self.next();
                        self.next();
                    }
                }
                let value = self.sum(scale, true)?;
                if self.tok == Tok::Char(')') {
                    self.next();
                } else {
                    self.say("warning: expected ')'");
                }
                Some(value)
            }
            Tok::Char('0'..='9' | '.') => self.literal(scale),
            _ => {
                let got = match &self.tok {
                    Tok::Char(c) => format!("got '{c}'"),
                    Tok::Newline => "got a newline".into(),
                    Tok::Space => "got a space".into(),
                    Tok::Tab => "got a tab".into(),
                    Tok::Special(name) => format!("got a special character '{name}'"),
                    _ => "got an escape sequence".into(),
                };
                self.say(&format!("warning: expected numeric expression, {got}"));
                None
            }
        }
    }

    fn literal(&mut self, scale: char) -> Option<i64> {
        let (mut digits, mut divisor): (i64, i64) = (0, 1);
        let mut fraction = false;
        while let Tok::Char(c) = self.tok {
            match c {
                '0'..='9' => {
                    // Further decimals are below every unit.
                    if divisor < 100_000 {
                        digits = digits
                            .saturating_mul(10)
                            .saturating_add(i64::from(c as u32 - '0' as u32));
                        if fraction {
                            divisor *= 10;
                        }
                    }
                }
                '.' if !fraction => fraction = true,
                _ => break,
            }
            self.next();
        }
        let mut unit = scale;
        if let Tok::Char(c) = self.tok {
            if "icpPmnuvMsfz".contains(c) {
                unit = c;
                self.next();
            }
        }
        let (times, over) = match unit {
            'i' => (INCH, 1),
            'c' => (INCH * 100, 254),
            'p' => (INCH, 72),
            'P' => (INCH, 6),
            'm' | 'n' => (HORIZONTAL, 1),
            'M' => (HORIZONTAL, 100),
            'v' => (self.env.spacing, 1),
            'f' => (65536, 1),
            _ => (1, 1),
        };
        Some(digits.saturating_mul(times) / (divisor * over))
    }

    /// Evaluate an expression held in a string.
    pub(crate) fn measure(&mut self, expression: &str, scale: char) -> Option<i64> {
        self.measure_from(expression, scale, None)
    }

    pub(crate) fn measure_from(
        &mut self,
        expression: &str,
        scale: char,
        old: Option<i64>,
    ) -> Option<i64> {
        let mut items = text(expression);
        items.push(Item::Char('\n'));
        self.push_text(items);
        let tok = self.tok.clone();
        self.next();
        let value = self.number_from(scale, old);
        while !matches!(self.tok, Tok::Newline | Tok::Eof) {
            self.next();
        }
        self.tok = tok;
        value
    }

    /// The number in an escape's delimited argument.
    pub(crate) fn delimited_number(&mut self, scale: char) -> Option<i64> {
        let origin = std::mem::take(&mut self.origin);
        self.next();
        if matches!(self.tok, Tok::Newline | Tok::Eof) {
            return None;
        }
        let (open, level) = (self.tok.clone(), self.level);
        self.next();
        self.origin = origin;
        let value = self.number(scale);
        self.origin = 0;
        // bcapture: whatever follows the number ends the argument, so the rest
        // of a bad one is text.
        let closed = self.tok == open && self.level == level;
        if !closed && matches!(self.tok, Tok::Newline | Tok::Eof) {
            self.push_text(text("\n"));
        }
        value
    }

    /// The value of a register that a document may set.
    pub(crate) fn number_of(&self, name: &str) -> i64 {
        self.register_names
            .get(name)
            .map_or(0, |&i| self.registers[i].value)
    }

    pub(crate) fn has_register(&self, name: &str) -> bool {
        self.register_names.contains_key(name) || self.computed(name).is_some()
    }

    fn register(&mut self, name: &str) -> &mut Register {
        let index = *self
            .register_names
            .entry(name.to_owned())
            .or_insert_with(|| {
                self.registers.push(Register::default());
                self.registers.len() - 1
            });
        &mut self.registers[index]
    }

    pub(crate) fn set_register(&mut self, name: &str, value: i64) {
        match name {
            // The first page has its number from the command line or `.bp`.
            "%" => {
                if self.top.started {
                    self.page_number = value;
                }
            }
            "nl" => self.top.position = value,
            _ => self.register(name).value = value,
        }
    }

    pub(crate) fn set_step(&mut self, name: &str, step: i64) {
        self.register(name).step = step;
    }

    /// `\n+x` and `\n-x`.
    pub(crate) fn step(&mut self, name: &str, sign: char) {
        let register = self.register(name);
        let step = register.step;
        register.value += if sign == '+' { step } else { -step };
    }

    pub(crate) fn set_format(&mut self, name: &str, format: &str) {
        self.register(name).format = format.to_owned();
    }

    /// `\g`: a register's format, or nothing for one never set.
    pub(crate) fn format_of(&self, name: &str) -> String {
        match self.register_names.get(name) {
            Some(&i) if self.registers[i].format.is_empty() => "0".into(),
            Some(&i) => self.registers[i].format.clone(),
            None => String::new(),
        }
    }

    pub(crate) fn alias_register(&mut self, new: &str, old: &str) {
        self.register(old);
        let index = self.register_names[old];
        self.register_names.insert(new.to_owned(), index);
    }

    /// A register's current numeric value, computed or stored.
    pub(crate) fn value(&self, name: &str) -> i64 {
        self.computed(name)
            .and_then(|v| v.parse().ok())
            .unwrap_or_else(|| self.number_of(name))
    }

    /// A register's value as `\n` inserts it.
    pub(crate) fn register_text(&self, name: &str) -> String {
        let format = self
            .register_names
            .get(name)
            .map(|&i| self.registers[i].format.as_str())
            .unwrap_or_default();
        match self.computed(name) {
            Some(value) if format.is_empty() => value,
            Some(value) => formatted(value.parse().unwrap_or(0), format),
            None => formatted(self.number_of(name), format),
        }
    }

    /// The registers that report the formatter's own state.
    fn computed(&self, name: &str) -> Option<String> {
        let env = &self.env;
        let yes = |b: bool| i64::from(b);
        let flow = self.diversions.last();
        let value = match name {
            "%" => self.page_number,
            "nl" => {
                if self.top.started {
                    self.top.position
                } else {
                    -1
                }
            }
            ".$" => self
                .call()
                .and_then(|f| f.args.as_ref())
                .map_or(0, |a| a.len() as i64),
            ".A" => yes(self.settings.device == super::Device::Ascii),
            ".C" | ".O" | ".U" | ".R" | ".P" | ".ne" | ".hla" => {
                return Some(
                    match name {
                        ".R" => "10000",
                        ".hla" => "en",
                        _ => "0",
                    }
                    .into(),
                )
            }
            ".g" | ".x" | ".color" | ".vpt" | ".kern" | ".lg" | ".warn" => 1,
            ".y" => 23,
            ".H" => HORIZONTAL,
            ".V" => VERTICAL,
            ".T" => 1,
            ".c" | "c." => self.line as i64,
            ".F" => return Some(self.file_name()),
            ".z" => return Some(flow.map_or(String::new(), |d| d.name.clone())),
            ".ev" => return Some(self.env_name.clone()),
            ".sty" => return Some(String::new()),
            ".fam" => return Some("T".into()),
            ".tabs" => return Some(env.tabs.to_string()),
            ".trap" => return Some(self.next_trap().map_or(String::new(), |(_, n)| n)),
            ".d" => flow.map_or(self.top.position, |d| d.position),
            ".h" => flow.map_or(self.top.high, |d| d.position),
            ".t" => self.to_trap(),
            ".p" => self.top.length,
            ".o" => self.top.offset,
            ".pn" => self.next_page.unwrap_or(self.page_number + 1),
            ".pe" => yes(self.top.ejecting),
            ".ns" => yes(self.top.no_space),
            ".l" => env.length,
            ".ll" => env.output_length(),
            ".lt" => env.title_length,
            ".i" => env.indent,
            ".in" => env.temporary.unwrap_or(env.indent),
            ".v" => env.spacing,
            ".L" => env.line_spacing,
            ".s" | ".ps" => {
                return Some("10".into());
            }
            ".u" => yes(env.fill),
            ".j" => match (env.adjust, env.alignment) {
                (_, 'l') => 0,
                (on, 'c') => 2 + yes(on),
                (on, 'r') => 4 + yes(on),
                (on, _) => yes(on),
            },
            ".ce" => env.center,
            ".rj" => env.right,
            ".hy" => env.hyphenation,
            ".hlm" => env.hyphen_limit,
            ".hlc" => env.hyphen_run,
            ".f" => env.font.position(),
            ".k" => env.partial.width + env.partial.pending as i64 * env.space,
            ".n" => env.last_width,
            ".w" => env.partial.nodes.last().map_or(0, |n| n.width()),
            ".ss" => env.space / 2,
            ".sss" => env.sentence / 2,
            ".int" => yes(env.partial.interrupted),
            "yr" | "year" | "mo" | "dy" | "dw" | "hours" | "minutes" | "seconds" => {
                self.clock(name)
            }
            "$$" => i64::from(std::process::id()),
            _ => return None,
        };
        Some(value.to_string())
    }

    /// The date and time, in UTC (time(7)).
    fn clock(&self, name: &str) -> i64 {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.as_secs() as i64);
        let (days, second) = (now.div_euclid(86400), now.rem_euclid(86400));
        // Count from 1 March 2000, so that a leap day ends its year.
        let since = days - 11017;
        let era = since.div_euclid(146_097);
        let day = since.rem_euclid(146_097);
        let year = (day - day / 1460 + day / 36524 - day / 146_096) / 365;
        let of_year = day - (365 * year + year / 4 - year / 100);
        let month = (5 * of_year + 2) / 153;
        let year = 2000 + era * 400 + year + i64::from(month >= 10);
        match name {
            "year" => year,
            "yr" => year - 1900,
            "mo" => (month + 2) % 12 + 1,
            "dy" => of_year - (153 * month + 2) / 5 + 1,
            "dw" => (days + 4).rem_euclid(7) + 1,
            "hours" => second / 3600,
            "minutes" => second / 60 % 60,
            _ => second % 60,
        }
    }
}

/// A number in one of the formats of `.af`: `1`, `01`, `i`, `I`, `a`, or `A`.
pub(crate) fn formatted(value: i64, format: &str) -> String {
    let sign = if value < 0 { "-" } else { "" };
    let n = value.unsigned_abs();
    match format.chars().next() {
        Some('i' | 'I') => {
            const ROMAN: [(u64, &str); 13] = [
                (1000, "m"),
                (900, "cm"),
                (500, "d"),
                (400, "cd"),
                (100, "c"),
                (90, "xc"),
                (50, "l"),
                (40, "xl"),
                (10, "x"),
                (9, "ix"),
                (5, "v"),
                (4, "iv"),
                (1, "i"),
            ];
            if n == 0 || n > 39_999 {
                return value.to_string();
            }
            let mut rest = n;
            let mut out = String::new();
            for (size, letters) in ROMAN {
                while rest >= size {
                    out += letters;
                    rest -= size;
                }
            }
            if format.starts_with('I') {
                out = out.to_uppercase();
            }
            sign.to_owned() + &out
        }
        Some(first @ ('a' | 'A')) => {
            if n == 0 {
                return "0".into();
            }
            let mut rest = n;
            let mut out = Vec::new();
            while rest > 0 {
                rest -= 1;
                out.push((first as u8 + (rest % 26) as u8) as char);
                rest /= 26;
            }
            sign.chars().chain(out.into_iter().rev()).collect()
        }
        _ => format!("{sign}{n:0width$}", width = format.len()),
    }
}
