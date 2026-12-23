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

/// Whether a command line needs the POSIX shell's grammar, which bsh's
/// shorthand lacks: an unquoted operator, expansion, pattern, comment, tilde
/// or leading assignment (XCU 2.2-2.4, 2.6, 2.9.1, 2.13), or `$` or a
/// backquote inside double quotes. Quoting and backslashes follow `scan`.
/// bsh's own `exit` and `logout` keep a line that is one expression, as at
/// the prompt and in `bsh -c`: their argument is ECMAScript, so `exit (37)`
/// exits 37, and an operator inside their parentheses is ECMAScript's:
/// `exit (0 || 37)` exits 37 too. A separator or comment outside parentheses
/// (`exit 0;`, `exit 1 # why`) still sends the line to the POSIX shell, as
/// does `$(`, whose parentheses are the shell's.
pub fn needs_posix_shell(line: &[u8]) -> bool {
    let start = line.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(line.len());
    let builtin = matches!(line[start..].split(|b| b.is_ascii_whitespace()).next(), Some(b"exit" | b"logout"));
    let mut quote = None;
    let mut parens = 0usize;
    let mut word_start = true;
    let mut first_word = true;
    let mut name_so_far = true;
    let mut at = 0;
    while at < line.len() {
        let b = line[at];
        let start = word_start;
        word_start = false;
        match (quote, b) {
            (Some(b'\''), b'\'') | (Some(b'"'), b'"') => quote = None,
            (Some(b'\''), _) => {}
            (_, b'\\') => at += 1,
            (Some(_), b'$' | b'`') if !builtin => return true,
            (Some(_), _) => {}
            (None, b'\'' | b'"') => quote = Some(b),
            (None, b'\n' | b';' | b'&' | b'|') if parens == 0 => return true,
            (None, b'$') if parens == 0 && line.get(at + 1) == Some(&b'(') => return true,
            (None, b'(') if builtin => parens += 1,
            (None, b')') if builtin => parens = parens.saturating_sub(1),
            (None, b' ' | b'\t') => {
                word_start = true;
                first_word &= start;
            }
            (None, b'<' | b'>' | b'(' | b')' | b'$' | b'`' | b'*' | b'?' | b'[') if !builtin => return true,
            (None, b'#') if start && parens == 0 => return true,
            (None, b'~') if start && !builtin => return true,
            (None, b'=') if first_word && name_so_far && !start => return true,
            _ => {}
        }
        if (!b.is_ascii_alphanumeric() && b != b'_') || (start && b.is_ascii_digit()) {
            name_so_far = false;
        }
        at += 1;
    }
    false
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

    #[test]
    fn posix_syntax_goes_to_sh_and_quoted_words_stay_with_bsh() {
        for line in ["echo a; echo b", "mkdir src && cd src", "echo hello > world", "ls | wc -l",
            "echo \"$HOME\"", "echo `id`", "rm *.o", "FOO=1 env", "echo a\necho b", "cd ~/src",
            "true # note", "exit 0;", "exit 1 # why", "logout; echo x", "exit 3 && echo x"] {
            assert!(needs_posix_shell(line.as_bytes()), "{line:?} stays with bsh");
        }
        for line in ["/bin/echo arg arg", "sh -c 'echo a; echo b > c'", "/bin/env '-i' 'RUSTFLAGS=one two'",
            "printf '%s' 'it'\\''s'", "echo a\\;b \\$x", "echo a=b c#d", "/bin/a=b", "exit 23", " exit (37)",
            "logout\t(1 + 2)", "exit (run(\"make\") || run(\"make\", \"test\"))"] {
            assert!(!needs_posix_shell(line.as_bytes()), "{line:?} goes to sh");
        }
    }
}
