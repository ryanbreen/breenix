use super::{
    categories::{FOLDS, RUNS},
    Category,
};

fn category(c: char) -> Option<Category> {
    let n = c as u32;
    let i = RUNS.partition_point(|&(_, end, _)| end < n);
    RUNS.get(i)
        .filter(|&&(start, _, _)| start <= n)
        .map(|r| r.2)
}
pub fn word(c: char) -> bool {
    matches!(
        category(c),
        Some(Category::L | Category::N | Category::Digit | Category::Mark | Category::Connector)
    )
}
pub fn vertical(c: char) -> bool {
    matches!(c, '\n'..='\r' | '\u{85}' | '\u{2028}' | '\u{2029}')
}
fn horizontal(c: char) -> bool {
    c == '\u{180e}' || c.is_whitespace() && !vertical(c)
}

pub fn equal(a: char, b: char, fold: bool) -> bool {
    a == b || fold && folded_in(b, a, a)
}

// Follow the simple-fold cycle so a range can contain any equivalent,
// even when neither endpoint is the canonical folded character.
fn folded_in(c: char, lo: char, hi: char) -> bool {
    let mut n = c as u32;
    while let Ok(i) = FOLDS.binary_search_by_key(&n, |pair| pair.0) {
        n = FOLDS[i].1;
        if n == c as u32 {
            break;
        }
        if (lo as u32..=hi as u32).contains(&n) {
            return true;
        }
    }
    false
}

pub struct Set {
    pub parts: Vec<Part>,
    pub inverted: bool,
    pub fold: bool,
}
pub enum Part {
    Literal(char),
    Range(char, char),
    Kind(char),
    Posix(String, bool),
}
impl Set {
    pub fn matches(&self, c: char) -> bool {
        self.inverted
            != self.parts.iter().any(|part| match *part {
                Part::Literal(a) => equal(a, c, self.fold),
                Part::Range(a, b) => (a..=b).contains(&c) || self.fold && folded_in(c, a, b),
                Part::Kind(k) => {
                    k.is_ascii_uppercase()
                        != match k.to_ascii_lowercase() {
                            'd' => c.is_ascii_digit(),
                            'w' => word(c),
                            's' => c.is_whitespace(),
                            'h' => horizontal(c),
                            'v' => vertical(c),
                            '.' => true,
                            'n' => c != '\n',
                            _ => unreachable!(),
                        }
                }
                Part::Posix(ref name, neg) => neg != posix(name, c, self.fold).unwrap(),
            })
    }
}
pub fn posix(name: &str, c: char, fold: bool) -> Option<bool> {
    let alnum = matches!(
        category(c),
        Some(Category::L | Category::N | Category::Digit)
    );
    Some(match name {
        // The grep -P alpha capture excludes non-ASCII letters.
        "alpha" => c.is_ascii_alphabetic(),
        "alnum" => alnum,
        "ascii" => c.is_ascii(),
        "blank" => horizontal(c),
        "cntrl" => c.is_control(),
        "digit" => matches!(category(c), Some(Category::Digit)),
        "graph" => !c.is_control() && !c.is_whitespace(),
        "print" => !c.is_control() && !vertical(c),
        "lower" => c.is_lowercase() || fold && c.is_uppercase(),
        "upper" => c.is_uppercase() || fold && c.is_lowercase(),
        "space" => c.is_whitespace(),
        "word" => word(c),
        "punct" => matches!(category(c), Some(Category::Punct | Category::Connector)),
        "xdigit" => c.is_ascii_hexdigit(),
        _ => return None,
    })
}
