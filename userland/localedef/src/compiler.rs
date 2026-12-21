//! Byte-oriented parser for locale(5), charmap(5), and repertoiremap(5).
use super::*;

fn invalid(message: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

pub fn locate(file: &OsStr, kind: &str) -> PathBuf {
    let path = Path::new(file);
    if file.as_bytes().contains(&b'/') || path.is_file() {
        return path.into();
    }
    let dirs = env::var_os("I18NPATH");
    for dir in dirs.iter().flat_map(env::split_paths) {
        for candidate in [dir.join(kind).join(file), dir.join(file)] {
            if candidate.is_file() {
                return candidate;
            }
        }
    }
    Path::new("/usr/share/i18n").join(kind).join(file)
}
fn split(line: &[u8]) -> (&[u8], &[u8]) {
    let index = line
        .iter()
        .position(u8::is_ascii_whitespace)
        .unwrap_or(line.len());
    (&line[..index], line[index..].trim_ascii())
}
fn unquote(value: &[u8]) -> &[u8] {
    value
        .strip_prefix(b"\"")
        .and_then(|s| s.strip_suffix(b"\""))
        .unwrap_or(value)
}

fn unicode(symbol: &[u8]) -> Option<char> {
    let n = symbol.strip_prefix(b"<U")?.strip_suffix(b">")?;
    char::from_u32(u32::from_str_radix(std::str::from_utf8(n).ok()?, 16).ok()?)
}

pub struct Compiler {
    pub encoding: Charset,
    pub name: Vec<u8>,
    pub symbols: Values,
    pub warn_ascii: bool,
    pub verbose: bool,
    pub warnings: Vec<String>,
}
impl Compiler {
    pub fn new(encoding: Charset) -> Self {
        Self {
            encoding,
            name: encoding.name().as_bytes().to_vec(),
            symbols: Values::new(),
            warn_ascii: true,
            verbose: false,
            warnings: Vec::new(),
        }
    }

    pub fn map(&mut self, source: &[u8], repertoire: bool) -> io::Result<()> {
        let mut escape = b'\\';
        let mut active = false;
        let mut count = 0;
        for line in source.split(|&b| b == b'\n').map(<[u8]>::trim_ascii) {
            let (word, value) = split(line);
            match word {
                b"<escape_char>" | b"escape_char" => {
                    escape = *value
                        .first()
                        .ok_or_else(|| invalid("missing escape character"))?
                }
                b"<code_set_name>" => {
                    self.name = unquote(value).to_vec();
                    if let Some(charset) = std::str::from_utf8(&self.name)
                        .ok()
                        .and_then(Charset::parse)
                    {
                        self.encoding = charset;
                    }
                }
                b"CHARMAP" | b"CHARIDS" => active = true,
                b"END" if active => {
                    active = false;
                    break;
                }
                _ if active && word.starts_with(b"<") => {
                    let (definition, _) = split(value);
                    let mapped = if repertoire {
                        let c = unicode(definition)
                            .ok_or_else(|| invalid("invalid repertoire mapping"))?;
                        self.encode(c)?
                    } else {
                        self.expand(definition, escape, b'#')?
                    };
                    if self.warn_ascii
                        && unicode(word).is_some_and(|c| c.is_ascii() && mapped != [c as u8])
                    {
                        self.warnings
                            .push("character map is not ASCII compatible".into());
                        self.warn_ascii = false;
                    }
                    self.symbols.insert(word.to_vec(), mapped);
                    count += 1;
                }
                _ => {}
            }
        }
        if active || count == 0 {
            return Err(invalid("incomplete character map"));
        }
        Ok(())
    }

    fn encode(&self, c: char) -> io::Result<Vec<u8>> {
        self.encoding
            .encode(c, &mut [0; 4])
            .map(<[u8]>::to_vec)
            .ok_or_else(|| invalid("unrepresentable character"))
    }
    fn expand(&self, mut s: &[u8], escape: u8, comment: u8) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut quoted = false;
        while let Some((&b, tail)) = s.split_first() {
            s = tail;
            if b == escape {
                let (&kind, tail) = s
                    .split_first()
                    .ok_or_else(|| invalid("missing escaped byte"))?;
                let (base, max, digits) = match kind {
                    b'x' => (16, 2, tail),
                    b'd' => (10, 3, tail),
                    b'0'..=b'7' => (8, 3, s),
                    _ => {
                        out.push(kind);
                        s = tail;
                        continue;
                    }
                };
                let len = digits
                    .iter()
                    .take(max)
                    .take_while(|&&b| char::from(b).is_digit(base))
                    .count();
                let byte = std::str::from_utf8(&digits[..len])
                    .ok()
                    .and_then(|v| u8::from_str_radix(v, base).ok())
                    .ok_or_else(|| invalid("bad character escape"))?;
                out.push(byte);
                s = &digits[len..];
            } else if b == b'"' {
                quoted = !quoted
            } else if !quoted && b == comment {
                break;
            } else if b == b'<' && s.contains(&b'>') {
                let end = s.iter().position(|&b| b == b'>').unwrap();
                let mut symbol = vec![b'<'];
                symbol.extend(&s[..=end]);
                if let Some(bytes) = self.symbols.get(&symbol) {
                    out.extend(bytes)
                } else if let Some(c) = unicode(&symbol) {
                    out.extend(self.encode(c)?)
                } else {
                    return Err(invalid("unknown symbolic character"));
                }
                s = &s[end + 1..];
            } else if quoted || !b.is_ascii_whitespace() {
                out.push(b)
            }
        }
        if quoted {
            return Err(invalid("unterminated string"));
        }
        Ok(out)
    }

    pub fn parse(&mut self, source: &[u8], depth: usize) -> io::Result<Database> {
        if depth > 16 {
            return Err(invalid("too many nested locale copies"));
        }
        let mut db = Database::new();
        let mut section = Vec::new();
        let (mut escape, mut comment) = (b'\\', b'#');
        let mut pending = Vec::new();
        for row in source.split(|&b| b == b'\n') {
            let row = row.trim_ascii();
            if row.is_empty() || row[0] == comment {
                continue;
            }
            if row.last() == Some(&escape) {
                pending.extend(&row[..row.len() - 1]);
                continue;
            }
            let mut line = std::mem::take(&mut pending);
            line.extend(row);
            let (word, value) = split(&line);
            if section.is_empty() {
                match word {
                    b"escape_char" | b"<escape_char>" => {
                        escape = *value
                            .first()
                            .ok_or_else(|| invalid("missing escape character"))?
                    }
                    b"comment_char" | b"<comment_char>" => {
                        comment = *value
                            .first()
                            .ok_or_else(|| invalid("missing comment character"))?
                    }
                    _ if CATEGORIES.iter().any(|k| k.as_bytes() == word) => {
                        section = word.to_vec();
                        if db.insert(section.clone(), Values::new()).is_some() {
                            return Err(invalid("duplicate locale category"));
                        }
                    }
                    _ => return Err(invalid("expected locale category")),
                }
                continue;
            }
            if word == b"END" {
                if split(value).0 != section {
                    return Err(invalid("category end does not match"));
                }
                section.clear();
                continue;
            }
            let fields = db.get_mut(&section).unwrap();
            if word == b"copy" {
                let path = unquote(value);
                if !matches!(path, b"C" | b"POSIX" | b"C.UTF-8") {
                    let contents =
                        database::read_bytes(locate(OsStr::from_bytes(path), "locales"))?;
                    *fields = self
                        .parse(&contents, depth + 1)?
                        .remove(&section)
                        .ok_or_else(|| invalid("missing copied category"))?;
                }
            } else {
                if value.is_empty() {
                    return Err(invalid("expected keyword value"));
                }
                let expanded = self.expand(value, escape, comment)?;
                if fields.insert(word.to_vec(), expanded).is_some() && self.verbose {
                    self.warnings.push("duplicate keyword".into())
                }
            }
        }
        if !section.is_empty() || !pending.is_empty() {
            return Err(invalid("unfinished locale definition"));
        }
        Ok(db)
    }
}
