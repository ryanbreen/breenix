//! A recursive-descent parser for the shell grammar. Words are read in
//! context, so a command substitution is parsed where it stands.
use crate::{
    ast::*,
    input::{Host, Input},
};
use std::{cell::OnceCell, rc::Rc};

#[derive(Debug)]
pub struct SyntaxError {
    pub line: usize,
    pub message: Bytes,
    /// The text of the offending line.
    pub source: Option<Bytes>,
}

type Parsed<T> = Result<T, SyntaxError>;

const KEYWORDS: [&str; 16] = [
    "!", "{", "}", "case", "do", "done", "elif", "else", "esac", "fi", "for", "if", "in", "then",
    "until", "while",
];

pub fn is_keyword(name: &[u8]) -> bool {
    KEYWORDS.iter().any(|k| k.as_bytes() == name)
}

pub fn is_name(name: &[u8]) -> bool {
    name.first()
        .is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && name.iter().all(|&b| name_byte(b))
}

fn name_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

/// A byte that ends a word when it is not quoted.
fn ends_word(b: u8) -> bool {
    b" \t\n;&|<>()".contains(&b)
}

fn is_special(b: u8) -> bool {
    b"@*#?-$!".contains(&b)
}

/// How text is read up to its end.
#[derive(Clone, Copy, PartialEq)]
enum Mode {
    /// An ordinary word, up to a blank or operator.
    Word,
    /// A word in `${x-...}`, up to the brace.
    Brace,
    /// The same inside double quotes or a here-document.
    QuotedBrace,
    Double,
    Here,
    /// Up to the two closing parentheses.
    Arith,
}

struct Pending {
    delimiter: Bytes,
    quoted: bool,
    strip: bool,
    line: usize,
    body: Rc<OnceCell<Word>>,
}

pub struct Parser<'a> {
    input: &'a mut Input,
    host: &'a mut dyn Host,
    pending: Vec<Pending>,
}

fn push(parts: &mut Vec<Part>, byte: u8) {
    if let Some(Part::Lit(text)) = parts.last_mut() {
        text.push(byte);
    } else {
        parts.push(Part::Lit(vec![byte]));
    }
}

impl<'a> Parser<'a> {
    pub fn new(input: &'a mut Input, host: &'a mut dyn Host) -> Self {
        Self {
            input,
            host,
            pending: Vec::new(),
        }
    }

    fn at(&mut self, n: usize) -> Option<u8> {
        self.input.at(self.host, n)
    }
    fn raw(&mut self, n: usize) -> Option<u8> {
        self.input.raw(self.host, n)
    }
    fn skip(&mut self, n: usize) {
        self.input.advance(n);
    }

    fn fail<T>(&self, message: impl Into<Bytes>) -> Parsed<T> {
        Err(SyntaxError {
            line: self.input.line,
            message: message.into(),
            source: None,
        })
    }

    fn unclosed<T>(&self, line: usize, close: char) -> Parsed<T> {
        Err(SyntaxError {
            line,
            message: format!("unexpected EOF while looking for matching `{close}'").into(),
            source: None,
        })
    }

    /// Report the token at the current position.
    fn unexpected<T>(&mut self) -> Parsed<T> {
        self.skip_blank();
        let line = self.input.line;
        let start = self.input.pos;
        let Some(first) = self.at(0) else {
            return Err(SyntaxError {
                line,
                message: b"syntax error: unexpected end of file".to_vec(),
                source: None,
            });
        };
        let mut message = b"syntax error near unexpected token `".to_vec();
        if first == b'\n' {
            message.extend(b"newline");
        } else if ends_word(first) {
            let len = self.operator().map_or(1, str::len);
            self.skip(len);
            message.extend(self.input.slice(start));
        } else {
            self.word(Mode::Word)?;
            message.extend(self.input.slice(start));
        }
        message.push(b'\'');
        Err(SyntaxError {
            line,
            message,
            source: Some(self.input.line_around(start).to_vec()),
        })
    }

    fn nest(&self) -> Parsed<()> {
        if self.host.deep() {
            return self.fail("syntax error: commands are nested too deeply");
        }
        Ok(())
    }

    /// Skip blanks and a comment.
    fn skip_blank(&mut self) {
        while let Some(b' ' | b'\t') = self.at(0) {
            self.skip(1);
        }
        if self.at(0) == Some(b'#') {
            while self.raw(0).is_some_and(|b| b != b'\n') {
                self.skip(1);
            }
        }
    }

    /// The operator at the current position, the longest one first.
    fn operator(&mut self) -> Option<&'static str> {
        const OPERATORS: [&str; 18] = [
            "<<-", "&&", "||", ";;", ";&", "<<", ">>", "<&", ">&", "<>", ">|", "&", "|", ";", "<",
            ">", "(", ")",
        ];
        let first = self.at(0)?;
        if !ends_word(first) {
            return None;
        }
        OPERATORS.into_iter().find(|op| {
            op.bytes()
                .enumerate()
                // A byte is examined only after the one before it matched.
                .all(|(i, b)| self.at(i) == Some(b))
        })
    }

    fn take(&mut self, operator: &str) -> bool {
        self.skip_blank();
        let found = self.operator() == Some(operator);
        if found {
            self.skip(operator.len());
        }
        found
    }

    /// The reserved word at the current position.
    fn keyword(&mut self) -> Option<&'static str> {
        self.skip_blank();
        KEYWORDS.into_iter().find(|word| {
            word.bytes().enumerate().all(|(i, b)| self.at(i) == Some(b))
                && self.at(word.len()).is_none_or(ends_word)
        })
    }

    fn expect(&mut self, word: &str) -> Parsed<()> {
        if self.keyword() != Some(word) {
            return self.unexpected();
        }
        self.skip(word.len());
        Ok(())
    }

    fn newline(&mut self) -> Parsed<bool> {
        self.skip_blank();
        if self.at(0) != Some(b'\n') {
            return Ok(false);
        }
        self.skip(1);
        self.here_documents()?;
        Ok(true)
    }

    fn newlines(&mut self) -> Parsed<()> {
        while self.newline()? {}
        Ok(())
    }

    /// The commands up to a newline, if the input has not ended.
    pub fn complete_command(&mut self) -> Parsed<Option<List>> {
        self.input.start_command();
        self.skip_blank();
        if self.at(0).is_none() {
            return Ok(None);
        }
        let mut list = List::default();
        while !self.newline()? {
            if self.at(0).is_none() {
                self.here_documents()?;
                break;
            }
            let separated = self.item(&mut list)?;
            if !separated && !matches!(self.at(0), None | Some(b'\n')) {
                return self.unexpected();
            }
        }
        Ok(Some(list))
    }

    /// Parse an and-or list and its separator, which need not be there.
    fn item(&mut self, list: &mut List) -> Parsed<bool> {
        self.skip_blank();
        let start = self.input.pos;
        let and_or = self.and_or()?;
        let text = if and_or.rest.is_empty() {
            and_or.first.text.clone()
        } else {
            first_line(self.input.slice(start))
        };
        self.skip_blank();
        let operator = self.operator();
        let separated = matches!(operator, Some(";" | "&"));
        if separated {
            self.skip(1);
        }
        list.0.push(Item {
            and_or,
            background: operator == Some("&"),
            text,
        });
        Ok(separated)
    }

    /// Commands up to a closing token, which stays.
    fn commands(&mut self) -> Parsed<List> {
        self.nest()?;
        let mut list = List::default();
        loop {
            self.newlines()?;
            let closes = matches!(self.operator(), Some(")" | ";;" | ";&"))
                || matches!(
                    self.keyword(),
                    Some("}" | "do" | "done" | "elif" | "else" | "esac" | "fi" | "then")
                );
            if closes || self.at(0).is_none() {
                return Ok(list);
            }
            if !self.item(&mut list)? && !self.newline()? {
                return Ok(list);
            }
        }
    }

    /// Commands where the grammar requires at least one.
    fn some_commands(&mut self) -> Parsed<List> {
        let list = self.commands()?;
        if list.0.is_empty() {
            return self.unexpected();
        }
        Ok(list)
    }

    fn and_or(&mut self) -> Parsed<AndOr> {
        let first = self.pipeline()?;
        let mut rest = Vec::new();
        loop {
            self.skip_blank();
            let and = match self.operator() {
                Some("&&") => true,
                Some("||") => false,
                _ => return Ok(AndOr { first, rest }),
            };
            self.skip(2);
            self.newlines()?;
            rest.push((and, self.pipeline()?));
        }
    }

    fn pipeline(&mut self) -> Parsed<Pipeline> {
        self.skip_blank();
        let start = self.input.pos;
        self.aliases();
        let mut bang = false;
        while self.keyword() == Some("!") {
            self.skip(1);
            bang = !bang;
        }
        let mut commands = vec![self.command()?];
        while self.take("|") {
            self.newlines()?;
            commands.push(self.command()?);
        }
        Ok(Pipeline {
            bang,
            commands,
            text: first_line(self.input.slice(start)),
        })
    }

    /// Replace aliases at a command name, and report whether there were any.
    fn aliases(&mut self) -> bool {
        let mut any = false;
        loop {
            self.skip_blank();
            if self.keyword().is_some() {
                return any;
            }
            let mut len = 0;
            while let Some(b) = self.at(len) {
                if ends_word(b) {
                    break;
                }
                if b"'\"\\$`=/".contains(&b) {
                    return any;
                }
                len += 1;
            }
            if len == 0 || !self.input.expand_alias(self.host, len) {
                return any;
            }
            any = true;
        }
    }

    fn command(&mut self) -> Parsed<Command> {
        self.nest()?;
        let aliased = self.aliases();
        let line = self.input.line;
        let kind = if let Some(word) = self.keyword() {
            match word {
                "{" => {
                    self.skip(1);
                    let body = self.some_commands()?;
                    self.expect("}")?;
                    Kind::Brace(body)
                }
                "for" => self.for_loop()?,
                "case" => self.case()?,
                "if" => self.conditional()?,
                "while" | "until" => {
                    self.skip(word.len());
                    let condition = self.some_commands()?;
                    let body = self.do_group()?;
                    Kind::Loop {
                        until: word == "until",
                        condition,
                        body,
                    }
                }
                _ => return self.unexpected(),
            }
        } else if self.take("(") {
            let body = self.some_commands()?;
            if !self.take(")") {
                return self.unexpected();
            }
            Kind::Subshell(body)
        } else {
            return self.simple(line, aliased);
        };
        let mut redirects = Vec::new();
        while let Some(redirect) = self.redirect()? {
            redirects.push(redirect);
        }
        Ok(Command {
            line,
            kind,
            redirects,
        })
    }

    fn do_group(&mut self) -> Parsed<List> {
        self.expect("do")?;
        let body = self.some_commands()?;
        self.expect("done")?;
        Ok(body)
    }

    fn conditional(&mut self) -> Parsed<Kind> {
        let mut arms = Vec::new();
        let mut otherwise = None;
        self.skip(2);
        loop {
            let condition = self.some_commands()?;
            self.expect("then")?;
            arms.push((condition, self.some_commands()?));
            if self.keyword() != Some("elif") {
                break;
            }
            self.skip(4);
        }
        if self.keyword() == Some("else") {
            self.skip(4);
            otherwise = Some(self.some_commands()?);
        }
        self.expect("fi")?;
        Ok(Kind::If { arms, otherwise })
    }

    fn for_loop(&mut self) -> Parsed<Kind> {
        self.skip(3);
        self.skip_blank();
        let start = self.input.pos;
        if self.word(Mode::Word)?.is_empty() {
            return self.unexpected();
        }
        let name = self.input.slice(start).to_vec();
        let mut words = None;
        if !self.take(";") {
            self.newlines()?;
            if self.keyword() == Some("in") {
                self.skip(2);
                let mut list = Vec::new();
                while let Some(word) = self.operand()? {
                    list.push(word);
                }
                words = Some(list);
                if !self.take(";") && !self.newline()? {
                    return self.unexpected();
                }
            }
        }
        self.newlines()?;
        let body = self.do_group()?;
        Ok(Kind::For { name, words, body })
    }

    fn case(&mut self) -> Parsed<Kind> {
        self.skip(4);
        let Some(word) = self.operand()? else {
            return self.unexpected();
        };
        self.newlines()?;
        self.expect("in")?;
        let mut arms = Vec::new();
        loop {
            self.newlines()?;
            if self.keyword() == Some("esac") {
                break;
            }
            self.take("(");
            let mut patterns = Vec::new();
            loop {
                let Some(pattern) = self.operand()? else {
                    return self.unexpected();
                };
                patterns.push(pattern);
                if !self.take("|") {
                    break;
                }
            }
            if !self.take(")") {
                return self.unexpected();
            }
            let body = self.commands()?;
            let fall_through = self.take(";&");
            let ended = fall_through || self.take(";;");
            arms.push(Arm {
                patterns,
                body,
                fall_through,
            });
            if !ended {
                break;
            }
        }
        self.expect("esac")?;
        Ok(Kind::Case { word, arms })
    }

    fn simple(&mut self, line: usize, aliased: bool) -> Parsed<Command> {
        let mut simple = Simple::default();
        let mut redirects = Vec::new();
        // Whether the command is still `export`, `readonly`, or `command`.
        let mut declares = false;
        loop {
            self.skip_blank();
            if let Some(redirect) = self.redirect()? {
                redirects.push(redirect);
                continue;
            }
            if self.input.after_alias()
                || simple.words.is_empty()
                    && !(simple.assignments.is_empty() && redirects.is_empty())
            {
                self.aliases();
            }
            let start = self.input.pos;
            let mut parts = self.word(Mode::Word)?;
            if parts.is_empty() {
                break;
            }
            if simple.words.is_empty() {
                if let Some((name, value)) = split_assignment(&mut parts) {
                    simple.assignments.push(Assignment { name, value });
                    continue;
                }
                if simple.assignments.is_empty() && redirects.is_empty() && self.take("(") {
                    let name = self.input.slice(start);
                    let end = name.iter().take_while(|&&b| !ends_word(b)).count();
                    let name = name[..end].to_vec();
                    return self.function(line, name);
                }
            }
            let plain = match &parts[..] {
                [Part::Lit(text)] => &text[..],
                _ => b"",
            };
            let assignment = declares && {
                let end = match &parts[0] {
                    Part::Lit(text) => text.iter().position(|&b| b == b'='),
                    _ => None,
                };
                let name = end.and_then(|end| self.input.slice(start).get(..end));
                name.is_some_and(is_name)
            };
            declares = match plain {
                b"export" | b"readonly" => declares || simple.words.is_empty(),
                b"command" => simple.words.is_empty(),
                _ => declares && is_declaration(&simple.words),
            };
            mark_tildes(&mut parts, assignment);
            simple.words.push(Argument {
                word: Word(parts),
                assignment,
            });
        }
        if simple.words.is_empty()
            && simple.assignments.is_empty()
            && redirects.is_empty()
            && !aliased
        {
            return self.unexpected();
        }
        Ok(Command {
            line,
            kind: Kind::Simple(simple),
            redirects,
        })
    }

    fn function(&mut self, line: usize, name: Bytes) -> Parsed<Command> {
        if !self.take(")") {
            return self.unexpected();
        }
        if name.iter().any(|b| b"'\"\\$`".contains(b)) {
            let mut message = b"`".to_vec();
            message.extend(name);
            message.extend(b"': not a valid identifier");
            return self.fail(message);
        }
        self.newlines()?;
        self.aliases();
        let compound = matches!(
            self.keyword(),
            Some("{" | "case" | "for" | "if" | "until" | "while")
        );
        if !compound && self.operator() != Some("(") {
            return self.unexpected();
        }
        let body = self.command()?;
        Ok(Command {
            line,
            kind: Kind::Function {
                name,
                body: Rc::new(body),
            },
            redirects: Vec::new(),
        })
    }

    /// A word that is not a command name or assignment.
    fn operand(&mut self) -> Parsed<Option<Word>> {
        self.skip_blank();
        let mut parts = self.word(Mode::Word)?;
        mark_tildes(&mut parts, false);
        Ok((!parts.is_empty()).then_some(Word(parts)))
    }

    fn redirect(&mut self) -> Parsed<Option<Redirect>> {
        self.skip_blank();
        let mut digits = 0;
        while self.at(digits).is_some_and(|b| b.is_ascii_digit()) {
            digits += 1;
        }
        if !matches!(self.at(digits), Some(b'<' | b'>')) {
            return Ok(None);
        }
        let start = self.input.pos;
        self.skip(digits);
        // Too large a number is a closed descriptor.
        let fd = (digits > 0).then(|| {
            std::str::from_utf8(self.input.slice(start))
                .ok()
                .and_then(|s| s.parse().ok())
                .unwrap_or(i32::MAX)
        });
        let Some(operator) = self.operator() else {
            return Ok(None);
        };
        self.skip(operator.len());
        self.skip_blank();
        if operator.starts_with("<<") {
            let line = self.input.line;
            let Some((delimiter, quoted)) = self.delimiter()? else {
                return self.unexpected();
            };
            let body = Rc::new(OnceCell::new());
            self.pending.push(Pending {
                delimiter,
                quoted,
                strip: operator == "<<-",
                line,
                body: body.clone(),
            });
            let target = Target::Here(body);
            return Ok(Some(Redirect { fd, target }));
        }
        let Some(word) = self.operand()? else {
            return self.unexpected();
        };
        let target = match operator {
            "<" => Target::Read(word),
            ">" | ">|" => Target::Write {
                word,
                clobber: operator == ">|",
            },
            ">>" => Target::Append(word),
            "<>" => Target::ReadWrite(word),
            _ => Target::Duplicate {
                word,
                output: operator == ">&",
            },
        };
        Ok(Some(Redirect { fd, target }))
    }

    /// A here-document's delimiter, where only quotes are special.
    fn delimiter(&mut self) -> Parsed<Option<(Bytes, bool)>> {
        let mut text = Vec::new();
        let mut quoted = false;
        let start = self.input.pos;
        while let Some(b) = self.at(0).filter(|&b| !ends_word(b)) {
            self.skip(1);
            match b {
                b'\'' | b'"' => {
                    quoted = true;
                    let line = self.input.line;
                    loop {
                        let Some(c) = self.raw(0) else {
                            return self.unclosed(line, b.into());
                        };
                        self.skip(1);
                        if c == b {
                            break;
                        }
                        // Inside double quotes a backslash still escapes these.
                        match self.raw(0).filter(|_| c == b'\\' && b == b'"') {
                            Some(b'\n') => self.skip(1),
                            Some(next) if b"$`\"\\".contains(&next) => {
                                self.skip(1);
                                text.push(next);
                            }
                            _ => text.push(c),
                        }
                    }
                }
                b'$' if self.at(0) == Some(b'\'') => {
                    quoted = true;
                    self.skip(1);
                    text.extend(self.ansi_quoted()?);
                }
                b'\\' => {
                    quoted = true;
                    if let Some(c) = self.raw(0) {
                        self.skip(1);
                        text.push(c);
                    }
                }
                _ => text.push(b),
            }
        }
        Ok((self.input.pos > start).then_some((text, quoted)))
    }

    /// Read the bodies that start after this newline.
    fn here_documents(&mut self) -> Parsed<()> {
        for pending in std::mem::take(&mut self.pending) {
            let first = self.input.line;
            let mut text = Vec::new();
            let mut continued = false;
            // A line that continues with a backslash, joined, and its start.
            let (mut joined, mut start) = (Vec::new(), 0);
            loop {
                let Some(line) = self.input.take_line(self.host) else {
                    let mut message = format!(
                        "warning: here-document at line {} delimited by end-of-file (wanted `",
                        pending.line
                    )
                    .into_bytes();
                    message.extend(&pending.delimiter);
                    message.extend(b"')");
                    let last = self.input.line.saturating_sub(1);
                    self.host.warn(last.max(pending.line), &message);
                    break;
                };
                let mut line = &line[..];
                if pending.strip && !continued {
                    let tabs = line.iter().take_while(|&&b| b == b'\t').count();
                    line = &line[tabs..];
                }
                let body = line.strip_suffix(b"\n").unwrap_or(line);
                if !continued {
                    joined.clear();
                    start = text.len();
                }
                let slashes = body.iter().rev().take_while(|&&b| b == b'\\').count();
                continued = !pending.quoted && slashes % 2 == 1;
                joined.extend_from_slice(&body[..body.len() - usize::from(continued)]);
                if !continued && joined == pending.delimiter {
                    text.truncate(start);
                    break;
                }
                text.extend_from_slice(line);
                if !line.ends_with(b"\n") {
                    text.push(b'\n');
                }
            }
            let part = if pending.quoted {
                Part::Quoted(text)
            } else {
                let mut input = Input::inner(text, first);
                let word = Parser::new(&mut input, self.host).here_text()?;
                let _ = pending.body.set(word);
                continue;
            };
            // Each body is read once, at the newline after its redirection.
            let _ = pending.body.set(Word(vec![part]));
        }
        Ok(())
    }

    /// The remaining text, as in a here-document.
    pub fn here_text(&mut self) -> Parsed<Word> {
        Ok(Word(vec![Part::Double(self.word(Mode::Here)?)]))
    }

    /// Read input that is a single word.
    pub fn whole_word(&mut self) -> Option<Word> {
        let mut parts = self.word(Mode::Word).ok()?;
        mark_tildes(&mut parts, false);
        self.at(0).is_none().then_some(Word(parts))
    }

    /// Read text to the end its mode gives, which stays for `Word` and is
    /// consumed for the others.
    fn word(&mut self, mode: Mode) -> Parsed<Vec<Part>> {
        let opened = self.input.line;
        let quoted = !matches!(mode, Mode::Word | Mode::Brace);
        let mut parts = Vec::new();
        let mut depth = 0;
        loop {
            let Some(b) = self.at(0) else {
                return match mode {
                    Mode::Word | Mode::Here => Ok(parts),
                    Mode::Double => self.unclosed(opened, '"'),
                    Mode::Arith => self.unclosed(opened, ')'),
                    _ => self.unclosed(opened, '}'),
                };
            };
            match (b, mode) {
                (_, Mode::Word) if ends_word(b) => return Ok(parts),
                (b'}', Mode::Brace | Mode::QuotedBrace) | (b'"', Mode::Double) => {
                    self.skip(1);
                    return Ok(parts);
                }
                (b'(', Mode::Arith) => {
                    depth += 1;
                    self.skip(1);
                    push(&mut parts, b);
                }
                (b')', Mode::Arith) => {
                    self.skip(1);
                    if depth == 0 {
                        // The caller found the second one, which a line
                        // continuation can precede.
                        self.at(0);
                        self.skip(1);
                        return Ok(parts);
                    }
                    depth -= 1;
                    push(&mut parts, b);
                }
                // Quotes around a number in an expression have no effect.
                (b'"', Mode::Arith) => self.skip(1),
                (b'"', Mode::Word | Mode::Brace | Mode::QuotedBrace) => {
                    self.skip(1);
                    let inner = self.word(Mode::Double)?;
                    parts.push(Part::Double(inner));
                }
                (b'\'', _) if !quoted => {
                    self.skip(1);
                    let line = self.input.line;
                    let start = self.input.pos;
                    while self.raw(0) != Some(b'\'') {
                        if self.raw(0).is_none() {
                            return self.unclosed(line, '\'');
                        }
                        self.skip(1);
                    }
                    parts.push(Part::Quoted(self.input.slice(start).to_vec()));
                    self.skip(1);
                }
                (b'\\', _) => {
                    let next = self.raw(1);
                    let escapes = match next {
                        None => false,
                        Some(b'$' | b'`' | b'\\') => true,
                        Some(b'"') => matches!(mode, Mode::Double | Mode::QuotedBrace) || !quoted,
                        Some(b'}') => mode == Mode::QuotedBrace || !quoted,
                        Some(_) => !quoted,
                    };
                    self.skip(1);
                    match next {
                        Some(c) if escapes => {
                            self.skip(1);
                            parts.push(Part::Quoted(vec![c]));
                        }
                        _ => push(&mut parts, b),
                    }
                }
                (b'$', _) => self.dollar(mode, &mut parts)?,
                (b'`', _) => {
                    let part = self.backquote(quoted && mode != Mode::Here)?;
                    parts.push(part);
                }
                _ => {
                    self.skip(1);
                    push(&mut parts, b);
                }
            }
        }
    }

    fn dollar(&mut self, mode: Mode, parts: &mut Vec<Part>) -> Parsed<()> {
        let quoted = !matches!(mode, Mode::Word | Mode::Brace);
        let simple = |name| {
            Part::Param(Box::new(Param {
                name,
                op: Op::Value,
            }))
        };
        let part = match self.at(1) {
            Some(b'{') => {
                self.skip(2);
                self.braced(mode)?
            }
            Some(b'(') if self.at(2) == Some(b'(') && self.closes_arithmetic() => {
                self.nest()?;
                self.skip(3);
                Part::Arith(self.word(Mode::Arith)?)
            }
            Some(b'(') => {
                self.skip(2);
                // A here-document inside belongs to the inner commands.
                let outer = std::mem::take(&mut self.pending);
                let list = self.commands()?;
                if self.at(0).is_none() {
                    return self.unclosed(self.input.line, ')');
                }
                if !self.take(")") {
                    return self.unexpected();
                }
                self.pending = outer;
                Part::Command(Rc::new(list))
            }
            Some(b'\'') if !quoted => {
                self.skip(2);
                Part::Quoted(self.ansi_quoted()?)
            }
            Some(b) if b.is_ascii_digit() => {
                self.skip(2);
                simple(Name::Positional((b - b'0').into()))
            }
            Some(b) if is_special(b) => {
                self.skip(2);
                simple(Name::Special(b))
            }
            Some(b) if name_byte(b) => {
                self.skip(1);
                simple(Name::Var(self.name()))
            }
            _ => {
                self.skip(1);
                push(parts, b'$');
                return Ok(());
            }
        };
        parts.push(part);
        Ok(())
    }

    fn name(&mut self) -> Bytes {
        let start = self.input.pos;
        while self.at(0).is_some_and(name_byte) {
            self.skip(1);
        }
        self.input.slice(start).to_vec()
    }

    /// Look ahead from `$((` for `))` at the outer level. Without it, the text
    /// is a command substitution that starts with a subshell.
    fn closes_arithmetic(&mut self) -> bool {
        let mut depth = 0;
        let mut i = 3;
        let mut quote = None;
        while let Some(b) = self.raw(i) {
            i += 1;
            match (b, quote) {
                (b'\\', Some(b'"') | None) => i += 1,
                (_, Some(q)) if b == q => quote = None,
                (_, Some(_)) => {}
                (b'\'' | b'"', None) => quote = Some(b),
                (b'(', None) => depth += 1,
                (b')', None) if depth == 0 => {
                    while self.raw(i) == Some(b'\\') && self.raw(i + 1) == Some(b'\n') {
                        i += 2;
                    }
                    return self.raw(i) == Some(b')');
                }
                (b')', None) => depth -= 1,
                _ => {}
            }
        }
        false
    }

    fn braced(&mut self, mode: Mode) -> Parsed<Part> {
        self.nest()?;
        let opened = self.input.line;
        let start = self.input.pos;
        let quoted = !matches!(mode, Mode::Word | Mode::Brace);
        let param = |name, op| Ok(Part::Param(Box::new(Param { name, op })));
        // `${#x}` is a length, but `${#}` and `${#-x}` are about `$#`.
        if self.at(0) == Some(b'#') && self.at(1).is_some_and(|b| b != b'}') {
            let mut len = 1;
            match self.at(1) {
                Some(b) if name_byte(b) => {
                    while self.at(len).is_some_and(name_byte) {
                        len += 1;
                    }
                }
                Some(b) if is_special(b) => len = 2,
                _ => {}
            }
            if len > 1 && self.at(len) == Some(b'}') {
                self.skip(1);
                if let Some(name) = self.parameter() {
                    if self.at(0) == Some(b'}') {
                        self.skip(1);
                        return param(name, Op::Length);
                    }
                }
                return self.bad(start, opened);
            }
        }
        let Some(name) = self.parameter() else {
            return self.bad(start, opened);
        };
        let colon = self.at(0) == Some(b':');
        let Some(action) = self.at(colon.into()) else {
            return self.unclosed(opened, '}');
        };
        match action {
            b'}' if !colon => {
                self.skip(1);
                param(name, Op::Value)
            }
            b'-' | b'=' | b'?' | b'+' => {
                self.skip(1 + usize::from(colon));
                let mut word = self.word(if quoted {
                    Mode::QuotedBrace
                } else {
                    Mode::Brace
                })?;
                if !quoted {
                    mark_tildes(&mut word, false);
                }
                let word = Word(word);
                param(
                    name,
                    Op::Test {
                        colon,
                        action,
                        word,
                    },
                )
            }
            b'#' | b'%' if !colon => {
                let longest = self.at(1) == Some(action);
                self.skip(1 + usize::from(longest));
                // Quotes in a pattern count even inside double quotes.
                let mut pattern = self.word(Mode::Brace)?;
                mark_tildes(&mut pattern, false);
                param(
                    name,
                    Op::Trim {
                        suffix: action == b'%',
                        longest,
                        pattern: Word(pattern),
                    },
                )
            }
            _ => self.bad(start, opened),
        }
    }

    fn parameter(&mut self) -> Option<Name> {
        let b = self.at(0)?;
        if b.is_ascii_digit() {
            let mut number = 0_usize;
            while let Some(b) = self.at(0).filter(u8::is_ascii_digit) {
                number = number.saturating_mul(10).saturating_add((b - b'0').into());
                self.skip(1);
            }
            return Some(Name::Positional(number));
        }
        if name_byte(b) {
            return Some(Name::Var(self.name()));
        }
        if is_special(b) {
            self.skip(1);
            return Some(Name::Special(b));
        }
        None
    }

    /// Skip an expansion with no meaning, which fails only if it is reached.
    fn bad(&mut self, start: usize, opened: usize) -> Parsed<Part> {
        self.input.pos = start;
        if self.word(Mode::Brace).is_err() {
            return self.unclosed(opened, '}');
        }
        let text = self.input.slice(start).to_vec();
        Ok(Part::Param(Box::new(Param {
            name: Name::Special(b'?'),
            op: Op::Bad(text),
        })))
    }

    fn backquote(&mut self, in_double: bool) -> Parsed<Part> {
        self.nest()?;
        self.skip(1);
        let line = self.input.line;
        let mut text = Vec::new();
        loop {
            let Some(b) = self.raw(0) else {
                return self.unclosed(line, '`');
            };
            self.skip(1);
            match b {
                b'`' => break,
                b'\\' => match self.raw(0) {
                    Some(c @ (b'$' | b'`' | b'\\')) => {
                        self.skip(1);
                        text.push(c);
                    }
                    Some(b'"') if in_double => {
                        self.skip(1);
                        text.push(b'"');
                    }
                    _ => text.push(b),
                },
                _ => text.push(b),
            }
        }
        let mut input = Input::inner(text, line);
        let mut parser = Parser::new(&mut input, self.host);
        let list = parser.commands()?;
        parser.here_documents()?;
        if parser.at(0).is_some() {
            return parser.unexpected();
        }
        Ok(Part::Command(Rc::new(list)))
    }

    /// The rest of `$'...'`.
    fn ansi_quoted(&mut self) -> Parsed<Bytes> {
        let line = self.input.line;
        let mut text = Vec::new();
        let mut ended = false;
        // Store a byte unless a NUL has already ended the string.
        let mut put = |bytes: &[u8]| {
            if bytes == [0] {
                ended = true;
            }
            if !ended {
                text.extend_from_slice(bytes);
            }
        };
        loop {
            let Some(b) = self.raw(0) else {
                return self.unclosed(line, '\'');
            };
            self.skip(1);
            if b == b'\'' {
                return Ok(text);
            }
            if b != b'\\' {
                put(&[b]);
                continue;
            }
            let Some(c) = self.raw(0) else { continue };
            self.skip(1);
            match c {
                b'\\' | b'\'' | b'"' | b'?' => put(&[c]),
                b'a' => put(&[7]),
                b'b' => put(&[8]),
                b'e' | b'E' => put(&[0x1b]),
                b'f' => put(&[0x0c]),
                b'n' => put(b"\n"),
                b'r' => put(b"\r"),
                b't' => put(b"\t"),
                b'v' => put(&[0x0b]),
                b'c' => {
                    let Some(x) = self.raw(0) else { continue };
                    self.skip(1);
                    if x == b'\\' && self.raw(0) == Some(b'\\') {
                        self.skip(1);
                    }
                    put(&[if x == b'?' { 0x7f } else { x & 0x1f }]);
                }
                b'0'..=b'7' => {
                    let value = self.number(8, 2, (c - b'0').into());
                    put(&[value as u8]);
                }
                b'x' | b'u' | b'U' if self.raw(0).is_some_and(|b| b.is_ascii_hexdigit()) => {
                    let digits = match c {
                        b'x' => 2,
                        b'u' => 4,
                        _ => 8,
                    };
                    let value = self.number(16, digits, 0);
                    match char::from_u32(value) {
                        _ if c == b'x' => put(&[value as u8]),
                        Some(c) => put(c.encode_utf8(&mut [0; 4]).as_bytes()),
                        // Not a character, so it has no bytes.
                        None => {}
                    }
                }
                _ => put(&[b'\\', c]),
            }
        }
    }

    fn number(&mut self, radix: u32, digits: usize, mut value: u32) -> u32 {
        for _ in 0..digits {
            let digit = self.raw(0).and_then(|b| char::from(b).to_digit(radix));
            let Some(digit) = digit else { break };
            self.skip(1);
            value = value.wrapping_mul(radix).wrapping_add(digit);
        }
        value
    }
}

/// Whether the words so far are `export`, `readonly`, or those after
/// `command`.
fn is_declaration(words: &[Argument]) -> bool {
    words.iter().take(2).any(|argument| {
        matches!(&argument.word.0[..],
            [Part::Lit(text)] if text == b"export" || text == b"readonly")
    })
}

/// Split `NAME=value`, where the name and equals sign are not quoted.
fn split_assignment(parts: &mut Vec<Part>) -> Option<(Bytes, Word)> {
    let Part::Lit(text) = &mut parts[0] else {
        return None;
    };
    let end = text.iter().position(|&b| b == b'=')?;
    if !is_name(&text[..end]) {
        return None;
    }
    let name = text[..end].to_vec();
    text.drain(..=end);
    if text.is_empty() {
        parts.remove(0);
    }
    // The value has tilde prefixes at its start and after each colon.
    mark_tildes_at(parts, true, true);
    Some((name, Word(std::mem::take(parts))))
}

/// Find the tilde prefixes in a word. An assignment operand keeps its name.
fn mark_tildes(parts: &mut Vec<Part>, assignment: bool) {
    mark_tildes_at(parts, !assignment, assignment);
}

fn mark_tildes_at(parts: &mut Vec<Part>, mut start: bool, colons: bool) {
    if !parts
        .iter()
        .any(|part| matches!(part, Part::Lit(text) if text.contains(&b'~')))
    {
        return;
    }
    let mut seen_equals = start;
    let mut out = Vec::new();
    let count = parts.len();
    for (index, part) in std::mem::take(parts).into_iter().enumerate() {
        let Part::Lit(text) = part else {
            start = false;
            out.push(part);
            continue;
        };
        let mut rest = &text[..];
        while let Some(&b) = rest.first() {
            if start && b == b'~' {
                let end = rest.iter().position(|&b| b == b'/' || colons && b == b':');
                // A quote or expansion before the slash makes it plain text.
                if end.is_some() || index + 1 == count {
                    let end = end.unwrap_or(rest.len());
                    out.push(Part::Tilde(rest[1..end].to_vec()));
                    rest = &rest[end..];
                    start = false;
                    continue;
                }
            }
            push(&mut out, b);
            rest = &rest[1..];
            let equals = b == b'=' && !seen_equals;
            seen_equals |= equals;
            start = colons && (equals || b == b':');
        }
    }
    *parts = out;
}

/// The first line of a command's source, which names a job.
fn first_line(source: &[u8]) -> Rc<[u8]> {
    let source = source.trim_ascii();
    match source.iter().position(|&b| b == b'\n') {
        Some(end) => [source[..end].trim_ascii_end(), b" ..."].concat().into(),
        None => source.into(),
    }
}
