//! A battery script: its header block and its steps.
//!
//! The header block lists the commands the steps run, one per line, sorted:
//!
//! ```text
//! # commands:
//! #   sort
//! #   tr
//! # end
//! ```
//!
//! Every later line that is neither blank nor a `#` comment is one step.
//! A step is a list of simple commands joined by `|`, `||`, `&&`, or `;`,
//! with redirections. The command words are read from the steps, so the
//! header cannot drift from what the battery runs.
use std::collections::BTreeSet;

/// Words the shell runs itself. A battery tests installed programs, so a
/// builtin in command position is refused rather than credited.
const BUILTINS: &[&str] = &[
    ".", ":", "alias", "bg", "break", "cd", "command", "continue", "echo", "eval", "exec",
    "exit", "export", "false", "fg", "getopts", "hash", "jobs", "kill", "local", "printf",
    "pwd", "read", "readonly", "return", "set", "shift", "test", "times", "trap", "true",
    "type", "ulimit", "umask", "unalias", "unset", "wait", "[",
];
const KEYWORDS: &[&str] = &[
    "if", "then", "else", "elif", "fi", "for", "while", "until", "do", "done", "case", "esac",
    "in", "function", "{", "}",
];

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Script {
    pub name: String,
    pub locale: String,
    /// The fixture directory, relative to the battery, if it uses fixtured.
    pub fixture: Option<String>,
    /// Declared masks: `loopback` writes the fixture address as {loopback}.
    pub masks: BTreeSet<String>,
    /// Name suffixes from `# mask: encoded SUFFIX,... REASON`. A file whose
    /// name ends in one is recorded by mode and path, not by digest, because
    /// its format allows more than one encoding of the same contents.
    pub encoded: Vec<String>,
    pub commands: BTreeSet<String>,
    /// Each step's line number in the file and its text.
    pub steps: Vec<(usize, Vec<u8>)>,
}

#[derive(Debug, PartialEq, Eq)]
enum Token {
    Word(Vec<u8>),
    Operator(&'static str),
}

/// Split one line into shell words and operators (POSIX XCU 2.3). Quotes
/// and backslashes are removed from words, as the shell's expansion would.
fn tokens(line: &[u8]) -> Result<Vec<Token>, String> {
    const OPERATORS: &[&str] = &[
        "&&", "||", ">>", "<<", ">&", "<&", ">|", "<>", "|", "&", ";", "<", ">", "(", ")",
    ];
    let mut out = Vec::new();
    let mut i = 0;
    while i < line.len() {
        let c = line[i];
        if c == b' ' || c == b'\t' {
            i += 1;
            continue;
        }
        if c == b'#' {
            break;
        }
        if let Some(op) = OPERATORS.iter().find(|op| line[i..].starts_with(op.as_bytes())) {
            out.push(Token::Operator(op));
            i += op.len();
            continue;
        }
        let mut word = Vec::new();
        while i < line.len() {
            let c = line[i];
            if matches!(c, b' ' | b'\t' | b'|' | b'&' | b';' | b'<' | b'>' | b'(' | b')') {
                break;
            }
            match c {
                b'`' => return Err("command substitution is not allowed in a step".into()),
                b'$' if line.get(i + 1) == Some(&b'(') => {
                    return Err("command substitution is not allowed in a step".into())
                }
                b'\'' => {
                    let end = line[i + 1..]
                        .iter()
                        .position(|&b| b == b'\'')
                        .ok_or("unterminated single quote")?;
                    word.extend_from_slice(&line[i + 1..i + 1 + end]);
                    i += end + 2;
                }
                b'"' => {
                    i += 1;
                    loop {
                        match line.get(i) {
                            None => return Err("unterminated double quote".into()),
                            Some(b'"') => break,
                            Some(b'`') => {
                                return Err("command substitution is not allowed in a step".into())
                            }
                            Some(b'$') if line.get(i + 1) == Some(&b'(') => {
                                return Err("command substitution is not allowed in a step".into())
                            }
                            Some(b'\\') if matches!(line.get(i + 1), Some(b'"' | b'\\' | b'$' | b'`')) => {
                                word.push(line[i + 1]);
                                i += 2;
                            }
                            Some(&b) => {
                                word.push(b);
                                i += 1;
                            }
                        }
                    }
                    i += 1;
                }
                b'\\' => {
                    let next = *line.get(i + 1).ok_or("trailing backslash")?;
                    word.push(next);
                    i += 2;
                }
                _ => {
                    word.push(c);
                    i += 1;
                }
            }
        }
        // Digits right before < or > are the redirection's descriptor.
        let io_number = !word.is_empty()
            && word.iter().all(u8::is_ascii_digit)
            && matches!(line.get(i), Some(b'<' | b'>'))
            && line[..i].last().is_some_and(u8::is_ascii_digit);
        if !io_number {
            out.push(Token::Word(word));
        }
    }
    Ok(out)
}

/// The command name and option words of every simple command in a step.
/// Options are words that start with `-` (and `+` for dig) before `--`;
/// a long option drops its `=value`.
pub fn commands(line: &[u8]) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut out = Vec::new();
    let mut current: Option<(String, Vec<String>, bool)> = None;
    let mut redirect = false;
    let mut words_seen = false;
    for token in tokens(line)? {
        match token {
            Token::Operator(op) => {
                if redirect {
                    return Err(format!("missing redirection target before '{op}'"));
                }
                match op {
                    "<<" => return Err("here-documents are not allowed in a step".into()),
                    "(" | ")" => return Err("subshells are not allowed in a step".into()),
                    "&" => return Err("background commands are not allowed in a step".into()),
                    "<" | ">" | ">>" | ">&" | "<&" | ">|" | "<>" => redirect = true,
                    _ => {
                        let (name, options, _) =
                            current.take().ok_or(format!("empty command before '{op}'"))?;
                        out.push((name, options));
                        words_seen = false;
                    }
                }
            }
            Token::Word(word) => {
                if redirect {
                    redirect = false;
                    continue;
                }
                let text = String::from_utf8(word.clone()).ok();
                match &mut current {
                    None => {
                        let name = text.ok_or("command names must be UTF-8")?;
                        if name == "!" && !words_seen {
                            words_seen = true;
                            continue;
                        }
                        if name.contains('=') && !name.starts_with('=') && !name.starts_with('-') {
                            continue;
                        }
                        if name.contains(['$', '/', '*', '?']) || name.is_empty() {
                            return Err(format!("command name '{name}' is not a plain name"));
                        }
                        if KEYWORDS.contains(&name.as_str()) {
                            return Err(format!("'{name}' is shell syntax; a step is a pipeline"));
                        }
                        if BUILTINS.contains(&name.as_str()) {
                            return Err(format!(
                                "'{name}' is a shell builtin; a step runs installed commands"
                            ));
                        }
                        words_seen = true;
                        current = Some((name, Vec::new(), false));
                    }
                    Some((name, options, ended)) => {
                        if *ended {
                            continue;
                        }
                        if word == b"--" {
                            *ended = true;
                            continue;
                        }
                        let plus = name == "dig" && word.len() > 1 && word[0] == b'+';
                        if (word.len() > 1 && word[0] == b'-') || plus {
                            let text = text.ok_or("option words must be UTF-8")?;
                            let text = match text.split_once('=') {
                                Some((key, _)) if key.starts_with("--") || plus => key.to_owned(),
                                _ => text,
                            };
                            options.push(text);
                        }
                    }
                }
            }
        }
    }
    if redirect {
        return Err("missing redirection target".into());
    }
    let (name, options, _) = current.ok_or("empty command at the end of the step")?;
    out.push((name, options));
    Ok(out)
}

impl Script {
    pub fn parse(text: &[u8]) -> Result<Self, String> {
        let mut script = Script {
            locale: "C".into(),
            ..Default::default()
        };
        let mut header = Vec::new();
        let mut state = 0; // 0 before the block, 1 inside, 2 after
        for (index, line) in text.split(|&b| b == b'\n').enumerate() {
            let number = index + 1;
            let at = |e: String| format!("line {number}: {e}");
            if state < 2 {
                let line = std::str::from_utf8(line).map_err(|_| at("header lines must be UTF-8".into()))?;
                if state == 1 {
                    if line == "# end" {
                        state = 2;
                    } else if let Some(entry) = line.strip_prefix("#   ") {
                        header.push((number, entry.to_owned()));
                    } else {
                        return Err(at("header entries are '#   COMMAND'".into()));
                    }
                    continue;
                }
                if let Some(value) = line.strip_prefix("# battery: ") {
                    script.name = value.split(['.', ' ']).next().unwrap_or("").into();
                } else if let Some(value) = line.strip_prefix("# locale: ") {
                    if !matches!(value, "C" | "C.UTF-8") {
                        return Err(at(format!("unsupported locale {value}")));
                    }
                    script.locale = value.into();
                } else if let Some(value) = line.strip_prefix("# fixture: ") {
                    script.fixture = Some(value.into());
                } else if let Some(value) = line.strip_prefix("# mask: ") {
                    let (kind, rest) = value.split_once(' ').unwrap_or((value, ""));
                    let usage = "masks are '# mask: loopback REASON' and '# mask: encoded .SUFFIX,... REASON'";
                    match kind {
                        "loopback" if !rest.trim().is_empty() => {}
                        "encoded" => {
                            let (list, reason) = rest.split_once(' ').unwrap_or((rest, ""));
                            let suffixes: Vec<String> = list.split(',').map(str::to_owned).collect();
                            if reason.trim().is_empty()
                                || suffixes.iter().any(|s| s.len() < 2 || !s.starts_with('.') || s.contains('/'))
                            {
                                return Err(at(usage.into()));
                            }
                            script.encoded.extend(suffixes);
                        }
                        _ => return Err(at(usage.into())),
                    }
                    script.masks.insert(kind.into());
                } else if line == "# commands:" {
                    state = 1;
                } else if !(line.is_empty() || line.starts_with('#')) {
                    return Err(at("a step before the '# commands:' block".into()));
                }
                continue;
            }
            if line.is_empty() || line.starts_with(b"#") {
                continue;
            }
            script.steps.push((number, line.to_vec()));
        }
        if state != 2 {
            return Err("missing '# commands:' block ending in '# end'".into());
        }
        if script.name.is_empty() {
            return Err("missing '# battery: NAME' line".into());
        }
        let mut previous: Option<&str> = None;
        for (number, name) in &header {
            if name.is_empty() || name.contains(char::is_whitespace) {
                return Err(format!("line {number}: one command name per line"));
            }
            if previous.is_some_and(|p| p >= name.as_str()) {
                return Err(format!("line {number}: commands must be sorted and unique"));
            }
            previous = Some(name);
        }
        script.commands = header.into_iter().map(|(_, name)| name).collect();
        Ok(script)
    }

    /// The commands the steps run.
    pub fn derived(&self) -> Result<BTreeSet<String>, String> {
        let mut found = BTreeSet::new();
        for (number, step) in &self.steps {
            for (name, _) in commands(step).map_err(|e| format!("line {number}: {e}"))? {
                found.insert(name);
            }
        }
        Ok(found)
    }

    /// Fail when the header and the steps disagree, naming each difference.
    pub fn check(&self) -> Result<(), String> {
        let derived = self.derived()?;
        if derived == self.commands {
            return Ok(());
        }
        let mut report = String::from("the header block disagrees with the steps:");
        for name in derived.difference(&self.commands) {
            report.push_str(&format!("\n  {name}: run by a step, missing from the header"));
        }
        for name in self.commands.difference(&derived) {
            report.push_str(&format!("\n  {name}: in the header, run by no step"));
        }
        Err(report)
    }

    /// The header block for the steps, for an author to paste.
    pub fn header_for(commands: &BTreeSet<String>) -> String {
        let mut out = String::from("# commands:\n");
        for name in commands {
            out.push_str(&format!("#   {name}\n"));
        }
        out.push_str("# end\n");
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names(line: &str) -> Vec<(String, Vec<String>)> {
        commands(line.as_bytes()).unwrap()
    }

    #[test]
    fn steps_yield_commands_and_options() {
        assert_eq!(
            names("LC_ALL=C sort -t: -k 2,2n --key=1 in.txt 2>err | uniq -c >out && ! grep -q -- -x out"),
            [
                ("sort".into(), vec!["-t:".into(), "-k".into(), "--key".into()]),
                ("uniq".into(), vec!["-c".into()]),
                ("grep".into(), vec!["-q".into()]),
            ]
        );
        assert_eq!(names("tr 'a-z' \"A-Z\" <in"), [("tr".into(), vec![])]);
        assert_eq!(names("2>err head -n 2 x 2>&1"), [("head".into(), vec!["-n".into()])]);
        assert_eq!(names("dig +short=yes -p 1 x"), [("dig".into(), vec!["+short".into(), "-p".into()])]);
        assert_eq!(names("cut '-d ' -f2 x"), [("cut".into(), vec!["-d ".into(), "-f2".into()])]);
        for bad in ["echo hi", "a $(b)", "a `b`", "cat <<EOF", "(cat x)", "cat x &", "/bin/cat x", "$X y", "if true", "cat x |", "cat >"] {
            assert!(commands(bad.as_bytes()).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_header_must_match_the_steps() {
        let text = b"#!/bin/sh\n# battery: demo. Two steps.\n# locale: C.UTF-8\n# commands:\n#   sort\n#   wc\n# end\nsort -r in > a\n# a comment\nwc -l a\n";
        let script = Script::parse(text).unwrap();
        assert_eq!((script.name.as_str(), script.locale.as_str()), ("demo", "C.UTF-8"));
        assert_eq!(script.steps.len(), 2);
        assert_eq!(script.check(), Ok(()));
        let drifted = Script::parse(&[&text[..], b"head -c 1 a | tr a b\n"].concat()).unwrap();
        let error = drifted.check().unwrap_err();
        assert!(error.contains("head: run by a step, missing from the header\n  tr: run"), "{error}");
        let dropped = String::from_utf8_lossy(text).replace("wc -l a\n", "");
        let error = Script::parse(dropped.as_bytes()).unwrap().check().unwrap_err();
        assert!(error.ends_with("wc: in the header, run by no step"), "{error}");
        let unsorted = String::from_utf8_lossy(text).replace("#   sort\n#   wc", "#   wc\n#   sort");
        assert!(Script::parse(unsorted.as_bytes()).unwrap_err().contains("sorted"));
        assert!(Script::parse(b"# battery: x\nsort a\n# commands:\n# end\n").is_err());
        assert_eq!(Script::header_for(&script.commands), "# commands:\n#   sort\n#   wc\n# end\n");
    }

    #[test]
    fn masks_need_a_reason() {
        let parse = |mask: &str| Script::parse(format!("# battery: m\n{mask}\n# commands:\n# end\n").as_bytes());
        let script = parse("# mask: encoded .gz,.zip deflate output varies").unwrap();
        assert_eq!(script.encoded, [".gz", ".zip"]);
        assert!(script.masks.contains("encoded"));
        assert!(parse("# mask: loopback the address varies").unwrap().masks.contains("loopback"));
        for bad in ["# mask: loopback", "# mask: encoded .gz", "# mask: encoded gz why", "# mask: encoded .a/b why", "# mask: other why"] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
