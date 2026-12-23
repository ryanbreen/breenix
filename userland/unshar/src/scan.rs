//! Finding shell archives in a message. What starts one was observed by
//! giving the reference each kind of line (suite/README.md).

/// What the scan comes to next.
#[derive(Debug, Eq, PartialEq)]
pub enum Outcome<'a> {
    /// An archive's text, to its end.
    Archive(&'a [u8]),
    /// A line of C, where a shell archive would have started.
    Source,
    /// Nothing after a line that says to cut there.
    Cut,
    /// No archive.
    Nothing,
}

pub struct Archives<'a> {
    rest: &'a [u8],
    mark: Option<&'a [u8]>,
}

impl<'a> Archives<'a> {
    /// The archives in `text`. Each ends with a line that starts with `mark`,
    /// or, without one, at the end of the text.
    pub fn new(text: &'a [u8], mark: Option<&'a [u8]>) -> Self {
        Self { rest: text, mark }
    }

    fn line(&mut self) -> Option<&'a [u8]> {
        if self.rest.is_empty() {
            return None;
        }
        let end = self.rest.iter().position(|&b| b == b'\n');
        let (line, rest) = self.rest.split_at(end.map_or(self.rest.len(), |n| n + 1));
        self.rest = rest;
        Some(line)
    }

    pub fn next(&mut self) -> Outcome<'a> {
        loop {
            let from = self.rest;
            let Some(line) = self.line() else {
                return Outcome::Nothing;
            };
            if is_source(line) {
                return Outcome::Source;
            }
            if starts_archive(line) {
                return self.archive(from, line);
            }
            if says_cut(line) {
                let from = self.rest;
                return match self.line() {
                    Some(first) => self.archive(from, first),
                    None => Outcome::Cut,
                };
            }
        }
    }

    /// The archive at the start of `from`, whose first line is read.
    fn archive(&mut self, from: &'a [u8], first: &'a [u8]) -> Outcome<'a> {
        let Some(mark) = self.mark else {
            self.rest = &[];
            return Outcome::Archive(from);
        };
        let mut line = first;
        while !line.starts_with(mark) {
            let Some(next) = self.line() else {
                break;
            };
            line = next;
        }
        Outcome::Archive(&from[..from.len() - self.rest.len()])
    }
}

fn blanks(line: &[u8]) -> &[u8] {
    let n = line
        .iter()
        .take_while(|b| matches!(b, b' ' | b'\t'))
        .count();
    &line[n..]
}

/// The word at the start of a line, when white space or the line's end
/// follows it.
fn word(line: &[u8]) -> &[u8] {
    let n = line.iter().take_while(|b| b.is_ascii_alphabetic()).count();
    match line.get(n) {
        Some(b) if !b.is_ascii_whitespace() => &[],
        _ => &line[..n],
    }
}

fn starts_archive(line: &[u8]) -> bool {
    let line = blanks(line);
    matches!(line.first(), Some(b'#' | b':'))
        || matches!(word(line), b"echo" | b"if" | b"cat" | b"sed")
}

/// A preprocessor line or a comment of C.
fn is_source(line: &[u8]) -> bool {
    if line.starts_with(b"/*") {
        return true;
    }
    let Some(directive) = line.strip_prefix(b"#") else {
        return false;
    };
    matches!(
        word(blanks(directive)),
        b"include"
            | b"define"
            | b"if"
            | b"ifdef"
            | b"ifndef"
            | b"elif"
            | b"undef"
            | b"pragma"
            | b"error"
            | b"line"
    )
}

/// "cut here" or "tear here", in small letters or in capitals, with anything
/// between the words.
fn says_cut(line: &[u8]) -> bool {
    let find = |text: &[u8], word: &[u8]| text.windows(word.len()).position(|w| w == word);
    [
        (b"cut" as &[u8], b"here"),
        (b"tear", b"here"),
        (b"CUT", b"HERE"),
        (b"TEAR", b"HERE"),
    ]
    .into_iter()
    .any(|(first, second)| {
        find(line, first).is_some_and(|n| find(&line[n + first.len()..], second).is_some())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all<'a>(text: &'a str, mark: Option<&'a str>) -> Vec<Outcome<'a>> {
        let mut archives = Archives::new(text.as_bytes(), mark.map(str::as_bytes));
        let mut found = Vec::new();
        loop {
            let next = archives.next();
            let last = !matches!(next, Outcome::Archive(_));
            found.push(next);
            if last {
                return found;
            }
        }
    }

    #[test]
    fn lines_that_start_an_archive() {
        for line in [
            "#!/bin/sh",
            "#",
            "#x",
            "# This is",
            ":",
            ":x",
            ": x",
            "  # x",
            "\techo x",
            "echo",
            "echo\tx",
            "if",
            "if x",
            "cat",
            "cat x",
            "sed s",
            "#else",
            "#endif",
            "#includes",
        ] {
            assert!(starts_archive(line.as_bytes()), "{line}");
            assert!(!is_source(line.as_bytes()), "{line}");
        }
        for line in [
            "",
            "echoo",
            "Echo x",
            "echo>x",
            "echo;x",
            "ifx y",
            "if(x",
            "cat>x",
            "export X",
            "test x",
            "mkdir x",
            "[ x",
            "/bin/sh",
            "> #!/bin/sh",
            "x: y",
            "exit 0",
        ] {
            assert!(!starts_archive(line.as_bytes()), "{line}");
        }
    }

    #[test]
    fn c_is_told_from_the_shell() {
        for line in [
            "#include <x>",
            "# include <x>",
            "#define X",
            "#if",
            "# if",
            "#undef X",
            "/* x",
        ] {
            assert!(is_source(line.as_bytes()), "{line}");
        }
        assert_eq!(all("a\n#include <x>\n: x\n", None), [Outcome::Source]);
    }

    #[test]
    fn a_cut_line_starts_whatever_follows_it() {
        for line in [
            "cut here",
            "a cut b here c",
            "tear here",
            "CUT HERE",
            "--- cut here ---",
        ] {
            let text = format!("x\n{line}\nfoo\n#!/bin/sh\n");
            let archive = &b"foo\n#!/bin/sh\n"[..];
            assert_eq!(all(&text, None)[0], Outcome::Archive(archive), "{line}");
        }
        for line in ["cut", "-- snip here", "here cut"] {
            assert_eq!(
                all(&format!("{line}\nfoo\n"), None),
                [Outcome::Nothing],
                "{line}"
            );
        }
        assert_eq!(all("x\ncut here\n", None), [Outcome::Cut]);
    }

    #[test]
    fn an_archive_runs_to_the_mark() {
        let text = "Subject: x\n\n#!/bin/sh\na\nexit 0\n--\nsig\n#!/bin/sh\nb\nexit 0 \nend\n";
        let end = text.find("#!").unwrap();
        assert_eq!(
            all(text, None)[0],
            Outcome::Archive(&text.as_bytes()[end..])
        );
        assert_eq!(
            all(text, Some("exit 0")),
            [
                Outcome::Archive(b"#!/bin/sh\na\nexit 0\n"),
                Outcome::Archive(b"#!/bin/sh\nb\nexit 0 \n"),
                Outcome::Nothing,
            ]
        );
        // The mark may be the first line, or missing.
        assert_eq!(all("#x\ny\n", Some("#"))[0], Outcome::Archive(b"#x\n"));
        assert_eq!(all("#x\ny", Some("z"))[0], Outcome::Archive(b"#x\ny"));
    }
}
