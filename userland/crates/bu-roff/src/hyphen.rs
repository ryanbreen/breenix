//! Dividing English words with the hyph-en-us patterns, as F. M. Liang's
//! method ("Word Hy-phen-a-tion by Com-put-er", 1983) uses them.
use std::{collections::HashMap, sync::OnceLock};

const DATA: &str = include_str!("../data/hyph-en-us.txt");

/// The fewest letters before and after a hyphen.
const LEFT: usize = 2;
const RIGHT: usize = 3;

#[derive(Default)]
struct Patterns {
    /// Letters, with `.` for a word's edge, and the priority of a break
    /// before each one and after the last.
    patterns: HashMap<Vec<u8>, Vec<u8>>,
    exceptions: HashMap<String, Vec<usize>>,
    longest: usize,
}

/// The letters of a word written with hyphens, and where those stood.
pub(crate) fn marked(word: &str) -> (String, Vec<usize>) {
    let mut letters = String::new();
    let mut positions = Vec::new();
    for c in word.chars() {
        if c == '-' {
            positions.push(letters.len());
        } else {
            letters.push(c.to_ascii_lowercase());
        }
    }
    (letters, positions)
}

fn patterns() -> &'static Patterns {
    static PATTERNS: OnceLock<Patterns> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        let mut all = Patterns::default();
        for line in DATA.lines().filter(|l| !l.starts_with('%')) {
            if let Some(line) = line.strip_prefix('=') {
                let (letters, positions) = marked(line);
                all.exceptions.insert(letters, positions);
                continue;
            }
            let mut letters = Vec::new();
            let mut values = vec![0];
            for b in line.bytes() {
                if b.is_ascii_digit() {
                    *values.last_mut().unwrap() = b - b'0';
                } else {
                    letters.push(b);
                    values.push(0);
                }
            }
            all.longest = all.longest.max(letters.len());
            all.patterns.insert(letters, values);
        }
        all
    })
}

fn once(word: &str) -> Vec<usize> {
    let all = patterns();
    if let Some(positions) = all.exceptions.get(word) {
        return positions.clone();
    }
    let edged = format!(".{word}.").into_bytes();
    let mut best = vec![0; edged.len() + 1];
    for start in 0..edged.len() {
        for end in start + 1..=edged.len().min(start + all.longest) {
            if let Some(values) = all.patterns.get(&edged[start..end]) {
                for (slot, &value) in best[start..].iter_mut().zip(values) {
                    *slot = value.max(*slot);
                }
            }
        }
    }
    (LEFT..(word.len() + 1).saturating_sub(RIGHT))
        .filter(|&i| best[i + 1] % 2 == 1)
        .collect()
}

/// Where a word of lower-case ASCII letters may be divided. What follows the
/// last division is tried again as a word of its own, which the reference's
/// line breaks show it doing.
pub(crate) fn divide(word: &str) -> Vec<usize> {
    let mut positions = Vec::new();
    let mut from = 0;
    loop {
        let found = once(&word[from..]);
        let Some(&last) = found.last() else {
            return positions;
        };
        positions.extend(found.iter().map(|p| p + from));
        from += last;
    }
}
