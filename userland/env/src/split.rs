//! The -S language has its own quoting rules. It never invokes a shell.
use std::env;
use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::{OsStrExt, OsStringExt};

pub fn words(input: &OsStr) -> Result<Vec<OsString>, String> {
    let mut args = Vec::new();
    let mut word = None::<Vec<u8>>;
    let mut quote = None;
    let mut chars = input.as_bytes().iter().copied().peekable();
    while let Some(c) = chars.next() {
        let literal = match c {
            b'#' if quote.is_none() && word.is_none() => break,
            b'\'' | b'"' if quote == Some(c) => {
                quote = None;
                continue;
            }
            b'\'' | b'"' if quote.is_none() => {
                quote = Some(c);
                word.get_or_insert_default();
                continue;
            }
            c if quote.is_none() && (c.is_ascii_whitespace() || c == b'\x0b') => {
                if let Some(value) = word.take() {
                    args.push(OsString::from_vec(value));
                }
                continue;
            }
            b'\\' if quote == Some(b'\'') && !matches!(chars.peek(), Some(b'\\' | b'\'')) => b'\\',
            b'\\' => match chars.next() {
                Some(c @ (b'\\' | b'\'' | b'"' | b'#' | b'$')) => c,
                Some(b'_') if quote.is_none() => {
                    if let Some(value) = word.take() {
                        args.push(OsString::from_vec(value));
                    }
                    continue;
                }
                Some(b'_') => b' ',
                Some(b'c') if quote.is_none() => break,
                Some(b'c') => return Err("'\\c' must not appear in double-quoted -S string".into()),
                Some(b'f') => b'\x0c',
                Some(b'n') => b'\n',
                Some(b'r') => b'\r',
                Some(b't') => b'\t',
                Some(b'v') => b'\x0b',
                Some(c) => return Err(format!("invalid sequence '\\{}' in -S", char::from(c))),
                None => return Err("invalid backslash at end of string in -S".into()),
            },
            b'$' if quote != Some(b'\'') => {
                let start = input.len() - chars.len() - 1;
                let invalid = || {
                    format!(
                        "only ${{VARNAME}} expansion is supported, error at: {}",
                        input.as_bytes()[start..].escape_ascii()
                    )
                };
                let mut name = String::new();
                if chars.next() != Some(b'{') {
                    return Err(invalid());
                }
                loop {
                    match chars.next() {
                        Some(b'}') if !name.is_empty() => break,
                        Some(c)
                            if c == b'_'
                                || c.is_ascii_alphabetic()
                                || !name.is_empty() && c.is_ascii_digit() =>
                        {
                            name.push(char::from(c))
                        }
                        _ => return Err(invalid()),
                    }
                }
                if let Some(value) = env::var_os(name) {
                    word.get_or_insert_default()
                        .extend_from_slice(value.as_bytes());
                }
                continue;
            }
            _ => c,
        };
        word.get_or_insert_default().push(literal);
    }
    if quote.is_some() {
        return Err("no terminating quote in -S string".into());
    }
    if let Some(value) = word {
        args.push(OsString::from_vec(value));
    }
    Ok(args)
}
