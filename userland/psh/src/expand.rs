//! Word expansions, POSIX.1-2024 XCU 2.6. Each byte of a word remembers
//! whether it was quoted and whether fields split there.
use crate::{
    arith,
    ast::*,
    condition::MATCHES,
    input::Input,
    parser::{is_name, Parser},
    pattern::{self, Charset, Pattern},
    shell::{Flow, Opt, Shell},
};
use bu_bytes::ByteSlice;

/// The byte is literal in a pattern.
const QUOTED: u8 = 1;
/// The byte came from an unquoted expansion, so it can separate fields.
const SPLIT: u8 = 2;
/// Not a byte of the result, but a quoted empty string, which keeps its field.
const EMPTY: u8 = 4;

#[derive(Clone, Default)]
pub struct Text {
    bytes: Bytes,
    flags: Vec<u8>,
}

impl Text {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
    pub fn is_quoted(&self, index: usize) -> bool {
        self.flags[index] & QUOTED != 0
    }
    fn push(&mut self, byte: u8, flags: u8) {
        self.bytes.push(byte);
        self.flags.push(flags);
    }
    fn extend(&mut self, bytes: &[u8], flags: u8) {
        self.bytes.extend_from_slice(bytes);
        self.flags.resize(self.bytes.len(), flags);
    }
    fn mark_empty(&mut self) {
        self.push(0, EMPTY);
    }
    /// Quote removal.
    fn without_marks(mut self) -> Self {
        if self.flags.contains(&EMPTY) {
            let mut flags = self.flags.iter();
            self.bytes.retain(|_| flags.next() != Some(&EMPTY));
            self.flags.retain(|&f| f != EMPTY);
        }
        self
    }
    fn range(&self, start: usize, end: usize) -> Self {
        Self {
            bytes: self.bytes[start..end].to_vec(),
            flags: self.flags[start..end].to_vec(),
        }
    }
}

/// The fields of one word so far.
struct Output {
    fields: Vec<Text>,
    text: Text,
    /// False where a word stays one field, as in an assignment.
    splits: bool,
}

impl Output {
    fn new(splits: bool) -> Self {
        Self {
            fields: Vec::new(),
            text: Text::default(),
            splits,
        }
    }
    fn next_field(&mut self) {
        self.fields.push(std::mem::take(&mut self.text));
    }
}

/// The characters of `IFS`.
struct Separators {
    blank: Bytes,
    other: Vec<Bytes>,
    charset: Charset,
}

impl Separators {
    fn new(ifs: Option<&[u8]>, charset: Charset) -> Self {
        let ifs = ifs.unwrap_or(b" \t\n");
        let mut own = Self {
            blank: Vec::new(),
            other: Vec::new(),
            charset,
        };
        for (start, unit) in charset.unit_indices(ifs) {
            let text = &ifs[start..start + unit.width()];
            match text {
                [b @ (b' ' | b'\t' | b'\n')] => own.blank.push(*b),
                _ => own.other.push(text.to_vec()),
            }
        }
        own
    }
    fn is_blank(&self, text: &Text, i: usize) -> bool {
        text.flags.get(i) == Some(&SPLIT) && self.blank.contains(&text.bytes[i])
    }
    /// The length of the separator here that is not white space.
    fn other(&self, text: &Text, i: usize) -> Option<usize> {
        // Quoted bytes cannot complete a separator.
        let found = self.other.iter().find(|s| {
            let flags = text.flags[i..].iter().take(s.len());
            text.bytes[i..].starts_with(s) && flags.into_iter().all(|&f| f == SPLIT)
        })?;
        // A lone byte in IFS does not match inside a character.
        let whole =
            text.bytes[i].is_ascii() || self.charset == Charset::Bytes || text.bytes.is_boundary(i);
        whole.then_some(found.len())
    }

    fn split(&self, text: &Text, fields: &mut Vec<Text>) {
        let skip = |mut i| {
            while self.is_blank(text, i) {
                i += 1;
            }
            i
        };
        let len = text.bytes.len();
        let mut i = skip(0);
        while i < len {
            let start = i;
            while i < len && !self.is_blank(text, i) && self.other(text, i).is_none() {
                i += 1;
            }
            fields.push(text.range(start, i));
            i = skip(i);
            if let Some(width) = self.other(text, i) {
                i = skip(i + width);
            }
        }
    }
}

/// The result of one part, for the rule that `"$@"` can be no field at all.
#[derive(PartialEq)]
enum Produced {
    Something,
    NoParameters,
}

impl arith::Variables for Shell {
    fn value(&mut self, name: &[u8]) -> Result<Option<Bytes>, Bytes> {
        let value = Shell::value(self, name);
        if value.is_none() && self.option(Opt::NoUnset) {
            return Err([name, arith::UNBOUND].concat());
        }
        Ok(value)
    }
    fn assign(&mut self, name: &[u8], value: i64) -> Result<(), Bytes> {
        // The message is already written.
        self.try_assign(name, value.to_string().into())
            .then_some(())
            .ok_or_else(Vec::new)
    }
    fn deep(&self) -> bool {
        crate::input::Host::deep(self)
    }
}

impl Shell {
    /// Expand a command word into fields, with field splitting and pathname
    /// expansion.
    pub fn expand_fields(&mut self, word: &Word, fields: &mut Vec<Bytes>) -> Flow {
        if let [Part::Lit(text)] = &word.0[..] {
            if !text.iter().any(|b| b"*?[".contains(b)) {
                fields.push(text.clone());
                return Ok(());
            }
        }
        let mut out = Output::new(true);
        for part in &word.0 {
            self.part(part, 0, &mut out)?;
        }
        out.next_field();
        let mut split = Vec::new();
        let ifs = self.value(b"IFS");
        let separators = Separators::new(ifs.as_deref(), self.charset());
        for field in &out.fields {
            separators.split(field, &mut split);
        }
        for field in split {
            let field = field.without_marks();
            if !self.option(Opt::NoGlob) && pattern::is_active(&field) {
                let found = pattern::glob(&field, self.charset());
                if !found.is_empty() {
                    fields.extend(found);
                    continue;
                }
            }
            fields.push(field.bytes);
        }
        Ok(())
    }

    /// Expand a word that stays one field.
    pub fn expand_text(&mut self, word: &Word) -> Flow<Bytes> {
        Ok(self.expand_one(&word.0, 0)?.bytes)
    }

    /// Expand a word that can be a pathname pattern.
    pub fn expand_path(&mut self, word: &Word) -> Flow<Text> {
        self.expand_one(&word.0, 0)
    }

    pub fn expand_pattern(&mut self, word: &Word) -> Flow<Pattern> {
        let text = self.expand_one(&word.0, 0)?;
        Ok(Pattern::new(&text, self.charset()))
    }

    fn expand_one(&mut self, parts: &[Part], flags: u8) -> Flow<Text> {
        let mut out = Output::new(false);
        for part in parts {
            self.part(part, flags, &mut out)?;
        }
        Ok(out.text.without_marks())
    }

    /// Expand the text of a prompt as if in a here-document.
    pub fn expand_prompt(&mut self, text: Bytes) -> Flow<Bytes> {
        if !text.iter().any(|b| b"$`\\".contains(b)) {
            return Ok(text);
        }
        let mut input = Input::fragment(text.clone(), self.line);
        match Parser::new(&mut input, self).here_text() {
            Ok(word) => {
                // A command in the prompt must not change `$?`.
                let (status, substituted) = (self.status, self.substituted);
                let prompt = self.expand_text(&word);
                (self.status, self.substituted) = (status, substituted);
                prompt
            }
            Err(_) => Ok(text),
        }
    }

    /// Expand one part. `flags` describe its literal text: `QUOTED` inside
    /// double quotes, or `SPLIT` in the word of an unquoted `${x-word}`.
    fn part(&mut self, part: &Part, flags: u8, out: &mut Output) -> Flow<Produced> {
        let quoted = flags & QUOTED != 0;
        let result = if quoted { QUOTED } else { SPLIT };
        match part {
            Part::Lit(text) => out.text.extend(text, flags),
            Part::Quoted(text) => {
                out.text.extend(text, QUOTED);
                if text.is_empty() {
                    out.text.mark_empty();
                }
            }
            Part::Tilde(user) => {
                let home = if user.is_empty() {
                    self.value(b"HOME")
                } else {
                    bu_sys::shell::home_directory(user)
                };
                match home {
                    Some(home) => {
                        out.text.extend(&home, QUOTED);
                        if home.is_empty() {
                            out.text.mark_empty();
                        }
                    }
                    None => {
                        out.text.push(b'~', flags);
                        out.text.extend(user, flags);
                    }
                }
            }
            Part::Double(parts) => {
                let before = (out.fields.len(), out.text.bytes.len());
                let mut none = false;
                for part in parts {
                    none |= self.part(part, QUOTED, out)? == Produced::NoParameters;
                }
                if before == (out.fields.len(), out.text.bytes.len()) {
                    if none {
                        return Ok(Produced::NoParameters);
                    }
                    out.text.mark_empty();
                }
            }
            Part::Command(list) => {
                let text = self.substitute(list)?;
                out.text.extend(&text, result);
            }
            Part::Arith(parts) => {
                let value = self.calculate(parts)?;
                out.text.extend(value.to_string().as_bytes(), result);
            }
            Part::Param(param) => return self.param(param, flags, out),
        }
        Ok(Produced::Something)
    }

    /// Expand an arithmetic expression and evaluate it.
    fn calculate(&mut self, parts: &[Part]) -> Flow<i64> {
        let text = self.expand_one(parts, QUOTED)?.bytes;
        arith::evaluate(&text, self).map_err(|message| {
            if !message.is_empty() {
                self.error(&message);
            }
            self.abort()
        })
    }

    /// The element of `BASH_REMATCH` that a subscript stands for.
    fn element(&mut self, subscript: &[Part]) -> Flow<Option<Bytes>> {
        let index = self.calculate(subscript)?;
        let mut elements = self.matches();
        // A negative one counts from the end.
        let back = if index < 0 { elements.len() as i64 } else { 0 };
        let index = usize::try_from(index.saturating_add(back)).ok();
        let found = index.and_then(|index| elements.get_mut(index));
        Ok(found.map(std::mem::take))
    }

    /// The value of a parameter other than the lists.
    fn parameter(&mut self, name: &Name) -> Flow<Option<Bytes>> {
        Ok(match name {
            Name::Element(subscript) => return self.element(subscript),
            Name::Elements(_) => None,
            Name::Var(name) => self.value(name),
            Name::Positional(0) => Some(self.name.clone()),
            Name::Positional(n) => self.parameters.get(n - 1).cloned(),
            Name::Special(b) => Some(match b {
                b'#' => self.parameters.len().to_string().into(),
                b'?' => self.status.to_string().into(),
                b'$' => self.pid.to_string().into(),
                b'!' => match self.background {
                    Some(pid) => pid.to_string().into(),
                    None => return Ok(None),
                },
                _ => self.flags(),
            }),
        })
    }

    fn param(&mut self, param: &Param, flags: u8, out: &mut Output) -> Flow<Produced> {
        let quoted = flags & QUOTED != 0;
        let result = if quoted { QUOTED } else { SPLIT };
        if let Op::Bad(text) = &param.op {
            self.error(&[b"${", &text[..], b": bad substitution"].concat());
            return Err(self.abort());
        }
        let every = match param.name {
            Name::Special(b @ (b'@' | b'*')) | Name::Elements(b) => Some(b),
            _ => None,
        };
        let list = match param.name {
            Name::Elements(_) => self.matches(),
            _ if every.is_some() => self.parameters.clone(),
            _ => Vec::new(),
        };
        let value = match every {
            Some(_) => (!list.is_empty()).then(|| list.join(&b' ')),
            None => self.parameter(&param.name)?,
        };
        if let Op::Test {
            colon,
            action,
            word,
        } = &param.op
        {
            let missing = match &value {
                None => true,
                Some(value) => *colon && value.is_empty(),
            };
            match (action, missing) {
                (b'+', true) => return Ok(Produced::Something),
                (b'+', false) | (b'-', true) => {
                    let flags = if quoted { QUOTED } else { SPLIT };
                    for part in &word.0 {
                        self.part(part, flags, out)?;
                    }
                    return Ok(Produced::Something);
                }
                (b'=', true) => {
                    let Name::Var(name) = &param.name else {
                        let name = [b"$", &spelled(&param.name)[..]].concat();
                        self.error_about(&name, "cannot assign in this way");
                        return Err(self.abort());
                    };
                    let value = self.expand_one(&word.0, flags & QUOTED)?.bytes;
                    self.assign(name, value)?;
                    let value = self.value(name).unwrap_or_default();
                    out.text.extend(&value, result);
                    return Ok(Produced::Something);
                }
                (_, true) => {
                    let mut message = self.expand_one(&word.0, flags & QUOTED)?.bytes;
                    if word.0.is_empty() {
                        message = if *colon {
                            b"parameter null or not set".to_vec()
                        } else {
                            b"parameter not set".to_vec()
                        };
                    }
                    self.error(&[&spelled(&param.name)[..], b": ", &message].concat());
                    return Err(self.abort());
                }
                _ => {}
            }
        } else if value.is_none() && every.is_none() && self.option(Opt::NoUnset) {
            let mut name = spelled(&param.name);
            if matches!(param.name, Name::Positional(_) | Name::Special(_)) {
                name.insert(0, b'$');
            }
            self.error_about(&name, "unbound variable");
            return Err(self.abort());
        }
        if let Op::Length = param.op {
            let length = match every {
                Some(_) => list.len(),
                None => {
                    let value = value.unwrap_or_default();
                    self.charset().units(&value).count()
                }
            };
            out.text.extend(length.to_string().as_bytes(), result);
            return Ok(Produced::Something);
        }
        let mut values = match every {
            Some(_) => list,
            None => vec![value.unwrap_or_default()],
        };
        if let Op::Trim {
            suffix,
            longest,
            pattern,
        } = &param.op
        {
            let pattern = self.expand_pattern(pattern)?;
            for value in &mut values {
                *value = pattern.trim(value, *suffix, *longest).to_vec();
            }
        }
        let Some(every) = every else {
            out.text.extend(&values[0], result);
            return Ok(Produced::Something);
        };
        if values.is_empty() {
            return Ok(if every == b'@' && out.splits {
                Produced::NoParameters
            } else {
                Produced::Something
            });
        }
        let separate = out.splits && (every == b'@' || !quoted);
        let ifs = self.value(b"IFS").unwrap_or_else(|| b" ".to_vec());
        let joint = match every {
            b'@' => b" ",
            _ => &ifs[..self.charset().first(&ifs)],
        };
        for (i, value) in values.iter().enumerate() {
            if i > 0 && separate {
                out.next_field();
            } else if i > 0 {
                out.text.extend(joint, result);
            }
            out.text.extend(value, result);
            if separate && quoted && value.is_empty() {
                out.text.mark_empty();
            }
        }
        Ok(Produced::Something)
    }

    /// Report a name that cannot be a variable.
    pub fn check_name(&mut self, command: &str, name: &[u8]) -> bool {
        if is_name(name) {
            return true;
        }
        let mut message = Vec::new();
        if !command.is_empty() {
            message.extend(command.as_bytes());
            message.extend(b": ");
        }
        message.push(b'`');
        message.extend(name);
        message.extend(b"': not a valid identifier");
        self.error(&message);
        false
    }

    /// Split a line for `read` into at most `count` fields. The last one
    /// keeps the separators inside it. `escaped` marks literal bytes.
    pub fn split_line(&self, line: &[u8], escaped: &[bool], count: usize) -> Vec<Bytes> {
        let ifs = self.value(b"IFS");
        let separators = Separators::new(ifs.as_deref(), self.charset());
        let flags = escaped.iter().map(|&e| if e { QUOTED } else { SPLIT });
        let text = Text {
            bytes: line.to_vec(),
            flags: flags.collect(),
        };
        let len = line.len();
        let skip = |mut i| {
            while separators.is_blank(&text, i) {
                i += 1;
            }
            i
        };
        let mut fields = Vec::new();
        let mut i = skip(0);
        while i < len && fields.len() + 1 < count {
            let start = i;
            while i < len && !separators.is_blank(&text, i) && separators.other(&text, i).is_none()
            {
                i += 1;
            }
            fields.push(line[start..i].to_vec());
            i = skip(i);
            if let Some(width) = separators.other(&text, i) {
                i = skip(i + width);
            }
        }
        if i < len {
            let mut end = len;
            while end > i && separators.is_blank(&text, end - 1) {
                end -= 1;
            }
            // One field with a final separator drops it, as splitting does.
            let mut rest = Vec::new();
            separators.split(&text.range(i, end), &mut rest);
            if let [only] = &rest[..] {
                end = i + only.bytes.len();
            }
            fields.push(line[i..end].to_vec());
        }
        fields
    }
}

fn spelled(name: &Name) -> Bytes {
    match name {
        Name::Var(name) => name.clone(),
        Name::Positional(n) => n.to_string().into(),
        Name::Special(b) => vec![*b],
        Name::Element(_) | Name::Elements(_) => MATCHES.to_vec(),
    }
}
