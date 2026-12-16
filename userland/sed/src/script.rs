use crate::Config;
use bu_bytes::{ByteSlice, ByteString, Unit};
use bu_regex::{Options, Regex};
use std::collections::HashMap;

type Result<T> = std::result::Result<T, String>;

pub enum Address {
    Line(usize, usize),
    Last,
    Pattern(Option<usize>),
    Relative(usize),
    Multiple(usize),
}
#[derive(Default)]
pub struct Substitute {
    pub pattern: Option<usize>,
    pub replacement: ByteString,
    pub global: bool,
    pub nth: usize,
    pub print: bool,
    pub evaluate: bool,
    pub after: bool,
    pub write: Option<ByteString>,
}
pub enum Action {
    Simple(char),
    Jump(char, usize),
    Text(char, ByteString),
    Before(ByteString),
    Number(char, Option<usize>),
    Replace(Substitute),
    Map(HashMap<Unit, Unit>),
}
pub struct Instruction {
    pub start: Option<Address>,
    pub end: Option<Address>,
    pub invert: bool,
    pub action: Action,
    pub display: String,
}
#[derive(Default)]
pub struct Program {
    pub code: Vec<Instruction>,
    pub patterns: Vec<Regex>,
}

struct Parser<'a> {
    src: &'a [u8],
    pos: usize,
    config: &'a Config,
    program: Program,
    blocks: Vec<usize>,
    labels: HashMap<ByteString, usize>,
    branches: Vec<(usize, ByteString)>,
    raw_error: Option<Vec<u8>>,
}
impl Parser<'_> {
    fn peek(&self) -> Option<u8> {
        self.src.get(self.pos).copied()
    }
    fn take(&mut self) -> Result<u8> {
        let ch = self.peek().ok_or("missing command")?;
        self.pos += 1;
        Ok(ch)
    }
    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }
    fn space(&mut self) {
        while self.eat(b' ') || self.eat(b'\t') {}
    }
    fn number(&mut self) -> Result<Option<usize>> {
        let start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        if self.pos == start {
            return Ok(None);
        }
        std::str::from_utf8(&self.src[start..self.pos])
            .unwrap()
            .parse()
            .map(Some)
            .map_err(|_| "number too large".into())
    }
    fn word(&mut self) -> ByteString {
        self.space();
        let start = self.pos;
        while !matches!(
            self.peek(),
            None | Some(b' ' | b'\t' | b'\n' | b';' | b'}' | b'#')
        ) {
            self.pos += 1;
        }
        ByteString(self.src[start..self.pos].to_vec())
    }
    fn line(&mut self, text: bool) -> Result<ByteString> {
        self.space();
        if text && self.eat(b'\\') {
            self.eat(b'\n');
        }
        let mut value = ByteString::default();
        while self.peek().is_some() && !self.eat(b'\n') {
            let ch = self.take()?;
            if text && ch == b'\\' {
                if self.peek().is_some() {
                    value.push(self.escape(false, false)?)
                }
            } else {
                value.push(ch)
            }
        }
        Ok(value)
    }
    fn escape(&mut self, regex: bool, replacement: bool) -> Result<u8> {
        let c = self.take()?;
        Ok(match c {
            b'n' => b'\n',
            b'r' => b'\r',
            b't' => b'\t',
            b'a' => b'\x07',
            b'f' => b'\x0c',
            b'v' => b'\x0b',
            b'\n' => b'\n',
            b'c' => self.take()?.to_ascii_uppercase() ^ 64,
            b'x' | b'o' | b'd' => {
                let base = match c {
                    b'x' => 16,
                    b'o' => 8,
                    _ => 10,
                };
                let mut n = 0;
                for _ in 0..if base == 16 { 2 } else { 3 } {
                    let Some(d) = self.peek().and_then(|x| char::from(x).to_digit(base)) else {
                        break;
                    };
                    self.pos += 1;
                    n = n * base + d;
                }
                n as u8
            }
            _ if regex || replacement => {
                self.pos -= 1;
                b'\\'
            }
            _ => c,
        })
    }
    // A leading ] is a member. The ] in [:class:], [.x.] or [=x=]
    // closes only the inner item. Delimiters here are ordinary members.
    fn bracket(&mut self, value: &mut ByteString) -> Result<()> {
        value.push(b'[');
        if self.eat(b'^') {
            value.push(b'^');
        }
        if self.eat(b']') {
            value.push(b']');
        }
        while let Some(c) = self.peek() {
            self.pos += 1;
            if c == b'\\'
                && matches!(
                    self.peek(),
                    Some(b'n' | b'r' | b't' | b'a' | b'f' | b'v' | b'x' | b'o' | b'd')
                )
            {
                value.push(self.escape(true, false)?);
                continue;
            }
            value.push(c);
            if c == b']' {
                return Ok(());
            }
            if c == b'[' {
                if let Some(kind @ (b':' | b'.' | b'=')) = self.peek() {
                    let start = self.pos + 1;
                    let len = self.src[start..]
                        .windows(2)
                        .position(|pair| pair == [kind, b']'])
                        .ok_or("unterminated expression")?;
                    value.extend(&self.src[self.pos..start + len + 2]);
                    self.pos = start + len + 2;
                }
            }
        }
        Err("unterminated expression".into())
    }
    fn field(&mut self, delimiter: u8, regex: bool, replacement: bool) -> Result<ByteString> {
        // A UTF-8 lead byte starts a multibyte delimiter even if the
        // following script bytes do not complete it. FF cannot start one.
        if matches!(delimiter, 0xc2..=0xf4) {
            let locale = ["LC_ALL", "LC_CTYPE", "LANG"]
                .into_iter()
                .filter_map(std::env::var_os)
                .find(|v| !v.is_empty());
            if locale.is_some_and(|v| v != "C" && v != "POSIX") {
                return Err("delimiter character is not a single-byte character".into());
            }
        }
        let mut value = ByteString::default();
        while let Some(c) = self.peek() {
            self.pos += 1;
            if c == delimiter {
                return Ok(value);
            }
            if c == b'\n' {
                break;
            }
            if c == b'\\' {
                if self.eat(delimiter) {
                    if replacement && delimiter == b'&' {
                        value.push(b'\\')
                    }
                    value.push(delimiter);
                } else {
                    let before = self.pos;
                    let escaped = self.escape(regex, replacement)?;
                    if replacement && self.pos != before && matches!(escaped, b'&' | b'\\') {
                        value.push(b'\\');
                    }
                    value.push(escaped);
                    if self.pos == before {
                        value.push(self.take()?)
                    }
                }
            } else if regex && c == b'[' {
                self.bracket(&mut value)?;
            } else {
                value.push(c);
            }
        }
        Err("unterminated expression".into())
    }
    fn pattern(&mut self, source: ByteString, icase: bool, newline: bool) -> Result<Option<usize>> {
        if source.is_empty() {
            if icase || newline {
                return Err("cannot specify modifiers on empty regexp".into());
            }
            return Ok(None);
        }
        if self.config.extended && matches!(source.first(), Some(b'*' | b'+' | b'?')) {
            return Err("Invalid preceding regular expression".into());
        }
        let regex = Regex::new_bytes(
            &source,
            Options {
                extended: self.config.extended,
                icase,
                newline,
                sed: true,
                word_edges: bu_regex::WordEdges::Sed,
                latin1_icase: false,
            },
        )
        .map_err(|e| e.to_string())?;
        let index = self.program.patterns.len();
        self.program.patterns.push(regex);
        Ok(Some(index))
    }
    fn address(&mut self, second: bool) -> Result<Option<Address>> {
        self.space();
        if let Some(line) = self.number()? {
            let step = if !self.config.posix && self.eat(b'~') {
                self.number()?.unwrap_or(0)
            } else {
                0
            };
            return Ok(Some(Address::Line(line, step)));
        }
        if self.eat(b'$') {
            return Ok(Some(Address::Last));
        }
        if second && !self.config.posix && matches!(self.peek(), Some(b'+' | b'~')) {
            let kind = self.take()?;
            let n = self.number()?.ok_or("expected number")?;
            return Ok(Some(if kind == b'+' {
                Address::Relative(n)
            } else {
                Address::Multiple(n)
            }));
        }
        let delim = if self.eat(b'/') {
            b'/'
        } else if self.eat(b'\\') {
            self.take()?
        } else {
            return Ok(None);
        };
        let source = self.field(delim, true, false)?;
        let (mut i, mut m) = (false, false);
        while !self.config.posix {
            self.space();
            if self.eat(b'I') {
                i = true
            } else if self.eat(b'M') {
                m = true
            } else {
                break;
            }
        }
        Ok(Some(Address::Pattern(self.pattern(source, i, m)?)))
    }
    fn external(&self) -> Result<()> {
        if self.config.sandbox {
            Err("e/r/w commands disabled in sandbox mode".into())
        } else {
            Ok(())
        }
    }
    fn filename(&mut self) -> Result<ByteString> {
        self.external()?;
        let name = self.line(false)?;
        if name.is_empty() {
            return Err("missing filename in r/R/w/W commands".into());
        }
        Ok(name)
    }
    fn substitute(&mut self) -> Result<Action> {
        let delim = self.take()?;
        let source = self.field(delim, true, false)?;
        let replacement = self.field(delim, false, true)?;
        let mut sub = Substitute {
            replacement,
            ..Default::default()
        };
        let (mut i, mut m) = (false, false);
        loop {
            self.space();
            if matches!(self.peek(), None | Some(b';' | b'}' | b'\n' | b'#')) {
                break;
            }
            if let Some(n) = self.number()? {
                if n == 0 || sub.nth != 0 {
                    return Err("invalid number option to 's' command".into());
                }
                sub.nth = n;
                continue;
            }
            match self.take()? {
                b'g' if !sub.global => sub.global = true,
                b'p' if sub.evaluate => sub.after = true,
                b'p' if !sub.print => sub.print = true,
                b'i' | b'I' if !self.config.posix => i = true,
                b'm' | b'M' if !self.config.posix => m = true,
                b'w' => {
                    sub.write = Some(self.filename()?);
                    break;
                }
                b'e' if !self.config.posix => {
                    self.external()?;
                    sub.evaluate = true
                }
                _ => return Err("unknown option to `s'".into()),
            }
        }
        sub.pattern = self.pattern(source, i, m)?;
        if let Some(id) = sub.pattern {
            let mut bytes = sub.replacement.iter().copied();
            while let Some(c) = bytes.next() {
                if c == b'\\'
                    && bytes
                        .next()
                        .and_then(|d| char::from(d).to_digit(10))
                        .is_some_and(|n| n as usize > self.program.patterns[id].group_count())
                {
                    return Err("invalid reference on substitution RHS".into());
                }
            }
        }
        Ok(Action::Replace(sub))
    }
    fn instruction(&mut self) -> Result<()> {
        let begin = self.pos;
        let mut start = self.address(false)?;
        self.space();
        let end = if start.is_some() && self.eat(b',') {
            Some(self.address(true)?.ok_or("unexpected `, '")?)
        } else {
            None
        };
        let before_first = !self.config.posix
            && end.is_none()
            && self.peek() == Some(b'r')
            && matches!(start, Some(Address::Line(0, 0)));
        if before_first {
            start = Some(Address::Line(1, 0));
        }
        if matches!(start, Some(Address::Line(0, 0)))
            && (self.config.posix || !matches!(end, Some(Address::Pattern(_))))
        {
            return Err("invalid usage of line address 0".into());
        }
        self.space();
        let invert = self.eat(b'!');
        self.space();
        let command_start = self.pos;
        let byte = self.take()?;
        if !byte.is_ascii() {
            self.raw_error = Some([b"unknown command: \x60".as_slice(), &[byte], b"'"].concat());
            return Err("unknown command".into());
        }
        let c = byte as char;
        let depth = self.blocks.len().saturating_sub(usize::from(c == '}'));
        let index = self.program.code.len();
        let unknown = format!("unknown command: `{c}'");
        if self.config.posix && "eFQRTWvz".contains(c) {
            return Err(unknown);
        }
        if end.is_some() && "qQ".contains(c) {
            return Err("command only uses one address".into());
        }
        if c == ':' && start.is_some() {
            return Err(": doesn't want any addresses".into());
        }
        let action = match c {
            'r' if before_first => Action::Before(self.filename()?),
            '{' => {
                self.blocks.push(index);
                Action::Jump(c, 0)
            }
            '}' => {
                let open = self.blocks.pop().ok_or("unexpected `}'")?;
                self.program.code[open].action = Action::Jump('{', index + 1);
                Action::Simple(c)
            }
            ':' => {
                let name = self.word();
                if name.is_empty() {
                    return Err("missing label".into());
                }
                self.labels.entry(name).or_insert(index);
                Action::Simple(c)
            }
            't' | 'T' | 'b' => {
                let name = self.word();
                self.branches.push((index, name));
                Action::Jump(c, 0)
            }
            'v' => {
                let version = self.word();
                if !version.is_empty()
                    && std::str::from_utf8(&version)
                        .map_err(|_| "invalid version")?
                        .split('.')
                        .map(|s| s.parse::<u32>().unwrap_or(u32::MAX))
                        .cmp([4, 9, 0])
                        .is_gt()
                {
                    return Err("expected newer version of sed".into());
                }
                Action::Simple(c)
            }
            's' => self.substitute()?,
            'y' => {
                let delim = self.take()?;
                let from = self.field(delim, false, false)?;
                let to = self.field(delim, false, false)?;
                if from.units().count() != to.units().count() {
                    return Err("strings for `y' command are different lengths".into());
                }
                Action::Map(from.units().zip(to.units()).collect())
            }
            'a' | 'i' | 'c' | 'e' => {
                if c == 'e' {
                    self.external()?
                }
                self.space();
                if c != 'e' && matches!(self.peek(), None | Some(b'\n')) {
                    return Err("expected \\ after \x60a', \x60c' or \x60i'".into());
                }
                if c == 'a' && self.src[self.pos..] == [b'\\'] {
                    self.pos += 1;
                    Action::Simple('a')
                } else {
                    Action::Text(c, self.line(true)?)
                }
            }
            'r' | 'R' | 'w' | 'W' => Action::Text(c, self.filename()?),
            'l' | 'q' | 'Q' => {
                self.space();
                Action::Number(
                    c,
                    if self.config.posix {
                        None
                    } else {
                        self.number()?
                    },
                )
            }
            _ if "dDnNpPhHgGx=Fz".contains(c) => Action::Simple(c),
            _ => return Err(unknown),
        };
        let mut display = String::new();
        if self.config.debug {
            display.push_str(&"  ".repeat(depth));
            if command_start > begin {
                let prefix = self.src[begin..command_start].diagnostic().to_string();
                display.push_str(prefix.trim_end());
                display.push(' ');
            }
            let body = self.src[command_start..self.pos].diagnostic().to_string();
            display.push_str(body.trim_end());
        }
        let ended = self.src[self.pos - 1] == b'\n';
        self.space();
        if !ended && c != '{' && !matches!(self.peek(), None | Some(b'\n' | b';' | b'}' | b'#')) {
            return Err("extra characters after command".into());
        }
        self.program.code.push(Instruction {
            start,
            end,
            invert,
            action,
            display,
        });
        Ok(())
    }
    fn parse(&mut self) -> Result<()> {
        while let Some(c) = self.peek() {
            match c {
                b'#' => {
                    self.line(false)?;
                }
                b' ' | b'\t' | b'\n' | b';' => self.pos += 1,
                _ => self.instruction()?,
            }
        }
        if !self.blocks.is_empty() {
            return Err("unmatched `{'".into());
        }
        for (index, name) in &self.branches {
            let target = if name.is_empty() {
                self.program.code.len()
            } else {
                *self.labels.get(name).ok_or_else(|| {
                    self.raw_error = Some(
                        [
                            b"can't find label for jump to \x60".as_slice(),
                            name.as_slice(),
                            b"'",
                        ]
                        .concat(),
                    );
                    "missing jump target".to_owned()
                })?
            };
            if let Action::Jump(_, dest) = &mut self.program.code[*index].action {
                *dest = target
            }
        }
        Ok(())
    }
}
pub fn compile(
    script: &[u8],
    config: &Config,
    sources: &[(usize, Option<ByteString>)],
) -> std::result::Result<Program, (u8, Vec<u8>)> {
    let mut parser = Parser {
        src: script,
        pos: 0,
        config,
        program: Program::default(),
        blocks: vec![],
        labels: HashMap::new(),
        branches: vec![],
        raw_error: None,
    };
    if let Err(reason) = parser.parse() {
        let detail = parser.raw_error.unwrap_or_else(|| reason.into_bytes());
        if detail.starts_with(b"can't find label") {
            return Err((4, detail));
        }
        let mut start = 0;
        let mut expression = 0;
        for (len, path) in sources {
            if path.is_none() {
                expression += 1;
            }
            if parser.pos <= start + len {
                let prefix = if let Some(path) = path {
                    let line = 1 + script[start..parser.pos]
                        .iter()
                        .filter(|&&b| b == b'\n')
                        .count();
                    [
                        b"file ".as_slice(),
                        path.as_slice(),
                        format!(" line {line}: ").as_bytes(),
                    ]
                    .concat()
                } else {
                    format!("-e expression #{expression}, char {}: ", parser.pos - start)
                        .into_bytes()
                };
                return Err((1, [prefix, detail].concat()));
            }
            start += len + 1;
        }
        return Err((1, detail));
    }
    Ok(parser.program)
}
