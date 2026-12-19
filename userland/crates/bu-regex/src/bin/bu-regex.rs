//! Suite adapter only. The manifest supplies grep -o records or a single
//! sed substitution whose replacement contains literals and numbered groups.
#![forbid(unsafe_code)]
use bu_bytes::ByteSlice;
use bu_regex::{Error, Options, Regex};
use std::io::{self, Read, Write};

fn spec() {
    let ere = |p| Regex::new(p, Options::default()).unwrap();
    // GNU stacked quantifiers and POSIX subexpression priority.
    assert_eq!(ere(".*?c").find("abc abc").unwrap(), Some(0..7));
    assert_eq!(
        ere("(.*?).*").captures("abcdef").unwrap().unwrap()[1],
        Some(0..6)
    );
    assert_eq!(
        ere("(wee|week)(knights|nights)")
            .captures("weeknights")
            .unwrap()
            .unwrap()[1],
        Some(0..4)
    );
    // regex(7), subexpression priority and empty participation.
    let caps = ere("(a*)*").captures("bc").unwrap().unwrap();
    assert_eq!(caps, [Some(0..0), Some(0..0)]);
    let caps = ere("(.*).*").captures("abc").unwrap().unwrap();
    assert_eq!(caps[1], Some(0..3));
    assert_eq!(ere("bb*").find("abbbc").unwrap(), Some(1..4));
    let lines = Options {
        newline: true,
        ..Options::default()
    };
    assert_eq!(
        Regex::new("^a[^z]*$", lines)
            .unwrap()
            .find("b\na\0b\nc")
            .unwrap(),
        Some(2..5)
    );
    assert_eq!(
        Regex::new("a.b", lines).unwrap().find("a\nb").unwrap(),
        None
    );
    assert_eq!(ere("a\0.").find("a\0é").unwrap(), Some(0..4));
    assert_eq!(
        ere(r"\b[[:alpha:]]+").find_at("éβ 猫", 2).unwrap(),
        Some(5..8)
    );
    let insensitive = Options {
        icase: true,
        ..Options::default()
    };
    assert_eq!(
        Regex::new(r"([[=é=]])\1", insensitive)
            .unwrap()
            .find("Éé")
            .unwrap(),
        Some(0..4)
    );
    assert_eq!(
        ere("([ab]*)b").captures("abb").unwrap().unwrap()[1],
        Some(0..2)
    );
    for p in [
        r"\1",
        r"(a\1)",
        "(",
        "a{3,2}",
        "[b-a]",
        "[a-b-c]",
        "[[:bad:]]",
        "[[.ch.]]",
        "[[=x=]-z]",
        "[a-[:alpha:]]",
        "\\",
    ] {
        assert!(Regex::new(p, Options::default()).is_err(), "{p}");
    }
}

fn pathological() {
    let re = Regex::new("(a|aa)*b", Options::default()).unwrap();
    let mut text = "a".repeat(50_000);
    assert_eq!(re.find(&text).unwrap(), None);
    // A zero upper bound removes the only reference from the program.
    let erased = Regex::new(r"(a|aa)*\1{0}b", Options::default()).unwrap();
    assert_eq!(erased.find(&text).unwrap(), None);
    text.push('b');
    assert_eq!(re.find(&text).unwrap(), Some(0..text.len()));
    let pattern = format!("({}){}", "a?".repeat(40), "a".repeat(40));
    assert_eq!(
        Regex::new(&pattern, Options::default())
            .unwrap()
            .captures(&"a".repeat(40))
            .unwrap()
            .unwrap(),
        [Some(0..40), Some(0..0)]
    );
}

fn long_records(case: &str) {
    let check = |pattern, text: String, expected| {
        let re = Regex::new(pattern, Options::default()).unwrap();
        let result = re.find(&text);
        assert_eq!(result, Ok(expected));
    };
    match case {
        "statements" => {
            for size in [4002, 8004, 16008] {
                let mut line = String::new();
                for i in 0..size / 14 {
                    line.push_str(&format!("var x=y({i:04});"));
                }
                line.push_str(&" ".repeat(size - line.len()));
                check(r"(.+);\1;", line, None);
            }
            check(r"(.+);\1;", "x;ab;ab;".into(), Some(2..8));
        }
        "tail" => check(
            r"(.)\1.*",
            format!("aa{}", "xy".repeat(150_000)),
            Some(0..300_002),
        ),
        "single" => {
            check(r"(a*)\1c", "a".repeat(4000), None);
            let re = Regex::new(r"(a*)\1c", Options::default()).unwrap();
            let text = format!("c{}", "a".repeat(2000));
            assert_eq!(re.find(&text), Ok(Some(0..1)));
            assert_eq!(re.find_at(&text, 1), Ok(None));
        }
        "double" => check(r"(a*)(a*)\1c", "a".repeat(2000), None),
        _ => unreachable!(),
    }
}

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let flags = &args[0];
    match flags.as_str() {
        "statements" | "tail" | "single" | "double" => return long_records(flags),
        "spec" => return spec(),
        "pathological" => return pathological(),
        _ => {}
    }
    let mut text = Vec::new();
    io::stdin().read_to_end(&mut text).unwrap();
    if args[1] == "-n" {
        let mut fields = args[2].split('/');
        assert_eq!(fields.next(), Some("s"));
        let re = match Regex::new(
            fields.next().unwrap(),
            Options {
                sed: true,
                ..Options::default()
            },
        ) {
            Ok(re) => re,
            Err(err @ (Error::Bounds | Error::Brace)) => {
                let message = if err == Error::Brace {
                    r"Unmatched \{"
                } else {
                    r"Invalid content of \{\}"
                };
                eprintln!(
                    "bu-regex: -e expression #1, char {}: {message}",
                    args[2].chars().count()
                );
                std::process::exit(1);
            }
            Err(e) => panic!("{e}"),
        };
        let replacement = fields.next().unwrap();
        assert_eq!(fields.next(), Some("p"));
        let mut out = io::stdout().lock();
        for chunk in text.split_inclusive(|&b| b == b'\n') {
            let line = chunk.strip_suffix(b"\n").unwrap_or(chunk);
            if let Some(groups) = re.gnu_captures_at_bytes(line, 0).unwrap() {
                let whole = groups[0].clone().unwrap();
                out.write_all(&line[..whole.start]).unwrap();
                let mut chars = replacement.chars();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        let n = chars.next().unwrap().to_digit(10).unwrap() as usize;
                        if let Some(span) = groups[n].clone() {
                            out.write_all(&line[span]).unwrap();
                        }
                    } else {
                        write!(out, "{c}").unwrap();
                    }
                }
                out.write_all(&line[whole.end..]).unwrap();
                out.write_all(b"\n").unwrap();
            }
        }
        return;
    }
    let delimiter = if flags.contains('z') { b'\0' } else { b'\n' };
    let mut out = io::stdout().lock();
    let re = Regex::new(
        &args[1],
        Options {
            extended: flags.contains('E'),
            icase: flags.contains('i'),
            ..Options::default()
        },
    )
    .unwrap();
    let mut found = false;
    for chunk in text.split_inclusive(|&b| b == delimiter) {
        let record = chunk.strip_suffix(&[delimiter]).unwrap_or(chunk);
        let mut from = 0;
        while let Some(span) = re.find_at_bytes(record, from).unwrap() {
            found = true;
            if span.is_empty() {
                let Some(c) = record[span.end..].units().next() else {
                    break;
                };
                from = span.end + c.width();
            } else {
                from = span.end;
                out.write_all(&record[span]).unwrap();
                out.write_all(&[delimiter]).unwrap();
            }
        }
    }
    if !found {
        std::process::exit(1);
    }
}
