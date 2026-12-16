use crate::options::Options;
use std::ops::Range;

enum Pattern {
    Literal(Vec<u8>),
    Posix(bu_regex::Regex),
    Perl(bu_pcre::Regex),
}

fn diagnostic(e: bu_regex::Error) -> String {
    use bu_regex::Error::*;
    match e {
        Bracket => "Unmatched [, [^, [:, [., or [=",
        Parenthesis => r"Unmatched ( or \(",
        Escape => "Trailing backslash",
        Reference => "Invalid back reference",
        Range => "Invalid range end",
        Class => "Invalid character class name",
        Bounds => "Invalid content of \\{\\}",
        Repetition => "Invalid preceding regular expression",
        _ => return e.to_string(),
    }
    .into()
}

impl Pattern {
    fn find(
        &self,
        bytes: &[u8],
        text: Option<&str>,
        from: usize,
        record_end: bool,
    ) -> Result<Option<Range<usize>>, String> {
        if let Self::Literal(p) = self {
            if p.is_empty() {
                return Ok(Some(from..from));
            }
            return Ok(bytes[from..]
                .windows(p.len())
                .position(|w| w == p)
                .map(|at| from + at..from + at + p.len()));
        }
        let find = |s: &str, pos, edges| match self {
            Self::Posix(re) => re.find_in_chunk(s, pos, edges).map_err(diagnostic),
            Self::Perl(re) => re.find_in_chunk(s, pos, edges).map_err(|e| e.to_string()),
            Self::Literal(_) => unreachable!(),
        };
        if let Some(s) = text {
            return find(s, from, (true, record_end));
        }
        let mut base = 0;
        // Keep the original chunk start for anchors and lookbehind.
        for chunk in bytes.utf8_chunks() {
            let s = chunk.valid();
            let end = base + s.len();
            if end >= from {
                let edges = (base == 0, record_end && end == bytes.len());
                let pos = from.saturating_sub(base);
                let hit = find(s, pos, edges)?;
                if let Some(r) = hit {
                    return Ok(Some(base + r.start..base + r.end));
                }
            }
            base = end + chunk.invalid().len();
        }
        Ok(None)
    }
}

pub struct Search {
    patterns: Vec<Pattern>,
    word: bool,
    exact: bool,
}

fn word(c: char) -> bool {
    c == '_' || bu_locale::Class::Alnum.matches(c)
}

fn starts_word(s: &[u8]) -> bool {
    bu_locale::units(&s[..s.len().min(4)])
        .next()
        .is_some_and(|(c, _)| word(c))
}
fn ends_word(s: &[u8]) -> bool {
    bu_locale::units(&s[s.len().saturating_sub(4)..])
        .last()
        .is_some_and(|(c, _)| word(c))
}
fn advance(s: &[u8], pos: usize) -> Option<usize> {
    bu_locale::units(&s[pos..s.len().min(pos + 4)])
        .next()
        .map(|(_, b)| pos + b.len())
}

impl Search {
    pub fn new(o: &Options) -> Result<Self, String> {
        if o.mode == 'P' && o.patterns.len() > 1 {
            return Err("the -P option only supports a single pattern".into());
        }
        let mut patterns = Vec::new();
        for raw in &o.patterns {
            let text = std::str::from_utf8(raw);
            if !o.fold
                && (o.mode == 'F'
                    || (text.is_err()
                        && o.mode != 'P'
                        && !raw.iter().any(|b| br"\.^$[](){}*+?|".contains(b))))
            {
                patterns.push(Pattern::Literal(raw.clone()));
                continue;
            }
            let p = text.map_err(|_| "invalid UTF-8 in regular expression")?;
            patterns.push(match o.mode {
                'P' => {
                    let mut expr = if o.exact {
                        format!(r"\A(?:{p})\z")
                    } else if o.word {
                        format!(r"(?<!\w)(?:{p})(?!\w)")
                    } else {
                        p.to_owned()
                    };
                    if o.fold {
                        expr.insert_str(0, "(?i)")
                    }
                    Pattern::Perl(bu_pcre::Regex::new(&expr).map_err(|e| e.to_string())?)
                }
                _ => {
                    let mut escaped = String::new();
                    let expr = if o.mode == 'F' {
                        for c in p.chars() {
                            if r"\.^$[](){}*+?|".contains(c) {
                                escaped.push('\\')
                            }
                            escaped.push(c)
                        }
                        escaped.as_str()
                    } else {
                        p
                    };
                    Pattern::Posix(
                        bu_regex::Regex::new(
                            expr,
                            bu_regex::Options {
                                extended: matches!(o.mode, 'E' | 'F'),
                                icase: o.fold,
                                ..Default::default()
                            },
                        )
                        .map_err(diagnostic)?,
                    )
                }
            })
        }
        Ok(Self {
            patterns,
            word: o.word && !o.exact && o.mode != 'P',
            exact: o.exact && o.mode != 'P',
        })
    }

    fn next(
        &self,
        s: &[u8],
        text: Option<&str>,
        mut pos: usize,
    ) -> Result<Option<Range<usize>>, String> {
        loop {
            let mut best: Option<Range<usize>> = None;
            for p in &self.patterns {
                if let Some(mut r) = p.find(s, text, pos, true)? {
                    if self.exact && (r.start != 0 || r.end != s.len()) {
                        continue;
                    }
                    // A shorter alternative at the same start can still end at a word boundary.
                    if self.word && starts_word(&s[r.end..]) && matches!(p, Pattern::Posix(_)) {
                        for (end, c) in std::str::from_utf8(&s[r.clone()])
                            .expect("valid regex span")
                            .char_indices()
                            .rev()
                        {
                            if !word(c) {
                                let end = r.start + end;
                                if let Some(short) =
                                    p.find(&s[..end], text.map(|t| &t[..end]), r.start, false)?
                                {
                                    if short == (r.start..end) {
                                        r = short;
                                        break;
                                    }
                                }
                            }
                        }
                    }
                    // At a common start, prefer a valid boundary, then length.
                    let rank = |hit: &Range<usize>| {
                        (
                            std::cmp::Reverse(hit.start),
                            !self.word || !starts_word(&s[hit.end..]),
                            hit.end,
                        )
                    };
                    if best.as_ref().is_none_or(|b| rank(&r) > rank(b)) {
                        best = Some(r)
                    }
                }
            }
            let Some(r) = best else { return Ok(None) };
            if !self.word || (!ends_word(&s[..r.start]) && !starts_word(&s[r.end..])) {
                return Ok(Some(r));
            }
            let Some(next) = advance(s, r.start) else {
                return Ok(None);
            };
            pos = next;
        }
    }

    // None means no selection candidate. An empty vector can still mean a
    // successful zero-width match, which counts but never emits an -o row.
    pub fn spans(&self, bytes: &[u8], all: bool) -> Result<Option<Vec<Range<usize>>>, String> {
        let mut spans = None;
        let mut pos = 0;
        let text = std::str::from_utf8(bytes).ok();
        while let Some(r) = self.next(bytes, text, pos)? {
            let hits = spans.get_or_insert_with(Vec::new);
            if !all {
                break;
            }
            if !r.is_empty() {
                pos = r.end;
                hits.push(r);
            } else if let Some(next) = advance(bytes, r.end) {
                pos = next;
            } else {
                break;
            }
        }
        Ok(spans)
    }
}
