//! The programs a desktop session starts after bwm: `/etc/session-autostart`,
//! or the user's own `~/.config/breenix/autostart`, which replaces it.
//!
//! One program per line: an absolute path, then its arguments, separated by spaces
//! or tabs. Blank lines and lines whose first non-blank character is `#` are
//! comments. A line naming a relative path is reported and skipped; the file is
//! not a shell script, so no word is expanded or unquoted.

/// One line's command, or why it is skipped.
#[derive(Debug, PartialEq, Eq)]
pub enum Line {
    Command(Vec<Vec<u8>>),
    Skipped { line: usize, why: &'static str },
}

/// The commands in `text`, in order, with each line that cannot be one.
pub fn parse(text: &[u8]) -> Vec<Line> {
    text.split(|&b| b == b'\n').enumerate().filter_map(|(at, line)| {
        let words: Vec<Vec<u8>> = line.split(|&b| b == b' ' || b == b'\t' || b == b'\r')
            .filter(|word| !word.is_empty()).map(<[u8]>::to_vec).collect();
        let first = words.first()?;
        if first.starts_with(b"#") {
            return None;
        }
        if !first.starts_with(b"/") {
            return Some(Line::Skipped { line: at + 1, why: "the program is not an absolute path" });
        }
        if words.iter().any(|word| word.contains(&0)) {
            return Some(Line::Skipped { line: at + 1, why: "a word holds a NUL byte" });
        }
        Some(Line::Command(words))
    }).collect()
}
