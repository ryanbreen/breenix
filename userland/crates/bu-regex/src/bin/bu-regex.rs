//! Suite adapter only. The manifest supplies grep -o records or a single
//! sed substitution whose replacement contains literals and numbered groups.
use bu_regex::{Options, Regex};
use std::io::{self, Read};

fn spec() {
    let ere = |p| Regex::new(p, Options::default()).unwrap();
    // POSIX.1-2024 XBD 9.1 and 9.4.6.
    assert_eq!(ere(".*?c").find("abc abc").unwrap(), Some(0..3));
    assert_eq!(
        ere("(.*?).*").captures("abcdef").unwrap().unwrap()[1],
        Some(0..0)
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

fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let flags = &args[0];
    match flags.as_str() {
        "spec" => return spec(),
        "pathological" => return pathological(),
        _ => {}
    }
    let mut text = String::new();
    io::stdin().read_to_string(&mut text).unwrap();
    if args[1] == "-n" {
        let mut fields = args[2].split('/');
        assert_eq!(fields.next(), Some("s"));
        let re = Regex::new(fields.next().unwrap(), Options::default()).unwrap();
        let replacement = fields.next().unwrap();
        assert_eq!(fields.next(), Some("p"));
        for line in text.split_terminator('\n') {
            if let Some(groups) = re.gnu_captures_at(line, 0).unwrap() {
                let whole = groups[0].clone().unwrap();
                print!("{}", &line[..whole.start]);
                let mut chars = replacement.chars();
                while let Some(c) = chars.next() {
                    if c == '\\' {
                        let n = chars.next().unwrap().to_digit(10).unwrap() as usize;
                        if let Some(span) = groups[n].clone() {
                            print!("{}", &line[span]);
                        }
                    } else {
                        print!("{c}");
                    }
                }
                println!("{}", &line[whole.end..]);
            }
        }
        return;
    }
    let delimiter = if flags.contains('z') { '\0' } else { '\n' };
    let re = Regex::new(
        &args[1],
        Options {
            extended: flags.contains('E'),
            icase: flags.contains('i'),
            newline: false,
        },
    )
    .unwrap();
    let mut found = false;
    for record in text.split_terminator(delimiter) {
        let mut from = 0;
        while let Some(span) = re.find_at(record, from).unwrap() {
            found = true;
            if span.is_empty() {
                let Some(c) = record[span.end..].chars().next() else {
                    break;
                };
                from = span.end + c.len_utf8();
            } else {
                from = span.end;
                print!("{}{delimiter}", &record[span]);
            }
        }
    }
    if !found {
        std::process::exit(1);
    }
}
