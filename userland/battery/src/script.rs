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
//! Each later line that is neither blank nor a `#` comment is one step.
//! A step is a list of simple commands joined by `|`, `||`, `&&`, or `;`,
//! with redirections. The command words are read from the steps, so the
//! header cannot drift from what the battery runs.
//!
//! A command that another command runs counts as well: the target of
//! `find -exec`, `-execdir`, `-ok`, and `-okdir`, of `xargs` (echo when it
//! is given no command), `env`, `nice`, `nohup`, `timeout`, and `time`, and each
//! command in an `sh -c` or `bsh -c` string. A step whose command runs a
//! command chosen only at run time is refused: awk's `system()` and pipes,
//! sed's `e` command and `s///e` flag, an `!` in ed's or ex's commands,
//! `split --filter`, `sort --compress-program`, `env -S`, and a shell
//! reading a script file or its standard input.
use std::{
    collections::BTreeSet,
    ffi::OsStr,
    fs,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
};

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
    /// The battery's input tree, which the work directory starts as; ed,
    /// ex, sed -f, and awk -f steps are checked against its files.
    pub input: Option<PathBuf>,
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

/// Reads a file of the battery's input tree, named by its path in the work
/// directory, for a command that takes its commands from that file.
pub type Reader<'a> = &'a dyn Fn(&[u8]) -> Option<Vec<u8>>;

/// How deeply commands may run commands (`nice env sh -c 'xargs ...'`).
const MAX_DEPTH: usize = 8;

/// Where a simple command's standard input comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Stdin {
    /// The runner's /dev/null, or the enclosing command's input when this
    /// command has no redirection of its own.
    Null,
    /// The previous command of a pipeline, or a copied descriptor.
    Stream,
    /// A redirection from this file of the work directory.
    File(Vec<u8>),
}

struct Simple {
    words: Vec<Vec<u8>>,
    stdin: Stdin,
}

/// Split a step into its simple commands, dropping redirections.
fn simple_commands(line: &[u8], inherited: &Stdin) -> Result<Vec<Simple>, String> {
    let mut out = Vec::new();
    let mut words = Vec::new();
    let mut stdin = None;
    let mut piped = false;
    let mut redirect: Option<&str> = None;
    for token in tokens(line)? {
        match token {
            Token::Operator(op) => {
                if redirect.is_some() {
                    return Err(format!("missing redirection target before '{op}'"));
                }
                match op {
                    "<<" => return Err("here-documents are not allowed in a step".into()),
                    "(" | ")" => return Err("subshells are not allowed in a step".into()),
                    "&" => return Err("background commands are not allowed in a step".into()),
                    "<" | ">" | ">>" | ">&" | "<&" | ">|" | "<>" => redirect = Some(op),
                    _ => {
                        if words.is_empty() {
                            return Err(format!("empty command before '{op}'"));
                        }
                        let default = if piped { Stdin::Stream } else { inherited.clone() };
                        out.push(Simple {
                            words: std::mem::take(&mut words),
                            stdin: stdin.take().unwrap_or(default),
                        });
                        piped = op == "|";
                    }
                }
            }
            Token::Word(word) => match redirect.take() {
                Some("<" | "<>") => stdin = Some(Stdin::File(word)),
                Some("<&") => stdin = Some(Stdin::Stream),
                Some(_) => {}
                None => words.push(word),
            },
        }
    }
    if redirect.is_some() {
        return Err("missing redirection target".into());
    }
    if words.is_empty() {
        return Err("empty command at the end of the step".into());
    }
    let default = if piped { Stdin::Stream } else { inherited.clone() };
    out.push(Simple { words, stdin: stdin.unwrap_or(default) });
    Ok(out)
}

/// The option word as coverage counts it: words that start with `-` (and
/// `+` for dig); a long option drops its `=value`.
pub(crate) fn option_word(name: &str, word: &[u8]) -> Result<Option<String>, String> {
    let plus = name == "dig" && word.len() > 1 && word[0] == b'+';
    if !((word.len() > 1 && word[0] == b'-') || plus) {
        return Ok(None);
    }
    let text = String::from_utf8(word.to_vec()).map_err(|_| "option words must be UTF-8")?;
    Ok(Some(match text.split_once('=') {
        Some((key, _)) if key.starts_with("--") || plus => key.to_owned(),
        _ => text,
    }))
}

/// WORD as coverage reads it, whole: an option word must be UTF-8.
fn word_text(name: &str, word: &[u8]) -> Result<String, String> {
    option_word(name, word)?;
    Ok(String::from_utf8_lossy(word).into_owned())
}

/// The words of ARGS before `--`: the options, their arguments, and the
/// operands, so coverage can tell an option's argument from an option.
fn plain_options(name: &str, args: &[Vec<u8>]) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    for word in args {
        if word == b"--" {
            break;
        }
        words.push(word_text(name, word)?);
    }
    Ok(words)
}

/// The leading options of a command that runs another, read the way
/// getopt reads them.
struct Getopt<'a> {
    /// Short options that take an argument, attached or in the next word.
    short: &'a [u8],
    /// Short options whose argument can only be attached.
    attached: &'a [u8],
    /// Long options that take an argument, as `--name=value` or in the next
    /// word; an unambiguous prefix names one.
    long: &'a [&'a str],
    /// `-N` is an option (nice's old adjustment form).
    numbers: bool,
}

struct Parsed {
    /// The option words and each argument given in the word after its
    /// option, for coverage.
    options: Vec<String>,
    /// Each option given an argument: its letter or full long name, and the
    /// argument.
    values: Vec<(String, Vec<u8>)>,
    /// The index of the first operand.
    operand: usize,
}

impl Getopt<'_> {
    fn parse(&self, name: &str, args: &[Vec<u8>]) -> Result<Parsed, String> {
        let mut parsed = Parsed { options: Vec::new(), values: Vec::new(), operand: args.len() };
        let mut i = 0;
        while i < args.len() {
            let word = &args[i];
            if word == b"--" {
                i += 1;
                break;
            }
            if word.len() < 2 || word[0] != b'-' {
                break;
            }
            let start = i;
            if let Some(long) = word.strip_prefix(b"--") {
                let (key, value) = match long.iter().position(|&b| b == b'=') {
                    Some(at) => (&long[..at], Some(long[at + 1..].to_vec())),
                    None => (long, None),
                };
                let full = self.long.iter().find(|l| !key.is_empty() && l.as_bytes().starts_with(key));
                if let Some(full) = full {
                    let value = match value {
                        Some(value) => value,
                        None => {
                            i += 1;
                            args.get(i).cloned().unwrap_or_default()
                        }
                    };
                    parsed.values.push((full.to_string(), value));
                } else {
                    parsed.values.push((String::from_utf8_lossy(key).into_owned(), value.unwrap_or_default()));
                }
            } else if !(self.numbers && word[1..].iter().all(u8::is_ascii_digit)) {
                for (k, &c) in word.iter().enumerate().skip(1) {
                    let rest = &word[k + 1..];
                    if self.attached.contains(&c) {
                        parsed.values.push(((c as char).to_string(), rest.to_vec()));
                        break;
                    }
                    if self.short.contains(&c) {
                        let value = if rest.is_empty() {
                            i += 1;
                            args.get(i).cloned().unwrap_or_default()
                        } else {
                            rest.to_vec()
                        };
                        parsed.values.push(((c as char).to_string(), value));
                        break;
                    }
                    parsed.values.push(((c as char).to_string(), Vec::new()));
                }
            }
            for word in &args[start..args.len().min(i + 1)] {
                parsed.options.push(word_text(name, word)?);
            }
            i += 1;
        }
        parsed.operand = i.min(args.len());
        Ok(parsed)
    }
}

impl Parsed {
    fn has(&self, keys: &[&str]) -> bool {
        self.values.iter().any(|(k, _)| keys.contains(&k.as_str()))
    }
}

fn is_assignment(word: &[u8]) -> bool {
    match word.iter().position(|&b| b == b'=') {
        Some(at) if at > 0 => {
            !word[0].is_ascii_digit() && word[..at].iter().all(|&b| b.is_ascii_alphanumeric() || b == b'_')
        }
        _ => false,
    }
}

/// A command name the selector and the header can use: no path, no
/// expansion, no pattern.
fn plain_name(name: &str) -> bool {
    name.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        && name.chars().all(|c| c.is_ascii_alphanumeric() || "._+-".contains(c))
}

/// The file a command reads its commands from, or why it cannot be read.
fn script_file(name: &str, path: &[u8], read: Reader) -> Result<Vec<u8>, String> {
    read(path).ok_or_else(|| {
        format!(
            "{name} reads commands from '{}', which is not a file of the battery's input tree",
            String::from_utf8_lossy(path)
        )
    })
}

/// The commands ed or ex reads from its standard input.
fn ed_input(name: &str, stdin: &Stdin, read: Reader) -> Result<Vec<u8>, String> {
    match stdin {
        Stdin::Null => Ok(Vec::new()),
        Stdin::File(path) => script_file(name, path, read),
        Stdin::Stream => Err(format!(
            "{name} reads its commands from a pipe; give them in a file of the input tree"
        )),
    }
}

/// Whether ed or ex commands contain `!`, outside the text of an append,
/// insert, or change. `!` runs a shell command (`!cmd`, `r !cmd`,
/// `w !cmd`); an `!` anywhere else on a command line is refused too, ex's
/// `q!` and `w!` included, rather than told apart.
fn ed_runs_commands(script: &[u8], ex: bool) -> bool {
    let mut text = false;
    for line in script.split(|&b| b == b'\n') {
        if text {
            text = line != b".";
            continue;
        }
        if line.contains(&b'!') {
            return true;
        }
        let mut i = 0;
        while i < line.len() {
            match line[i] {
                b'0'..=b'9' | b'.' | b'$' | b',' | b';' | b'+' | b'-' | b'^' | b'%' | b' ' | b'\t' | b':' => i += 1,
                b'\'' => i += 2,
                delimiter @ (b'/' | b'?') => {
                    i += 1;
                    while i < line.len() && line[i] != delimiter {
                        i += if line[i] == b'\\' { 2 } else { 1 };
                    }
                    i += 1;
                }
                _ => break,
            }
        }
        let rest = &line[i.min(line.len())..];
        let word: Vec<u8> = rest.iter().take_while(|b| b.is_ascii_alphabetic()).copied().collect();
        text = matches!(&word[..], b"a" | b"i" | b"c")
            || ex && matches!(&word[..], b"append" | b"insert" | b"change");
    }
    false
}

/// The end of a sed regular expression or replacement that started after
/// DELIMITER at I: the index after the closing delimiter.
fn sed_delimited(s: &[u8], mut i: usize, delimiter: u8) -> Result<usize, String> {
    while i < s.len() {
        match s[i] {
            b'\\' => i += 2,
            b if b == delimiter => return Ok(i + 1),
            b'\n' if delimiter != b'\n' => return Err("sed: unterminated regular expression".into()),
            _ => i += 1,
        }
    }
    Err("sed: unterminated regular expression".into())
}

/// Past one sed address at I.
fn sed_address(s: &[u8], mut i: usize) -> Result<usize, String> {
    match s.get(i) {
        Some(b'0'..=b'9' | b'+' | b'~') => {
            i += 1;
            while s.get(i).is_some_and(|b| b.is_ascii_digit() || *b == b'~') {
                i += 1;
            }
        }
        Some(b'$') => i += 1,
        Some(b'/') => i = sed_delimited(s, i + 1, b'/')?,
        Some(b'\\') => {
            let delimiter = *s.get(i + 1).ok_or("sed: missing address delimiter")?;
            i = sed_delimited(s, i + 2, delimiter)?;
        }
        _ => return Ok(i),
    }
    while matches!(s.get(i), Some(b'I' | b'M')) {
        i += 1;
    }
    Ok(i)
}

/// Whether a sed script runs a command: the `e` command or the `s`
/// command's `e` flag (GNU extensions). A script the reader cannot follow
/// is an error rather than a guess.
fn sed_runs_commands(s: &[u8]) -> Result<bool, String> {
    let skip = |s: &[u8], mut i: usize, stop: &[u8]| {
        while i < s.len() && !stop.contains(&s[i]) {
            i += 1;
        }
        i
    };
    let blanks = |s: &[u8], mut i: usize| {
        while matches!(s.get(i), Some(b' ' | b'\t')) {
            i += 1;
        }
        i
    };
    let mut i = 0;
    loop {
        while matches!(s.get(i), Some(b' ' | b'\t' | b'\n' | b';' | b'}')) {
            i += 1;
        }
        let Some(&first) = s.get(i) else { return Ok(false) };
        if first == b'#' {
            i = skip(s, i, b"\n");
            continue;
        }
        i = blanks(s, sed_address(s, i)?);
        if s.get(i) == Some(&b',') {
            i = sed_address(s, blanks(s, i + 1))?;
        }
        i = blanks(s, i);
        while s.get(i) == Some(&b'!') {
            i = blanks(s, i + 1);
        }
        let command = *s.get(i).ok_or("sed: missing command")?;
        i += 1;
        match command {
            b'e' => return Ok(true),
            b'{' | b'=' | b'd' | b'D' | b'g' | b'G' | b'h' | b'H' | b'n' | b'N' | b'p' | b'P' | b'x' | b'z' | b'F' => {}
            b'a' | b'i' | b'c' => {
                while i < s.len() && s[i] != b'\n' {
                    i += if s[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'r' | b'R' | b'w' | b'W' => i = skip(s, i, b"\n"),
            b'b' | b't' | b'T' | b':' | b'v' => i = skip(s, i, b";\n"),
            b'q' | b'Q' | b'l' | b'L' => {
                i = blanks(s, i);
                while s.get(i).is_some_and(u8::is_ascii_digit) {
                    i += 1;
                }
            }
            b's' | b'y' => {
                let delimiter = *s.get(i).ok_or("sed: missing delimiter")?;
                if matches!(delimiter, b'\n' | b'\\') {
                    return Err("sed: unusable delimiter".into());
                }
                i = sed_delimited(s, i + 1, delimiter)?;
                i = sed_delimited(s, i, delimiter)?;
                if command == b's' {
                    while i < s.len() && !matches!(s[i], b'\n' | b';' | b'}' | b'#') {
                        match s[i] {
                            b'e' => return Ok(true),
                            b'w' => i = skip(s, i, b"\n"),
                            _ => i += 1,
                        }
                    }
                }
            }
            other => return Err(format!("sed: unknown command '{}'", other.escape_ascii())),
        }
    }
}

/// Whether an awk program runs a command: `system(` or a pipe (`print |
/// cmd`, `cmd | getline`, gawk's `|&`). Strings, regular expressions, and
/// comments are skipped; a `/` after an operand is division.
fn awk_runs_commands(p: &[u8]) -> bool {
    let mut i = 0;
    let mut operand = false;
    while i < p.len() {
        let c = p[i];
        match c {
            b' ' | b'\t' => i += 1,
            b'\\' => i += 2,
            b'"' => {
                i += 1;
                while i < p.len() && p[i] != b'"' {
                    i += if p[i] == b'\\' { 2 } else { 1 };
                }
                i += 1;
                operand = true;
            }
            b'#' => {
                while i < p.len() && p[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if !operand => {
                i += 1;
                let mut bracket = false;
                while i < p.len() && (bracket || p[i] != b'/') {
                    match p[i] {
                        b'\\' => i += 1,
                        b'[' => bracket = true,
                        b']' => bracket = false,
                        _ => {}
                    }
                    i += 1;
                }
                i += 1;
                operand = true;
            }
            b'|' if p.get(i + 1) == Some(&b'|') => {
                i += 2;
                operand = false;
            }
            b'|' => return true,
            c if c.is_ascii_alphanumeric() || c == b'_' => {
                let start = i;
                while i < p.len() && (p[i].is_ascii_alphanumeric() || p[i] == b'_') {
                    i += 1;
                }
                let word = &p[start..i];
                if word == b"system" {
                    let mut j = i;
                    while matches!(p.get(j), Some(b' ' | b'\t')) {
                        j += 1;
                    }
                    if p.get(j) == Some(&b'(') {
                        return true;
                    }
                }
                operand = !matches!(word, b"print" | b"printf" | b"return" | b"in" | b"do" | b"else" | b"getline");
            }
            b')' | b']' | b'$' => {
                i += 1;
                operand = true;
            }
            _ => {
                i += 1;
                operand = false;
            }
        }
    }
    false
}

/// Whether ARGS give long option OPTION before `--`, spelled out or as a
/// prefix of at least MIN bytes.
fn long_option(args: &[Vec<u8>], option: &str, min: usize) -> bool {
    args.iter().take_while(|w| *w != b"--").any(|w| {
        let Some(key) = w.strip_prefix(b"--") else { return false };
        let key = key.split(|&b| b == b'=').next().unwrap_or_default();
        key.len() >= min && option.as_bytes().starts_with(key)
    })
}

/// Credit WORDS' command, and each command it runs, to OUT. SHELL is true
/// for words a shell reads, where assignments and `!` may lead and a
/// builtin or keyword would not run an installed program.
fn expand(
    words: &[Vec<u8>],
    stdin: &Stdin,
    read: Reader,
    depth: usize,
    shell: bool,
    out: &mut Vec<(String, Vec<String>)>,
) -> Result<(), String> {
    if depth > MAX_DEPTH {
        return Err("commands nest too deeply".into());
    }
    let mut rest = words;
    if shell {
        if rest.first().is_some_and(|w| w == b"!") {
            rest = &rest[1..];
        }
        while rest.first().is_some_and(|w| is_assignment(w)) {
            rest = &rest[1..];
        }
    }
    let Some((first, args)) = rest.split_first() else {
        return Err("a step has an empty command".into());
    };
    let name = String::from_utf8(first.clone()).map_err(|_| "command names must be UTF-8")?;
    if !plain_name(&name) {
        return Err(format!("command name '{name}' is not a plain name"));
    }
    if shell && KEYWORDS.contains(&name.as_str()) {
        return Err(format!("'{name}' is shell syntax; a step is a pipeline"));
    }
    if shell && BUILTINS.contains(&name.as_str()) {
        return Err(format!("'{name}' is a shell builtin; a step runs installed commands"));
    }
    let index = out.len();
    out.push((name.clone(), Vec::new()));
    let run = |target: &[Vec<u8>], stdin: &Stdin, out: &mut Vec<_>| expand(target, stdin, read, depth + 1, false, out);
    let options = match name.as_str() {
        "env" => {
            let parsed = Getopt { short: b"uCSa", attached: b"", long: &["unset", "chdir", "split-string", "argv0"], numbers: false }
                .parse(&name, args)?;
            if parsed.has(&["S", "split-string"]) {
                return Err("env -S splits a string into a command the header cannot name".into());
            }
            let mut k = parsed.operand;
            while args.get(k).is_some_and(|w| w == b"-" || is_assignment(w)) {
                k += 1;
            }
            if k < args.len() {
                run(&args[k..], stdin, out)?;
            }
            parsed.options
        }
        "nice" | "nohup" | "time" | "timeout" => {
            let getopt = match name.as_str() {
                "nice" => Getopt { short: b"n", attached: b"", long: &["adjustment"], numbers: true },
                "time" => Getopt { short: b"fo", attached: b"", long: &["format", "output"], numbers: false },
                "timeout" => Getopt { short: b"ks", attached: b"", long: &["kill-after", "signal"], numbers: false },
                _ => Getopt { short: b"", attached: b"", long: &[], numbers: false },
            };
            let parsed = getopt.parse(&name, args)?;
            // timeout's first operand is the duration.
            let target = parsed.operand + usize::from(name == "timeout");
            if target < args.len() {
                run(&args[target..], stdin, out)?;
            }
            parsed.options
        }
        "xargs" => {
            let parsed = Getopt {
                short: b"adEILnPs",
                attached: b"eil",
                long: &["arg-file", "delimiter", "max-args", "max-procs", "max-chars", "process-slot-var"],
                numbers: false,
            }
            .parse(&name, args)?;
            // Without -a, xargs gives the command /dev/null for input.
            let input = if parsed.has(&["a", "arg-file"]) { stdin.clone() } else { Stdin::Null };
            if parsed.operand < args.len() {
                run(&args[parsed.operand..], &input, out)?;
            } else {
                run(&[b"echo".to_vec()], &input, out)?;
            }
            parsed.options
        }
        "find" => {
            let mut options = Vec::new();
            let mut i = 0;
            while i < args.len() {
                let word = &args[i];
                options.push(word_text(&name, word)?);
                let primary = word.as_slice();
                if matches!(primary, b"-exec" | b"-execdir" | b"-ok" | b"-okdir") {
                    let plus = matches!(primary, b"-exec" | b"-execdir");
                    let end = (i + 1..args.len())
                        .find(|&j| args[j] == b";" || plus && args[j] == b"+" && args[j - 1] == b"{}")
                        .ok_or_else(|| format!("find {} has no closing ';' or '+'", primary.escape_ascii()))?;
                    if end == i + 1 {
                        return Err(format!("find {} names no command", primary.escape_ascii()));
                    }
                    run(&args[i + 1..end], stdin, out)?;
                    i = end;
                }
                i += 1;
            }
            options
        }
        "sh" | "ash" | "psh" | "bsh" => {
            let mut options = Vec::new();
            let mut command_string = false;
            let mut i = 0;
            while i < args.len() {
                let word = &args[i];
                if word == b"--" || word == b"-" {
                    i += 1;
                    break;
                }
                if word.len() < 2 || !matches!(word[0], b'-' | b'+') {
                    break;
                }
                options.push(word_text(&name, word)?);
                if word[0] == b'-' && word.contains(&b'c') {
                    command_string = true;
                }
                if word[1..].contains(&b'o') {
                    i += 1;
                    if let Some(option) = args.get(i) {
                        options.push(word_text(&name, option)?);
                    }
                }
                i += 1;
            }
            if !command_string {
                return Err(format!(
                    "{name} without -c runs commands from a file or its standard input, which the header cannot name"
                ));
            }
            let string = args.get(i).ok_or_else(|| format!("{name} -c has no command string"))?;
            for simple in simple_commands(string, stdin)? {
                expand(&simple.words, &simple.stdin, read, depth + 1, true, out)?;
            }
            options
        }
        "awk" | "gawk" => {
            let parsed = Getopt {
                short: b"FfveilE",
                attached: b"",
                long: &["field-separator", "file", "assign", "source", "include", "load", "exec"],
                numbers: false,
            }
            .parse(&name, args)?;
            if parsed.has(&["i", "include", "l", "load"]) {
                return Err(format!("{name} --include and --load read code the runner does not check"));
            }
            let mut programs = Vec::new();
            for (key, value) in &parsed.values {
                match key.as_str() {
                    "f" | "file" | "E" | "exec" => programs.push(script_file(&name, value, read)?),
                    "e" | "source" => programs.push(value.clone()),
                    _ => {}
                }
            }
            if programs.is_empty() {
                programs.extend(args.get(parsed.operand).cloned());
            }
            if programs.iter().any(|p| awk_runs_commands(p)) {
                return Err(format!(
                    "{name} runs a command through system() or a pipe, which the header cannot name"
                ));
            }
            plain_options(&name, args)?
        }
        "sed" => {
            let parsed = Getopt { short: b"efl", attached: b"i", long: &["expression", "file", "line-length"], numbers: false }
                .parse(&name, args)?;
            let mut scripts = Vec::new();
            for (key, value) in &parsed.values {
                match key.as_str() {
                    "e" | "expression" => scripts.push(value.clone()),
                    "f" | "file" => scripts.push(script_file(&name, value, read)?),
                    _ => {}
                }
            }
            if scripts.is_empty() {
                scripts.extend(args.get(parsed.operand).cloned());
            }
            for script in &scripts {
                if sed_runs_commands(script)? {
                    return Err("sed runs a command with its e command or s///e flag, which the header cannot name".into());
                }
            }
            plain_options(&name, args)?
        }
        "ed" | "ex" => {
            let ex = name == "ex";
            let mut scripts = vec![ed_input(&name, stdin, read)?];
            if ex {
                let mut i = 0;
                while i < args.len() {
                    let word = &args[i];
                    if word == b"-c" {
                        i += 1;
                        scripts.extend(args.get(i).cloned());
                    } else if let Some(command) = word.strip_prefix(b"-c").or_else(|| word.strip_prefix(b"+")) {
                        scripts.push(command.to_vec());
                    }
                    i += 1;
                }
            }
            if scripts.iter().any(|s| ed_runs_commands(s, ex)) {
                return Err(format!("{name} runs a shell command with !, which the header cannot name"));
            }
            plain_options(&name, args)?
        }
        "split" if long_option(args, "filter", 1) => {
            return Err("split --filter runs a shell command, which the header cannot name".into());
        }
        "sort" if long_option(args, "compress-program", 2) => {
            return Err("sort --compress-program runs a program the header cannot name".into());
        }
        _ => plain_options(&name, args)?,
    };
    out[index].1 = options;
    Ok(())
}

/// The command name and the words it reads as options of each command a
/// step runs (its option words with their arguments, and for most commands
/// its operands too; never the words of a command it runs): each simple
/// command, then each command it runs, in order. READ gives the
/// input files that ed, ex, sed -f, and awk -f take commands from.
pub fn commands(line: &[u8], read: Reader) -> Result<Vec<(String, Vec<String>)>, String> {
    let mut out = Vec::new();
    for simple in simple_commands(line, &Stdin::Null)? {
        expand(&simple.words, &simple.stdin, read, 0, true, &mut out)?;
    }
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

    /// Read and parse DIR/battery.sh, with DIR/input as its input tree.
    pub fn load(dir: &Path) -> Result<Self, String> {
        let file = dir.join("battery.sh");
        let text = fs::read(&file).map_err(|e| format!("{}: {e}", file.display()))?;
        let mut script = Self::parse(&text)?;
        script.input = Some(dir.join("input"));
        Ok(script)
    }

    /// The commands one step runs, with their options; a file the step
    /// takes commands from is read from the input tree.
    pub fn step_commands(&self, step: &[u8]) -> Result<Vec<(String, Vec<String>)>, String> {
        let read = |path: &[u8]| -> Option<Vec<u8>> {
            let path = Path::new(OsStr::from_bytes(path));
            let inside = path.components().all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
            if !inside {
                return None;
            }
            fs::read(self.input.as_ref()?.join(path)).ok()
        };
        commands(step, &read)
    }

    /// The commands the steps run. An error is a step the runner refuses.
    pub fn derived(&self) -> Result<BTreeSet<String>, String> {
        let mut found = BTreeSet::new();
        for (number, step) in &self.steps {
            for (name, _) in self.step_commands(step).map_err(|e| format!("line {number}: {e}"))? {
                found.insert(name);
            }
        }
        Ok(found)
    }

    /// Fail when the header and the steps disagree, naming each difference.
    pub fn check(&self) -> Result<(), String> {
        self.compare(&self.derived()?)
    }

    /// Fail when the header differs from DERIVED, naming each difference.
    pub fn compare(&self, derived: &BTreeSet<String>) -> Result<(), String> {
        if *derived == self.commands {
            return Ok(());
        }
        let mut report = String::from("the header block disagrees with the steps:");
        for name in derived.difference(&self.commands) {
            report.push_str(&format!("\n  {name}: run by a step, missing from the header"));
        }
        for name in self.commands.difference(derived) {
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

    fn no_files(_: &[u8]) -> Option<Vec<u8>> {
        None
    }

    /// Each command and its words that look like options (an argument such
    /// as nice's `-n -5` too), as coverage reads them.
    fn names(line: &str) -> Vec<(String, Vec<String>)> {
        commands(line.as_bytes(), &no_files)
            .unwrap()
            .into_iter()
            .map(|(name, words)| {
                let options = words.iter().filter_map(|w| option_word(&name, w.as_bytes()).unwrap()).collect();
                (name, options)
            })
            .collect()
    }

    /// Coverage gets each option's argument and the operands, so it can
    /// tell `head -c -2` from `head -2`, but never a command another runs.
    #[test]
    fn option_arguments_come_with_their_options() {
        let words = |line: &str| commands(line.as_bytes(), &no_files).unwrap();
        assert_eq!(
            words("head -c -200 x -- -y"),
            [("head".into(), vec!["-c".into(), "-200".into(), "x".into()])]
        );
        assert_eq!(
            words("xargs -n -2 -E END sort -r"),
            [
                ("xargs".into(), vec!["-n".into(), "-2".into(), "-E".into(), "END".into()]),
                ("sort".into(), vec!["-r".into()])
            ]
        );
        assert_eq!(
            words("find a -perm -u+x -exec wc -l {} +"),
            [
                ("find".into(), vec!["a".into(), "-perm".into(), "-u+x".into(), "-exec".into()]),
                ("wc".into(), vec!["-l".into(), "{}".into()])
            ]
        );
    }

    fn cmd(name: &str, options: &[&str]) -> (String, Vec<String>) {
        (name.into(), options.iter().map(|&o| o.into()).collect())
    }

    /// A command that another command runs is credited too, with its own
    /// options, and the wrapper keeps only the options that are its own.
    #[test]
    fn commands_run_by_other_commands_are_credited() {
        assert_eq!(names("find . -name x -exec sed -n 1p {} +"), [cmd("find", &["-name", "-exec"]), cmd("sed", &["-n"])]);
        assert_eq!(
            names("find . -execdir wc -l {} \\; -ok rm -f {} ';' -print"),
            [cmd("find", &["-execdir", "-ok", "-print"]), cmd("wc", &["-l"]), cmd("rm", &["-f"])]
        );
        assert_eq!(names("find . -exec cat {} + -o -name '+'"), [cmd("find", &["-exec", "-o", "-name"]), cmd("cat", &[])]);
        assert_eq!(names("xargs -0 -n 2 -P1 grep -l x < list"), [cmd("xargs", &["-0", "-n", "-P1"]), cmd("grep", &["-l"])]);
        assert_eq!(names("xargs -I {} cp {} out"), [cmd("xargs", &["-I"]), cmd("cp", &[])]);
        assert_eq!(names("xargs -r < list"), [cmd("xargs", &["-r"]), cmd("echo", &[])]);
        assert_eq!(names("env -i LC_ALL=C sort -r x"), [cmd("env", &["-i"]), cmd("sort", &["-r"])]);
        assert_eq!(names("env -u HOME -- tr a b"), [cmd("env", &["-u"]), cmd("tr", &[])]);
        assert_eq!(names("env"), [cmd("env", &[])]);
        assert_eq!(
            names("nice -n -5 nohup timeout -s KILL --kill-after=2 10 time -p -o t sed -n p x"),
            [
                cmd("nice", &["-n", "-5"]),
                cmd("nohup", &[]),
                cmd("timeout", &["-s", "--kill-after"]),
                cmd("time", &["-p", "-o"]),
                cmd("sed", &["-n"]),
            ]
        );
        assert_eq!(names("nice -5 head -n 1 x"), [cmd("nice", &["-5"]), cmd("head", &["-n"])]);
        assert_eq!(names("sh -c 'sort x | uniq -c' > out"), [cmd("sh", &["-c"]), cmd("sort", &[]), cmd("uniq", &["-c"])]);
        assert_eq!(
            names("bsh -ec \"head -n 1 x; tail -n 1 x\""),
            [cmd("bsh", &["-ec"]), cmd("head", &["-n"]), cmd("tail", &["-n"])]
        );
        assert_eq!(
            names("find . -type f -exec sh -c 'wc -c \"$1\"' sh {} ';'"),
            [cmd("find", &["-type", "-exec"]), cmd("sh", &["-c"]), cmd("wc", &["-c"])]
        );
        assert_eq!(names("env echo hi"), [cmd("env", &[]), cmd("echo", &[])]);
        for bad in [
            "find . -exec sed p {}",
            "find . -exec {} ';'",
            "sh x.sh",
            "sh < steps.sh",
            "bsh -e",
            "env -S 'sed p' x",
            "xargs sh -c 'echo $(id)'",
            "nice ./tool",
        ] {
            assert!(commands(bad.as_bytes(), &no_files).is_err(), "{bad}");
        }
    }

    /// A step whose command runs a command chosen at run time is refused:
    /// the header could not name it.
    #[test]
    fn commands_that_run_unnamed_commands_are_refused() {
        let files = |path: &[u8]| -> Option<Vec<u8>> {
            Some(match path {
                b"plain.ed" => b"1,$s/a/b/\n/x/a\nHello! a line of text\n.\nw\nq\n".to_vec(),
                b"bang.ed" => b"2p\n!date\nq\n".to_vec(),
                b"read.ed" => b"$r !ls\nw\n".to_vec(),
                b"plain.sed" => b"s/a/b/\n/x/d\n".to_vec(),
                b"run.sed" => b"/x/ {\n  e date\n}\n".to_vec(),
                b"plain.awk" => b"{ print $1 }\n".to_vec(),
                b"run.awk" => b"END { system(\"date\") }\n".to_vec(),
                _ => return None,
            })
        };
        let refused = |line: &str, why: &str| {
            let error = commands(line.as_bytes(), &files).unwrap_err();
            assert!(error.contains(why), "{line}: {error}");
        };
        refused("awk 'BEGIN { system(\"date\") }'", "awk");
        refused("awk '{ system (\"rm \" $1) }' x", "awk");
        refused("awk '{ print | \"sort\" }' x", "awk");
        refused("awk '{ \"date\" | getline d; print d }' x", "awk");
        refused("awk -f run.awk x", "awk");
        refused("awk -f missing.awk x", "missing.awk");
        refused("sed 's/x/date/e' f", "sed");
        refused("sed -n '1e date' f", "sed");
        refused("sed -e p -e 'e ls' f", "sed");
        refused("sed -ne '$!N;e' f", "sed");
        refused("sed -f run.sed f", "sed");
        refused("sed --file=missing.sed f", "missing.sed");
        refused("ed -s f < bang.ed", "ed");
        refused("ed f < read.ed", "ed");
        refused("cat plain.ed | ed -s f", "ed");
        refused("ex -s -c '!ls' f", "ex");
        refused("split --filter='gzip > $FILE.gz' -l 2 x", "split");
        refused("split -l 2 --fil=cat x", "split");
        refused("sort --compress-program=gzip x", "sort");
        refused("sort --co gzip x", "sort");
        refused("env sort --compress-program=gzip x", "sort");
        refused("sh -c \"awk 'BEGIN { system(\\\"x\\\") }'\"", "awk");
        for fine in [
            "awk -F, '$1 == \"a|b\" || /x|y/ { n = $2 / 2; print n }' f",
            "awk -f plain.awk x",
            "awk '{ printf \"%s system(\\n\", $1 }' x",
            "sed 's/e/E/g;/e/d' f",
            "sed -E 's|^([a-z]+)\\.e .*|\\1 e|' f",
            "sed -n '/10:05/,/10:09/p' f",
            "sed 'y/abc/xyz/;1i\\\nedit' f",
            "sed -f plain.sed f",
            "sed -i.e -e p f",
            "ed -s f < plain.ed",
            "ed -s f",
            "ex -s -c '%s/a/b/' -c wq f",
            "split -l 2 -d x part.",
            "sort --check -- --compress-program",
            "sort -c x",
        ] {
            assert!(commands(fine.as_bytes(), &files).is_ok(), "{fine}: {:?}", commands(fine.as_bytes(), &files));
        }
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
            assert!(commands(bad.as_bytes(), &no_files).is_err(), "{bad}");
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
