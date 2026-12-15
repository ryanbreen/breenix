//! The -S language has its own quoting rules. It never invokes a shell.
use std::env;

pub fn words(input: &str) -> Result<Vec<String>, String> {
    let mut args = Vec::new();
    let mut word = None::<String>;
    let mut quote = None;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        let literal = match c {
            '#' if quote.is_none() && word.is_none() => break,
            '\'' | '"' if quote == Some(c) => {
                quote = None;
                continue;
            }
            '\'' | '"' if quote.is_none() => {
                quote = Some(c);
                word.get_or_insert_default();
                continue;
            }
            c if quote.is_none() && (c.is_ascii_whitespace() || c == '\x0b') => {
                if let Some(value) = word.take() {
                    args.push(value);
                }
                continue;
            }
            '\\' if quote == Some('\'') && !matches!(chars.peek(), Some('\\' | '\'')) => '\\',
            '\\' => match chars.next() {
                Some(c @ ('\\' | '\'' | '"' | '#' | '$')) => c,
                Some('_') if quote.is_none() => {
                    if let Some(value) = word.take() {
                        args.push(value);
                    }
                    continue;
                }
                Some('_') => ' ',
                Some('c') if quote.is_none() => break,
                Some('c') => return Err("'\\c' must not appear in double-quoted -S string".into()),
                Some('f') => '\x0c',
                Some('n') => '\n',
                Some('r') => '\r',
                Some('t') => '\t',
                Some('v') => '\x0b',
                Some(c) => return Err(format!("invalid sequence '\\{c}' in -S")),
                None => return Err("invalid backslash at end of string in -S".into()),
            },
            '$' if quote != Some('\'') => {
                let mut name = String::new();
                if chars.next() != Some('{') {
                    return Err("only ${VARNAME} expansion is supported".into());
                }
                loop {
                    match chars.next() {
                        Some('}') if !name.is_empty() => break,
                        Some(c)
                            if c == '_'
                                || c.is_ascii_alphabetic()
                                || !name.is_empty() && c.is_ascii_digit() =>
                        {
                            name.push(c)
                        }
                        _ => return Err("only ${VARNAME} expansion is supported".into()),
                    }
                }
                if let Ok(value) = env::var(name) {
                    word.get_or_insert_default().push_str(&value);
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
        args.push(value);
    }
    Ok(args)
}
