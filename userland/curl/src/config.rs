//! Options from a file (-K), and the file read before the command line.
use super::split;
use std::{
    ffi::OsString,
    io::{self, Read},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
};

/// The first startup file that exists.
pub(crate) fn startup() -> Option<OsString> {
    let places = [
        ("CURL_HOME", ".curlrc"),
        ("XDG_CONFIG_HOME", "curlrc"),
        ("HOME", ".curlrc"),
        ("HOME", ".config/curlrc"),
    ];
    places
        .iter()
        .filter_map(|(variable, file)| Some(PathBuf::from(std::env::var_os(variable)?).join(file)))
        .find(|path| path.is_file())
        .map(PathBuf::into_os_string)
}

/// The arguments that a file, or standard input for "-", stands for.
pub(crate) fn read(name: &std::ffi::OsStr) -> io::Result<Vec<OsString>> {
    let mut text = Vec::new();
    if name == "-" {
        io::stdin().read_to_end(&mut text)?;
    } else {
        text = std::fs::read(Path::new(name))?;
    }
    Ok(text.split(|b| *b == b'\n').flat_map(arguments).collect())
}

/// One option per line: `-o file`, `--output file`, `output = file`, or
/// `output: "file"`. A name and its value become one word, so a value for an
/// option that takes none is an error and not a URL.
fn arguments(line: &[u8]) -> Vec<OsString> {
    let line = line.trim_ascii();
    if line.is_empty() || line.starts_with(b"#") {
        return Vec::new();
    }
    let dashed = line.starts_with(b"-");
    let ends = |b: &u8| b.is_ascii_whitespace() || !dashed && matches!(b, b'=' | b':');
    let end = line.iter().position(ends).unwrap_or(line.len());
    let (name, rest) = line.split_at(end);
    let mut rest = rest.trim_ascii_start();
    if !dashed {
        let bare = rest.strip_prefix(b"=").or(rest.strip_prefix(b":"));
        rest = bare.unwrap_or(rest).trim_ascii_start();
    }
    let given = !rest.is_empty();
    let value = value(rest);
    let long = !dashed || name.starts_with(b"--");
    let mut word = if dashed { Vec::new() } else { b"--".to_vec() };
    word.extend(name);
    if long && given {
        word.push(b'=');
    }
    let mut words = Vec::new();
    if !long && given && value.is_empty() {
        words.push(Vec::new());
    }
    word.extend(value);
    words.insert(0, word);
    words.into_iter().map(OsString::from_vec).collect()
}

/// A quoted value, or the text up to the next space.
fn value(text: &[u8]) -> Vec<u8> {
    let Some(mut quoted) = text.strip_prefix(b"\"") else {
        let end = text.iter().position(u8::is_ascii_whitespace);
        return text[..end.unwrap_or(text.len())].to_vec();
    };
    let mut out = Vec::new();
    while let Some((&byte, rest)) = quoted.split_first() {
        quoted = rest;
        match (byte, rest.split_first()) {
            (b'"', _) => break,
            (b'\\', Some((&next, rest))) => {
                quoted = rest;
                out.push(match next {
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    b'v' => 11,
                    _ => next,
                });
            }
            _ => out.push(byte),
        }
    }
    out
}

/// Whether the first argument is -q, which turns the startup file off.
pub(crate) fn disabled(args: &[OsString]) -> bool {
    args.first().is_some_and(|word| {
        let word = word.as_bytes();
        word.starts_with(b"-q") || split(word, b'=').0 == b"--disable"
    })
}

#[test]
fn lines() {
    for (line, words) in [
        ("  # note", &[][..]),
        ("silent\r", &["--silent"]),
        (
            "output = \"a \\\"b\\\" \\\\\\t\" junk",
            &["--output=a \"b\" \\\t"],
        ),
        ("url: http://h/a:b=c", &["--url=http://h/a:b=c"]),
        ("user-agent=\"\"", &["--user-agent="]),
        ("header \"A: b\"", &["--header=A: b"]),
        ("--data a=b c", &["--data=a=b"]),
        ("-o out", &["-oout"]),
        ("-A \"\"", &["-A", ""]),
        ("-sS", &["-sS"]),
    ] {
        assert_eq!(arguments(line.as_bytes()), words, "{line}");
    }
}
