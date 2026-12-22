use std::borrow::Cow;
use std::{cmp::Ordering, io};

#[derive(Clone, Copy, Default)]
pub struct Flags {
    pub mode: Option<char>,
    pub reverse: bool,
    pub blank: bool,
    fold: bool,
    dict: bool,
    print: bool,
}
impl Flags {
    pub fn set(&mut self, c: char) -> io::Result<()> {
        match c {
            'r' => self.reverse = true,
            'b' => self.blank = true,
            'f' => self.fold = true,
            'd' => self.dict = true,
            'i' => self.print = true,
            'n' | 'h' | 'M' | 'g' | 'V' | 'R' => {
                if let Some(old) = self.mode {
                    if old != c {
                        return Err(io::Error::other(format!(
                            "options '-{old}{c}' are incompatible"
                        )));
                    }
                }
                self.mode = Some(c)
            }
            _ => {
                return Err(io::Error::other(format!(
                    "invalid key option {}",
                    bu_quote::locale(c.to_string())
                )))
            }
        }
        Ok(())
    }
    fn clean(self, s: &[u8]) -> Cow<'_, [u8]> {
        if !self.dict && !self.print && !self.fold {
            return Cow::Borrowed(s);
        }
        Cow::Owned(
            s.iter()
                .copied()
                .filter(|b| {
                    if self.dict {
                        blank(*b) || b.is_ascii_alphanumeric()
                    } else {
                        !self.print || matches!(b, b' '..=b'~')
                    }
                })
                .map(|b| if self.fold { b.to_ascii_uppercase() } else { b })
                .collect(),
        )
    }
}

fn blank(b: u8) -> bool {
    matches!(b, b' ' | b'\t' | b'\n')
}
fn skip(s: &[u8], mut pos: usize) -> usize {
    while pos < s.len() && blank(s[pos]) {
        pos += 1
    }
    pos
}
struct Pos {
    field: usize,
    column: usize,
    trim: bool,
}
impl Pos {
    fn parse(s: &str, start: bool, flags: &mut Flags, local: &mut bool) -> io::Result<Self> {
        let end = s
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(s.len());
        let (digits, opts) = s.split_at(end);
        let (f, c) = digits
            .split_once('.')
            .unwrap_or((digits, if start { "1" } else { "0" }));
        let bad = || {
            io::Error::other(format!(
                "invalid field specification {}",
                bu_quote::locale(s)
            ))
        };
        if f.is_empty() || !f.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let field = f.parse::<usize>().unwrap_or(usize::MAX);
        let column = c.parse::<usize>().map_err(|_| bad())?;
        if field == 0 {
            return Err(io::Error::other(format!(
                "field number is zero: {}",
                bu_quote::locale(s)
            )));
        }
        if start && column == 0 {
            return Err(io::Error::other(format!(
                "character offset is zero: {}",
                bu_quote::locale(s)
            )));
        }
        *local |= !opts.is_empty();
        for opt in opts.chars().filter(|&c| c != 'b') {
            if !"dfighMnRrV".contains(opt) {
                return Err(io::Error::other(format!(
                    "stray character in field spec: {}",
                    bad()
                )));
            }
            flags.set(opt)?
        }
        Ok(Self {
            field,
            column,
            trim: opts.contains('b'),
        })
    }
    fn index(&self, s: &[u8], sep: Option<u8>, start: bool, trim: bool) -> usize {
        let mut i = 0;
        for field in 1..=self.field {
            if i == s.len() {
                break;
            }
            let last = field == self.field;
            if last && self.column != 0 {
                if trim || self.trim {
                    i = skip(s, i)
                }
                return i
                    .saturating_add(self.column - usize::from(start))
                    .min(s.len());
            }
            if let Some(delim) = sep {
                i += s[i..]
                    .iter()
                    .position(|&b| b == delim)
                    .unwrap_or(s.len() - i);
                if !last && i < s.len() {
                    i += 1
                }
            } else {
                i = skip(s, i);
                while i < s.len() && !blank(s[i]) {
                    i += 1
                }
            }
        }
        i
    }
}
pub struct Key {
    start: Pos,
    end: Option<Pos>,
    flags: Option<Flags>,
}
impl Key {
    pub fn parse(s: &str) -> io::Result<Self> {
        let (a, b) = s.split_once(',').map_or((s, None), |(a, b)| (a, Some(b)));
        let mut flags = Flags::default();
        let mut local = false;
        let start = Pos::parse(a.trim_start(), true, &mut flags, &mut local)?;
        let end = b
            .map(|s| Pos::parse(s.trim_start(), false, &mut flags, &mut local))
            .transpose()?;
        Ok(Self {
            start,
            end,
            flags: local.then_some(flags),
        })
    }
    fn range(&self, s: &[u8], sep: Option<u8>, flags: Flags) -> std::ops::Range<usize> {
        let a = self.start.index(s, sep, true, flags.blank);
        let b = self
            .end
            .as_ref()
            .map_or(s.len(), |end| end.index(s, sep, false, flags.blank));
        a..b.max(a)
    }
}

#[derive(Default)]
pub struct Order {
    pub flags: Flags,
    pub keys: Vec<Key>,
    pub sep: Option<u8>,
    pub stable: bool,
    pub unique: bool,
    pub seed: Vec<u8>,
    pub debug: bool,
}
fn decimal(s: &[u8]) -> (i8, &[u8], &[u8]) {
    let s = &s[skip(s, 0)..];
    let unsigned = s.strip_prefix(b"-").unwrap_or(s);
    let n = unsigned.iter().take_while(|c| c.is_ascii_digit()).count();
    let whole = &unsigned[..n];
    let whole = &whole[whole.iter().take_while(|&&c| c == b'0').count()..];
    let frac = unsigned[n..].strip_prefix(b".").unwrap_or_default();
    let frac = &frac[..frac.iter().take_while(|c| c.is_ascii_digit()).count()];
    let frac = &frac[..frac.iter().rposition(|&c| c != b'0').map_or(0, |i| i + 1)];
    let sign = if whole.is_empty() && frac.is_empty() {
        0
    } else if s.starts_with(b"-") {
        -1
    } else {
        1
    };
    (sign, whole, frac)
}
fn numeric(a: &[u8], b: &[u8]) -> Ordering {
    let (sa, ia, fa) = decimal(a);
    let (sb, ib, fb) = decimal(b);
    sa.cmp(&sb).then_with(|| {
        let cmp = (ia.len(), ia, fa).cmp(&(ib.len(), ib, fb));
        if sa < 0 {
            cmp.reverse()
        } else {
            cmp
        }
    })
}
// Conversion grammars stop at the first malformed byte. Tie-breaking
// still compares the original, complete records.
fn prefix(bytes: &[u8]) -> &str {
    bytes.utf8_chunks().next().map_or("", |part| part.valid())
}

fn token(bytes: &[u8], mode: char) -> usize {
    if mode == 'M' {
        return if bu_collate::month(prefix(bytes)).is_some() {
            3
        } else {
            0
        };
    }
    let mut i =
        usize::from(bytes.first() == Some(&b'-') || mode == 'g' && bytes.first() == Some(&b'+'));
    if mode == 'g' {
        for literal in [b"infinity".as_slice(), b"inf", b"nan"] {
            if bytes[i..]
                .get(..literal.len())
                .is_some_and(|s| s.eq_ignore_ascii_case(literal))
            {
                return i + literal.len();
            }
        }
    }
    let start = i;
    while bytes.get(i).is_some_and(u8::is_ascii_digit) {
        i += 1;
    }
    if bytes.get(i) == Some(&b'.') {
        i += 1;
        while bytes.get(i).is_some_and(u8::is_ascii_digit) {
            i += 1;
        }
    }
    if i == start || &bytes[start..i] == b"." {
        return 0;
    }
    if mode == 'h' && bytes.get(i).is_some_and(|b| b"kKMGTPEZYRQ".contains(b)) {
        i += 1;
    }
    if mode == 'g' && matches!(bytes.get(i), Some(b'e' | b'E')) {
        let mut j = i + 1;
        if matches!(bytes.get(j), Some(b'+' | b'-')) {
            j += 1;
        }
        while bytes.get(j).is_some_and(u8::is_ascii_digit) {
            j += 1;
            i = j;
        }
    }
    i
}
impl Order {
    pub fn validate(&self) -> io::Result<()> {
        for f in std::iter::once(self.flags).chain(self.keys.iter().filter_map(|k| k.flags)) {
            if let Some(mode @ ('n' | 'g' | 'h')) = f.mode {
                if f.dict || f.print {
                    let flag = if f.dict { 'd' } else { 'i' };
                    return Err(io::Error::other(format!(
                        "options '-{flag}{mode}' are incompatible"
                    )));
                }
            }
        }
        Ok(())
    }
    pub fn explain(&self) {
        let locale = ["LC_ALL", "LC_COLLATE", "LANG"]
            .iter()
            .filter_map(std::env::var_os)
            .find(|s| !s.is_empty());
        match locale.as_deref().and_then(std::ffi::OsStr::to_str) {
            Some(s) if s != "C" && s != "POSIX" => {
                eprintln!(
                    "sort: text ordering performed using {} sorting rules",
                    bu_quote::locale(s)
                )
            }
            _ => eprintln!("sort: text ordering performed using simple byte comparison"),
        }
        let mut numeric = self.keys.is_empty() && matches!(self.flags.mode, Some('n' | 'g' | 'h'));
        for (i, k) in self.keys.iter().enumerate() {
            let f = k.flags.unwrap_or(self.flags);
            if matches!(f.mode, Some('n' | 'g' | 'h')) {
                numeric = true;
                if k.end.as_ref().is_none_or(|e| e.field > k.start.field) {
                    eprintln!("sort: key {} is numeric and spans multiple fields", i + 1);
                }
            } else if self.sep.is_none() && !k.start.trim && !f.blank && k.start.column > 0 {
                eprintln!(
                    "sort: leading blanks are significant in key {}; consider also specifying 'b'",
                    i + 1
                );
            }
        }
        if !self.keys.is_empty() && self.keys.iter().all(|k| k.flags.is_some()) {
            if let Some(m) = self.flags.mode {
                if self.keys.iter().all(|k| k.flags.unwrap().mode != Some(m)) {
                    eprintln!("sort: option '-{m}' is ignored");
                }
            }
        }
        if numeric {
            eprintln!(
                "sort: numbers use {} as a decimal point in this locale",
                bu_quote::locale(".")
            );
        }
    }

    pub fn emit(&self, w: &mut dyn io::Write, line: &[u8], end: u8) -> io::Result<()> {
        if !self.debug {
            w.write_all(line)?;
            return w.write_all(&[end]);
        }
        for &b in line {
            w.write_all(&[if b == b'\t' { b'>' } else { b }])?
        }
        w.write_all(&[end])?;
        let mut mark = |r: std::ops::Range<usize>| -> io::Result<()> {
            w.write_all(&vec![b' '; r.start])?;
            if r.is_empty() {
                w.write_all(b"^ no match for key")?
            } else {
                w.write_all(&vec![b'_'; r.len()])?
            }
            w.write_all(&[end])
        };
        let mut annotate = |mut span: std::ops::Range<usize>, flags: Flags| {
            if let Some(mode @ ('n' | 'g' | 'h' | 'M')) = flags.mode {
                span.start = skip(&line[..span.end], span.start);
                span.end = span.start + token(&line[span.clone()], mode);
            }
            mark(span)
        };
        for key in &self.keys {
            let f = key.flags.unwrap_or(self.flags);
            annotate(key.range(line, self.sep, f), f)?
        }
        let implicit = self.keys.is_empty() && (self.flags.mode.is_some() || self.flags.blank);
        if implicit {
            annotate(
                (if self.flags.blank { skip(line, 0) } else { 0 })..line.len(),
                self.flags,
            )?;
        }
        if self.keys.is_empty() && !implicit || !(self.stable || self.unique) {
            mark(0..line.len())?
        }
        Ok(())
    }
    pub fn random(&self) -> bool {
        self.flags.mode == Some('R')
            || self
                .keys
                .iter()
                .any(|k| k.flags.is_some_and(|f| f.mode == Some('R')))
    }
    fn compare(&self, a: &[u8], b: &[u8], f: Flags) -> Ordering {
        let (a, b) = (f.clean(a), f.clean(b));
        let cmp = match f.mode {
            None => a.cmp(&b),
            Some('n') => numeric(&a, &b),
            Some('R') => {
                let hash = |v: &[u8]| {
                    let mut h = std::hash::DefaultHasher::new();
                    std::hash::Hasher::write(&mut h, &self.seed);
                    std::hash::Hasher::write(&mut h, v);
                    std::hash::Hasher::finish(&h)
                };
                hash(&a).cmp(&hash(&b)).then_with(|| a.cmp(&b))
            }
            Some('V') => bu_collate::version_bytes(&a, &b),
            Some(mode) => {
                let (x, y) = (prefix(&a), prefix(&b));
                match mode {
                    'h' => bu_collate::human_numeric(x, y),
                    'g' => bu_collate::general_numeric(x, y),
                    'M' => bu_collate::month(x).cmp(&bu_collate::month(y)),
                    _ => unreachable!(),
                }
            }
        };
        if f.reverse {
            cmp.reverse()
        } else {
            cmp
        }
    }
    pub fn cmp(&self, a: &[u8], b: &[u8]) -> Ordering {
        let cmp = if self.keys.is_empty() {
            let trim = |s: &[u8]| if self.flags.blank { skip(s, 0) } else { 0 };
            self.compare(&a[trim(a)..], &b[trim(b)..], self.flags)
        } else {
            self.keys
                .iter()
                .map(|key| {
                    let f = key.flags.unwrap_or(self.flags);
                    self.compare(
                        &a[key.range(a, self.sep, f)],
                        &b[key.range(b, self.sep, f)],
                        f,
                    )
                })
                .find(|o| !o.is_eq())
                .unwrap_or(Ordering::Equal)
        };
        if self.stable || self.unique || !cmp.is_eq() {
            cmp
        } else if self.flags.reverse {
            b.cmp(a)
        } else {
            a.cmp(b)
        }
    }
}
