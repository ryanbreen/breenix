//! Shell shorthand word boundaries, from POSIX XCU 2.2 (quoting).
//! bsh does no shell expansion; quoted scripts are passed literally to sh -c.
pub fn words(line: &str) -> Result<Vec<String>, &'static str> {
    byte_words(line.as_bytes())?
        .into_iter()
        .map(|word| String::from_utf8(word).map_err(|_| "invalid word"))
        .collect()
}

pub fn byte_words(line: &[u8]) -> Result<Vec<Vec<u8>>, &'static str> {
    let mut words = Vec::new();
    let last = scan(line, |word| words.push(word))?;
    if last.quote.is_some() {
        return Err("unterminated quote");
    }
    if last.start < line.len() {
        words.push(last.bytes);
    }
    Ok(words)
}

#[derive(Default)]
pub struct Word {
    pub start: usize,
    pub bytes: Vec<u8>,
    pub quote: Option<u8>,
    /// Raw and decoded offsets of the last opening delimiter in this word.
    pub opening: Option<(usize, usize)>,
}

/// Completion accepts an open quote and needs the raw offset of the final
/// word. Execution consumes the same escapes but requires a closed quote.
pub fn scan(line: &[u8], mut emit: impl FnMut(Vec<u8>)) -> Result<Word, &'static str> {
    let mut word = Word::default();
    let mut at = 0;
    while at < line.len() {
        let b = line[at];
        if b == b'\\' && word.quote != Some(b'\'') {
            at += 1;
            let next = *line.get(at).ok_or("unfinished escape")?;
            if next != b'\n' {
                if word.quote == Some(b'"') && !matches!(next, b'$' | b'\x60' | b'"' | b'\\') {
                    word.bytes.push(b'\\');
                }
                word.bytes.push(next);
            } else if word.start == at - 1 {
                word.start = at + 1;
            }
        } else if word.quote == Some(b) {
            word.quote = None;
            if at + 1 < line.len() {
                word.opening = None;
            }
        } else if word.quote.is_none() && matches!(b, b'\'' | b'"') {
            word.quote = Some(b);
            word.opening = Some((at, word.bytes.len()));
        } else if word.quote.is_none() && b.is_ascii_whitespace() {
            if word.start < at {
                emit(core::mem::take(&mut word.bytes));
            }
            word.start = at + 1;
            word.opening = None;
        } else {
            word.bytes.push(b);
        }
        at += 1;
    }
    Ok(word)
}

/// A JavaScript string literal, preserving shell words byte for byte.
pub fn js_string(word: &str) -> String {
    let mut out = String::from("\"");
    for c in word.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quoted_script_and_empty_arguments() {
        assert_eq!(words(r#"/bin/sh -c 'set -e; printf "%s\n" "$1"' sh 'two words' ''"#).unwrap(),
            ["/bin/sh", "-c", "set -e; printf \"%s\\n\" \"$1\"", "sh", "two words", ""]);
        assert_eq!(words(r#"echo a"b c"'d' e\ f "a\qb""#).unwrap(), ["echo", "ab cd", "e f", "a\\qb"]);
        assert!(words("sh -c 'unfinished").is_err());
        assert!(words("echo \\").is_err());
        assert_eq!(js_string("a\\b\n\""), "\"a\\\\b\\n\\\"\"");
    }
}
