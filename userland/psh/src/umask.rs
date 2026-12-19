//! The `umask` built-in. Its symbolic modes name permissions to allow.
use crate::{
    ast::Bytes,
    builtins::{letters, write_out},
    shell::{Flow, Shell},
};

pub fn run(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (letters, operands) = match letters(shell, args, b"pS", "[-p] [-S] [mode]") {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    // The only way to read the mask is to replace it.
    let current = bu_sys::replace_umask(0o777);
    bu_sys::replace_umask(current);
    let Some(mode) = operands.first() else {
        let mut text = String::new();
        if letters.contains(&b'p') {
            text.push_str("umask ");
        }
        if letters.contains(&b'S') {
            if letters.contains(&b'p') {
                text.push_str("-S ");
            }
            text.push_str(&symbolic(!current));
        } else {
            text.push_str(&format!("{current:04o}"));
        }
        text.push('\n');
        return write_out(shell, b"umask", text.as_bytes());
    };
    let next = if mode.first().is_some_and(u8::is_ascii_digit) {
        let octal = std::str::from_utf8(mode).ok();
        let octal = octal.and_then(|s| u32::from_str_radix(s, 8).ok());
        octal
            .filter(|&m| m <= 0o7777)
            .ok_or_else(|| [b"umask: ", &mode[..], b": octal number out of range"].concat())
    } else {
        apply(mode, !current & 0o777).map(|allowed| !allowed & 0o777)
    };
    match next {
        Ok(mask) => {
            bu_sys::replace_umask(mask & 0o777);
            Ok(0)
        }
        Err(message) => {
            shell.error(&message);
            Ok(1)
        }
    }
}

fn symbolic(allowed: u32) -> String {
    let class = |name: char, shift: u32| {
        let bits = allowed >> shift;
        let letters = [(4, 'r'), (2, 'w'), (1, 'x')];
        let set = letters.into_iter().filter(|(bit, _)| bits & bit != 0);
        format!("{name}={}", set.map(|(_, c)| c).collect::<String>())
    };
    [class('u', 6), class('g', 3), class('o', 0)].join(",")
}

/// Apply `who op permissions` clauses to the allowed permissions.
fn apply(mode: &[u8], mut allowed: u32) -> Result<u32, Bytes> {
    let invalid = |b: Option<&u8>, what: &str| {
        let found = b.map_or(&[][..], std::slice::from_ref);
        Err([
            b"umask: `",
            found,
            format!("': invalid symbolic mode {what}").as_bytes(),
        ]
        .concat())
    };
    for clause in mode.split(|&b| b == b',') {
        let mut who = 0;
        let mut rest = clause;
        while let Some((&b, after)) = rest.split_first() {
            who |= match b {
                b'u' => 0o700,
                b'g' => 0o070,
                b'o' => 0o007,
                b'a' => 0o777,
                _ => break,
            };
            rest = after;
        }
        if who == 0 {
            who = 0o777;
        }
        let Some((&(b'+' | b'-' | b'='), _)) = rest.split_first() else {
            return invalid(rest.first(), "operator");
        };
        while let Some((&operator, after)) = rest.split_first() {
            let before = allowed;
            let mut bits = 0;
            rest = after;
            while let Some((&b, after)) = rest.split_first() {
                bits |= match b {
                    b'r' => 0o444,
                    b'w' => 0o222,
                    b'x' => 0o111,
                    b'X' if before & 0o111 != 0 => 0o111,
                    // These have no meaning for a file mode mask.
                    b'X' | b's' | b't' => 0,
                    b'u' => (before >> 6 & 7) * 0o111,
                    b'g' => (before >> 3 & 7) * 0o111,
                    b'o' => (before & 7) * 0o111,
                    b'+' | b'-' | b'=' => break,
                    _ => return invalid(Some(&b), "character"),
                };
                rest = after;
            }
            bits &= who;
            allowed = match operator {
                b'+' => allowed | bits,
                b'-' => allowed & !bits,
                _ => allowed & !who | bits,
            };
        }
    }
    Ok(allowed)
}
