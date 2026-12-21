//! Decoder for Itanium C++ ABI §5.1. A failed parse preserves the complete token.
#![forbid(unsafe_code)]
#[cfg(test)]
mod tests;

type Bytes = Vec<u8>;

pub fn demangle(name: &[u8], params: bool) -> Bytes {
    Options {
        params,
        ..Options::default()
    }
    .decode(name)
}

pub struct Options {
    pub params: bool,
    pub types: bool,
    pub verbose: bool,
    pub strip: bool,
    pub extended: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            params: true,
            types: false,
            verbose: true,
            strip: false,
            extended: false,
        }
    }
}

impl Options {
    pub fn decode(&self, word: &[u8]) -> Bytes {
        let name = if self.strip {
            word.strip_prefix(b"_").unwrap_or(word)
        } else {
            word
        };
        let mut parser = Parser {
            input: name,
            sub: vec![],
            params: vec![],
            verbose: self.verbose,
            depth: if self.extended { 192 } else { 96 },
            budget: 1 << 20,
        };
        let parsed = if parser.eat(b"_Z") {
            parser.encoding(self.params)
        } else if self.types {
            parser.ty()
        } else {
            None
        };
        parsed
            .filter(|_| parser.input.is_empty())
            .unwrap_or_else(|| word.to_vec())
    }
}

struct Parser<'a> {
    input: &'a [u8],
    sub: Vec<Bytes>,
    params: Vec<Bytes>,
    verbose: bool,
    depth: u16,
    // Repeated dictionary references can expand a short input exponentially.
    budget: usize,
}

struct Name {
    text: Bytes,
    qualifiers: Bytes,
    args: Vec<Bytes>,
}

impl<'a> Parser<'a> {
    fn pop(&mut self) -> Option<u8> {
        let (b, tail) = self.input.split_first()?;
        self.input = tail;
        Some(*b)
    }
    fn eat(&mut self, s: &[u8]) -> bool {
        if let Some(rest) = self.input.strip_prefix(s) {
            self.input = rest;
            true
        } else {
            false
        }
    }
    fn remember(&mut self, s: &[u8]) -> Option<()> {
        self.budget = self.budget.checked_sub(s.len())?;
        self.sub.push(s.to_vec());
        Some(())
    }
    fn number(&mut self) -> Option<usize> {
        let mut n = 0usize;
        if !self.input.first()?.is_ascii_digit() {
            return None;
        }
        while self.input.first().is_some_and(u8::is_ascii_digit) {
            n = n
                .checked_mul(10)?
                .checked_add((self.pop()? - b'0') as usize)?;
        }
        Some(n)
    }
    fn identifier(&mut self) -> Option<&'a [u8]> {
        let n = self.number()?;
        if n == 0 {
            return None;
        }
        let (id, rest) = self.input.split_at_checked(n)?;
        self.input = rest;
        Some(id)
    }
    fn substitution(&mut self) -> Option<Bytes> {
        let word: &[u8] = match self.input.first()? {
            b't' => b"std",
            b'a' => b"std::allocator",
            b'b' => b"std::basic_string",
            b's' if self.verbose => {
                b"std::basic_string<char, std::char_traits<char>, std::allocator<char> >"
            }
            b's' => b"std::string",
            b'i' if self.verbose => b"std::basic_istream<char, std::char_traits<char> >",
            b'i' => b"std::istream",
            b'o' if self.verbose => b"std::basic_ostream<char, std::char_traits<char> >",
            b'o' => b"std::ostream",
            b'd' if self.verbose => b"std::basic_iostream<char, std::char_traits<char> >",
            b'd' => b"std::iostream",
            _ => {
                let mut i = 0usize;
                if !self.eat(b"_") {
                    while !self.eat(b"_") {
                        let d = (self.pop()? as char).to_digit(36)?;
                        i = i.checked_mul(36)?.checked_add(d as usize)?;
                    }
                    i = i.checked_add(1)?;
                }
                let s = self.sub.get(i)?;
                self.budget = self.budget.checked_sub(s.len())?;
                return Some(s.clone());
            }
        };
        self.pop()?;
        Some(word.to_vec())
    }
    fn component(&mut self, last: &[u8]) -> Option<Bytes> {
        if self.input.first()?.is_ascii_digit() {
            let id = self.identifier()?;
            return Some(if id == b"_GLOBAL__N_1" {
                b"(anonymous namespace)".to_vec()
            } else {
                id.to_vec()
            });
        }
        if self.eat(b"Ul") {
            let args = self.function_args()?;
            let ordinal = if self.eat(b"_") {
                1
            } else {
                let n = self.number()?.checked_add(2)?;
                self.eat(b"_").then_some(n)?
            };
            return Some(
                [
                    b"{lambda".as_slice(),
                    &args,
                    format!("#{ordinal}}}").as_bytes(),
                ]
                .concat(),
            );
        }
        if self.eat(b"S") {
            return self.substitution();
        }
        if self.eat(b"cv") {
            return Some([b"operator ".as_slice(), &self.ty()?].concat());
        }
        let (op, tail) = self.input.split_at_checked(2)?;
        self.input = tail;
        let symbol = match op {
            b"C1" | b"C2" | b"C3" if !last.is_empty() => return Some(last.to_vec()),
            b"D0" | b"D1" | b"D2" if !last.is_empty() => {
                return Some([b"~".as_slice(), last].concat())
            }
            b"nw" => " new",
            b"na" => " new[]",
            b"dl" => " delete",
            b"da" => " delete[]",
            b"ps" | b"pl" => "+",
            b"ng" | b"mi" => "-",
            b"ad" | b"an" => "&",
            b"de" | b"ml" => "*",
            b"co" => "~",
            b"dv" => "/",
            b"rm" => "%",
            b"or" => "|",
            b"eo" => "^",
            b"aS" => "=",
            b"pL" => "+=",
            b"mI" => "-=",
            b"mL" => "*=",
            b"dV" => "/=",
            b"rM" => "%=",
            b"aN" => "&=",
            b"oR" => "|=",
            b"eO" => "^=",
            b"ls" => "<<",
            b"rs" => ">>",
            b"lS" => "<<=",
            b"rS" => ">>=",
            b"eq" => "==",
            b"ne" => "!=",
            b"lt" => "<",
            b"gt" => ">",
            b"le" => "<=",
            b"ge" => ">=",
            b"ss" => "<=>",
            b"nt" => "!",
            b"aa" => "&&",
            b"oo" => "||",
            b"pp" => "++",
            b"mm" => "--",
            b"cm" => ",",
            b"pm" => "->*",
            b"pt" => "->",
            b"cl" => "()",
            b"ix" => "[]",
            _ => return None,
        };
        Some(format!("operator{symbol}").into_bytes())
    }
    fn name(&mut self) -> Option<Name> {
        if self.eat(b"Z") {
            self.depth = self.depth.checked_sub(1)?;
            let mut scope = self.encoding(true)?;
            self.eat(b"E").then_some(())?;
            let mut entity = self.name()?;
            self.depth += 1;
            scope.extend(b"::");
            scope.extend(entity.text);
            entity.text = scope;
            return Some(entity);
        }
        let nested = self.eat(b"N");
        let mut qualifiers = vec![];
        if nested {
            for (code, text) in [
                (b'r', " restrict"),
                (b'V', " volatile"),
                (b'K', " const"),
                (b'R', " &"),
                (b'O', " &&"),
            ] {
                if self.eat(&[code]) {
                    qualifiers.extend(text.as_bytes())
                }
            }
        }
        let mut text = vec![];
        let mut last = vec![];
        loop {
            let std = self.input.starts_with(b"St");
            let dict = self.input.starts_with(b"S");
            last = self.component(&last)?;
            if !text.is_empty() {
                text.extend(b"::")
            }
            text.extend(&last);
            while self.eat(b"B") {
                text.extend(b"[abi:");
                text.extend(self.identifier()?);
                text.push(b']')
            }
            let mut args = vec![];
            if self.eat(b"I") {
                if !dict {
                    self.remember(&text)?
                }
                while !self.eat(b"E") {
                    let arg = if self.eat(b"L") {
                        let ty = self.ty()?;
                        let neg = self.eat(b"n");
                        let n = self.number()?;
                        if !self.eat(b"E") {
                            return None;
                        }
                        if ty == b"bool" {
                            (n != 0).to_string().into_bytes()
                        } else {
                            format!("{}{n}", if neg { "-" } else { "" }).into_bytes()
                        }
                    } else {
                        self.ty()?
                    };
                    args.push(arg);
                }
                if text.ends_with(b"<") {
                    text.push(b' ');
                }
                text.push(b'<');
                text.extend(args.join(b", ".as_slice()));
                if text.last() == Some(&b'>') {
                    text.push(b' ')
                }
                text.push(b'>');
            }
            if (nested && self.eat(b"E")) || (!nested && !std) {
                return Some(Name {
                    text,
                    qualifiers,
                    args,
                });
            }
            if !dict || !args.is_empty() {
                self.remember(&text)?
            }
        }
    }
    fn function_args(&mut self) -> Option<Bytes> {
        let mut args = vec![];
        while !self.eat(b"E") {
            args.push(self.ty()?)
        }
        Some(parameters(&args))
    }
    fn ty(&mut self) -> Option<Bytes> {
        self.depth = self.depth.checked_sub(1)?;
        let ty = self.parse_type()?;
        self.depth += 1;
        Some(ty)
    }
    fn parse_type(&mut self) -> Option<Bytes> {
        let b = *self.input.first()?;
        let basic = match b {
            b'v' => "void",
            b'w' => "wchar_t",
            b'b' => "bool",
            b'c' => "char",
            b'a' => "signed char",
            b'h' => "unsigned char",
            b's' => "short",
            b't' => "unsigned short",
            b'i' => "int",
            b'j' => "unsigned int",
            b'l' => "long",
            b'm' => "unsigned long",
            b'x' => "long long",
            b'y' => "unsigned long long",
            b'n' => "__int128",
            b'o' => "unsigned __int128",
            b'f' => "float",
            b'd' => "double",
            b'e' => "long double",
            b'g' => "__float128",
            b'z' => "...",
            _ => "",
        };
        if !basic.is_empty() {
            self.pop()?;
            return Some(basic.as_bytes().to_vec());
        }
        for (code, ty) in [
            (b"Dn", "decltype(nullptr)"),
            (b"Ds", "char16_t"),
            (b"Di", "char32_t"),
            (b"Du", "char8_t"),
            (b"Da", "auto"),
        ] {
            if self.eat(code) {
                return Some(ty.as_bytes().to_vec());
            }
        }
        let text = match b {
            b'M' => {
                self.pop()?;
                let class = self.ty()?;
                let is_const = self.eat(b"KF");
                let function = is_const || self.eat(b"F");
                let mut member = self.ty()?;
                member.extend(if function { b" (".as_slice() } else { b" " });
                member.extend(class);
                member.extend(b"::*");
                if function {
                    member.push(b')');
                    member.extend(self.function_args()?);
                }
                if is_const {
                    member.extend(b" const");
                }
                member
            }
            b'P' | b'R' | b'O' | b'K' | b'V' | b'r' => {
                self.pop()?;
                let suffix = match b {
                    b'P' => "*",
                    b'R' => "&",
                    b'O' => "&&",
                    b'K' => " const",
                    b'V' => " volatile",
                    _ => " restrict",
                };
                if self.eat(b"F") {
                    let ret = self.ty()?;
                    [
                        ret,
                        b" (".to_vec(),
                        suffix.as_bytes().to_vec(),
                        b")".to_vec(),
                        self.function_args()?,
                    ]
                    .concat()
                } else {
                    let mut t = self.ty()?;
                    t.extend(suffix.as_bytes());
                    t
                }
            }
            b'A' => {
                self.pop()?;
                let n = self.number()?;
                if !self.eat(b"_") {
                    return None;
                }
                let mut t = self.ty()?;
                t.extend(format!(" [{n}]").as_bytes());
                t
            }
            b'T' => {
                self.pop()?;
                let idx = if self.eat(b"_") {
                    0
                } else {
                    let i = self.number()?.checked_add(1)?;
                    if !self.eat(b"_") {
                        return None;
                    }
                    i
                };
                self.params.get(idx)?.clone()
            }
            _ => {
                let dict = b == b'S' && !self.input.starts_with(b"St");
                let name = self.name()?;
                if dict && name.args.is_empty() {
                    return Some(name.text);
                }
                name.text
            }
        };
        self.remember(&text)?;
        Some(text)
    }
    fn encoding(&mut self, params: bool) -> Option<Bytes> {
        for (tag, description) in [
            (b"TV", "vtable for "),
            (b"TT", "VTT for "),
            (b"TI", "typeinfo for "),
            (b"TS", "typeinfo name for "),
            (b"GV", "guard variable for "),
        ] {
            if self.eat(tag) {
                return Some([description.as_bytes(), &self.ty()?].concat());
            }
        }
        let mut text = vec![];
        if self.eat(b"Th") {
            self.eat(b"n");
            self.number()?;
            self.eat(b"_").then_some(())?;
            text.extend(b"non-virtual thunk to ");
        }
        let name = self.name()?;
        if self.input.is_empty() || self.input.starts_with(b"E") {
            text.extend(name.text);
            return Some(text);
        }
        if !name.args.is_empty() {
            self.params = name.args;
            let ret = self.ty()?;
            if params {
                text.extend(ret);
                text.push(b' ')
            }
        }
        text.extend(name.text);
        let mut args = vec![];
        while !self.input.is_empty() && !self.input.starts_with(b"E") {
            args.push(self.ty()?)
        }
        if params {
            text.extend(parameters(&args));
            text.extend(name.qualifiers)
        }
        Some(text)
    }
}

fn parameters(args: &[Bytes]) -> Bytes {
    if args.len() == 1 && args[0] == b"void" {
        return b"()".to_vec();
    }
    [b"(".as_slice(), &args.join(b", ".as_slice()), b")"].concat()
}
