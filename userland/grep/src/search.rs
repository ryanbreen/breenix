use crate::options::Options;
use std::ops::Range;

enum Pattern {
    Literal(String),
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
        s: &str,
        from: usize,
        edges: (bool, bool),
    ) -> Result<Option<Range<usize>>, String> {
        match self {
            Self::Literal(p) => Ok(s[from..].find(p).map(|at| from + at..from + at + p.len())),
            Self::Posix(re) => re.find_in_chunk(s, from, edges).map_err(diagnostic),
            Self::Perl(re) => re.find_in_chunk(s, from, edges).map_err(|e| e.to_string()),
        }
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

impl Search {
    pub fn new(o: &Options) -> Result<Self, String> {
        if o.mode == 'P' && o.patterns.len() > 1 {
            return Err("the -P option only supports a single pattern".into());
        }
        let mut patterns = Vec::new();
        for p in &o.patterns {
            patterns.push(match o.mode {
                'F' if !o.fold => Pattern::Literal(p.clone()),
                'P' => {
                    let mut expr = if o.exact {
                        format!(r"\A(?:{p})\z")
                    } else if o.word {
                        format!(r"(?<!\w)(?:{p})(?!\w)")
                    } else {
                        p.clone()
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
                        &escaped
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
        s: &str,
        mut pos: usize,
        edges: (bool, bool),
    ) -> Result<Option<Range<usize>>, String> {
        loop {
            let mut best: Option<Range<usize>> = None;
            for p in &self.patterns {
                if let Some(mut r) = p.find(s, pos, edges)? {
                    if self.exact && (r.start != 0 || r.end != s.len()) {
                        continue;
                    }
                    // A shorter alternative at the same start can still end at a word boundary.
                    if self.word && s[r.end..].starts_with(word) && matches!(p, Pattern::Posix(_)) {
                        for (end, c) in s[r.clone()].char_indices().rev() {
                            if !word(c) {
                                let end = r.start + end;
                                if let Some(short) = p.find(&s[..end], r.start, (edges.0, false))? {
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
                            !self.word || !s[hit.end..].starts_with(word),
                            hit.end,
                        )
                    };
                    if best.as_ref().is_none_or(|b| rank(&r) > rank(b)) {
                        best = Some(r)
                    }
                }
            }
            let Some(r) = best else { return Ok(None) };
            if !self.word || (!s[..r.start].ends_with(word) && !s[r.end..].starts_with(word)) {
                return Ok(Some(r));
            }
            let Some(c) = s[r.start..].chars().next() else {
                return Ok(None);
            };
            pos = r.start + c.len_utf8();
        }
    }

    // None means no selection candidate. An empty vector can still mean a
    // successful zero-width match, which counts but never emits an -o row.
    pub fn spans(&self, bytes: &[u8], all: bool) -> Result<Option<Vec<Range<usize>>>, String> {
        if self.exact && std::str::from_utf8(bytes).is_err() {
            return Ok(None);
        }
        let mut spans = None;
        let mut base = 0;
        for chunk in bytes.utf8_chunks() {
            let s = chunk.valid();
            let mut pos = 0;
            while let Some(r) = self.next(s, pos, (base == 0, base + s.len() == bytes.len()))? {
                let hits = spans.get_or_insert_with(Vec::new);
                if !all {
                    return Ok(spans);
                }
                if !r.is_empty() {
                    hits.push(base + r.start..base + r.end);
                    pos = r.end
                } else if let Some(c) = s[r.end..].chars().next() {
                    pos = r.end + c.len_utf8()
                } else {
                    break;
                }
            }
            base += s.len() + chunk.invalid().len();
        }
        if bytes.is_empty() && self.next("", 0, (true, true))?.is_some() {
            return Ok(Some(Vec::new()));
        }
        Ok(spans)
    }
}
