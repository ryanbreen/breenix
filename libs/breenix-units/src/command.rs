//! Command lines and environments of services, by "COMMAND LINES" of systemd.service(5) and by systemd.exec(5).
use std::collections::BTreeMap;
use std::{iter::Peekable, str::Chars};

pub type Environment = BTreeMap<String, String>;

/// One word of a setting.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    pub text: String,
    /// Neither quotes nor backslashes were in it.
    pub plain: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub struct Unbalanced;

/// The words of `text` without their quotes and escapes, and the ones with an escape that means nothing, which stays.
pub fn words(text: &str) -> Result<(Vec<Word>, Vec<String>), Unbalanced> {
    let (mut found, mut strange) = (Vec::new(), Vec::new());
    let mut chars = text.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_ascii_whitespace()).is_some() {}
        if chars.peek().is_none() { return Ok((found, strange)); }
        let mut word = Word { text: String::new(), plain: true };
        let (mut quote, mut odd) = (None, false);
        while let Some(c) = chars.next_if(|c| quote.is_some() || !c.is_ascii_whitespace()) {
            match c {
                '\\' => {
                    word.plain = false;
                    if chars.peek().is_none() { break; }
                    let mut after = chars.clone();
                    if let Some(c) = escaped(&mut after) {
                        chars = after;
                        word.text.push(c);
                    } else {
                        word.text.push('\\');
                        word.text.extend(chars.next());
                        odd = true;
                    }
                }
                _ if quote == Some(c) => quote = None,
                '"' | '\'' if quote.is_none() => (quote, word.plain) = (Some(c), false),
                _ => word.text.push(c),
            }
        }
        if quote.is_some() { return Err(Unbalanced); }
        if odd { strange.push(word.text.clone()); }
        found.push(word);
    }
}

/// The character that an escape after a backslash stands for.
fn escaped(chars: &mut Peekable<Chars>) -> Option<char> {
    let first = chars.next()?;
    let mut code = |start: u32, digits: usize, radix: u32| {
        let mut value = start;
        for _ in 0..digits { value = value * radix + chars.next()?.to_digit(radix)?; }
        char::from_u32(value).filter(|&c| c != '\0')
    };
    match first {
        'a' => Some('\x07'),
        'b' => Some('\x08'),
        'f' => Some('\x0c'),
        'n' => Some('\n'),
        'r' => Some('\r'),
        't' => Some('\t'),
        'v' => Some('\x0b'),
        's' => Some(' '),
        '\\' | '"' | '\'' | ';' => Some(first),
        // A byte above 0x7f is no character of its own.
        'x' => code(0, 2, 16).filter(char::is_ascii),
        'u' => code(0, 4, 16),
        'U' => code(0, 8, 16),
        '0' | '1' => code(first.to_digit(8)?, 2, 8),
        _ => None,
    }
}

/// One command of a service.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Command {
    /// An absolute path, or a name that is looked for when the command runs.
    pub path: String,
    /// The words with the first one, which is the program's name for itself.
    pub words: Vec<String>,
    /// `-`: a failure is none.
    pub ignore: bool,
    /// `:`: variables stay as they are written.
    pub literal: bool,
    /// `+`: the credentials, limits of rights, and folders of its own that the unit sets do not hold.
    pub full: bool,
    /// `!`: only the user and the group do not hold.
    pub elevated: bool,
}

/// The commands of a line. The text of an error names what is wrong with it. `expand` replaces specifiers.
pub fn commands(line: &str, expand: &dyn Fn(&str) -> Result<String, String>, note: &mut dyn FnMut(String)) -> Result<Vec<Command>, String> {
    let (all, strange) = words(line).map_err(|_| format!("Unbalanced quoting, ignoring: \"{line}\""))?;
    for word in strange { note(format!("Ignoring unknown escape sequences: \"{word}\"")); }
    let mut found = Vec::new();
    for part in all.split(|word| word.plain && word.text == ";") {
        let Some((first, rest)) = part.split_first() else { continue };
        let mut command = Command::default();
        let mut own_name = false;
        let mut path = first.text.as_str();
        // Each prefix stands once, and only one of those that say how much the program may do.
        while let Some(c) = path.chars().next() {
            let more = !command.full && !command.elevated;
            match c {
                '-' if !command.ignore => command.ignore = true,
                '@' if !own_name => own_name = true,
                ':' if !command.literal => command.literal = true,
                '+' if more => command.full = true,
                '!' if more => {
                    command.elevated = true;
                    // `!!` says the same where the kernel has ambient capabilities.
                    path = path[1..].strip_prefix('!').map_or(path, |_| &path[1..]);
                }
                _ => break,
            }
            path = &path[1..];
        }
        command.path = expand(path)?;
        let name = !command.path.contains('/');
        let fine = if name { ![".", "..", ""].contains(&command.path.as_str()) } else { command.path.starts_with('/') && !command.path.ends_with('/') };
        if !fine { return Err(format!("Neither a valid executable name nor an absolute path: {}", command.path)); }
        if !own_name { command.words.push(command.path.clone()); }
        for word in rest { command.words.push(expand(&word.text)?); }
        if command.words.is_empty() { return Err(format!("Missing argument 0 for: {}", command.path)); }
        found.push(command);
    }
    Ok(found)
}

pub fn is_variable(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes.next().is_some_and(|b| b.is_ascii_alphabetic() || b == b'_') && bytes.all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

impl Command {
    /// The words that the program gets, and the names of variables that are not set or are no names.
    pub fn arguments(&self, environment: &Environment) -> (Vec<String>, Vec<String>) {
        if self.literal { return (self.words.clone(), Vec::new()); }
        let (mut out, mut missing) = (Vec::new(), Vec::new());
        let mut value = |name: &str| {
            let found = environment.get(name).filter(|_| is_variable(name));
            if found.is_none() { missing.push(name.to_string()); }
            found.map_or("", String::as_str)
        };
        for (index, word) in self.words.iter().enumerate() {
            let name = word.strip_prefix('$').filter(|name| index > 0 && !name.starts_with(['$', '{']));
            if let Some(name) = name {
                // Words of the value that quotes hold together stay together.
                match words(value(name)) {
                    Ok((words, _)) => out.extend(words.into_iter().map(|word| word.text)),
                    Err(Unbalanced) => out.push(value(name).into()),
                }
                continue;
            }
            let mut text = String::new();
            let mut rest = word.as_str();
            while let Some(at) = rest.find('$') {
                text += &rest[..at];
                rest = &rest[at + 1..];
                let braces = rest.strip_prefix('{').and_then(|tail| tail.split_once('}'));
                if let Some(tail) = rest.strip_prefix('$') {
                    text.push('$');
                    rest = tail;
                } else if let Some((name, tail)) = braces {
                    text += value(name);
                    rest = tail;
                } else {
                    text.push('$');
                }
            }
            out.push(text + rest);
        }
        (out, missing)
    }
}

/// `NAME=VALUE` words of `Environment=`, and those that are none.
pub fn assignments(text: &str) -> Result<(Vec<(String, String)>, Vec<String>), Unbalanced> {
    let (mut set, mut wrong) = (Vec::new(), Vec::new());
    for word in words(text)?.0 {
        match word.text.split_once('=').filter(|(name, _)| is_variable(name)) {
            Some((name, value)) => set.push((name.into(), value.into())),
            None => wrong.push(word.text),
        }
    }
    Ok((set, wrong))
}

/// The text of a file that `EnvironmentFile=` names.
pub fn environment_file(text: &str) -> Vec<(String, String)> {
    let mut set = Vec::new();
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() {
        while chars.next_if(|c| c.is_ascii_whitespace()).is_some() {}
        if chars.peek().is_some_and(|c| "#;".contains(*c)) {
            // A comment goes on where its line ends with a backslash.
            let mut slash = false;
            for c in chars.by_ref() {
                if c == '\n' && !slash { break; }
                slash = c == '\\' && !slash;
            }
            continue;
        }
        let mut name = String::new();
        while let Some(c) = chars.next_if(|&c| c != '=' && c != '\n') { name.push(c); }
        if chars.next() != Some('=') { continue; }
        while chars.next_if(|&c| c == ' ' || c == '\t').is_some() {}
        let mut value = String::new();
        // How much of the value stays although it ends in blanks.
        let mut kept = 0;
        while let Some(c) = chars.next() {
            match c {
                '\n' => break,
                '\'' => { while let Some(c) = chars.next().filter(|&c| c != '\'') { value.push(c); } kept = value.len(); }
                '"' => {
                    while let Some(c) = chars.next().filter(|&c| c != '"') {
                        match (c, chars.peek()) {
                            ('\\', Some('\n')) => { chars.next(); }
                            ('\\', Some(&next)) if "\"\\`$".contains(next) => { value.push(next); chars.next(); }
                            _ => value.push(c),
                        }
                    }
                    kept = value.len();
                }
                '\\' => {
                    if let Some(next) = chars.next().filter(|&c| c != '\n') { value.push(next); kept = value.len(); }
                }
                c => value.push(c),
            }
        }
        value.truncate(value.trim_end().len().max(kept));
        if is_variable(name.trim_end()) && !value.contains('\0') { set.push((name.trim_end().into(), value)); }
    }
    set
}

#[cfg(test)]
mod tests {
    use super::*;

    fn environment() -> Environment {
        let (set, wrong) = assignments(r#""A=one two" B=b C="" "D=q\"x" E='y z' X"#).unwrap();
        assert_eq!(wrong, ["X"]);
        set.into_iter().collect()
    }

    /// The words that each command gets, joined by `|`, as echo(1) had them on Debian.
    #[test]
    fn command_lines_as_debian_reads_them() {
        let expand = |text: &str| Ok(text.to_string());
        for (line, expected) in [
            (r#"/bin/echo a  b "c d" 'e f' g"h i""#, "a|b|c d|e f|gh i"),
            (r#"/bin/echo "a b"c"#, "a bc"),
            (r#"/bin/echo a\ b \x41 \101 \t. "\s" \\ \""#, "a\\ b|A|A|\t.| |\\|\""),
            (r"/bin/echo one ; /bin/echo two \; three", "one\ntwo|;|three"),
            (r#"/bin/echo $A ${A} "$A" "${A}" x${A}y x$A $C ${C} "$C" $NONE ${NONE} $$A $${A}"#,
                "one|two|one two|one|two|one two|xone twoy|x$A|||$A|${A}"),
            (r#"-@/bin/sh sh0 -c "echo $0 $1" foo"#, "-c|echo $0 $1|foo"),
            (r#"/bin/echo é "ü\u00e9" \x4"#, "é|üé|\\x4"),
            ("/bin/echo 'it''s'", "its"),
            (":/bin/echo $A ${A} $$", "$A|${A}|$$"),
            (r#"/bin/echo "" ''"#, "|"),
            ("/bin/echo a ;", "a"),
            ("; /bin/echo a", "a"),
            ("echo hi", "hi"),
            (r#"/bin/echo $A$B ${A}${B} $A-x "$B c""#, "one twob"),
            ("+/bin/echo a", "a"),
            ("!!/bin/echo a", "a"),
            (r#"/bin/echo $1 ${1A} $_x ${a.b} $ $- "${""#, "||${"),
        ] {
            let found = commands(line, &expand, &mut |_| {}).unwrap_or_else(|e| panic!("{line}: {e}"));
            let run: Vec<String> = found.iter().map(|c| c.arguments(&environment()).0[1..].join("|")).collect();
            assert_eq!(run.join("\n"), expected, "{line}");
        }
        for line in ["/bin/echo a\"b", "./echo hi", "+!/bin/echo a", "@/bin/echo", "/bin/"] {
            assert!(commands(line, &expand, &mut |_| {}).is_err(), "{line}");
        }
        let found = commands("-@/bin/sh sh0 -c x", &expand, &mut |_| {}).unwrap();
        assert!(found[0].ignore && found[0].path == "/bin/sh" && found[0].words[0] == "sh0");
    }

    #[test]
    fn words_of_a_value_keep_their_quotes_together() {
        let set = BTreeMap::from([("T".to_string(), "'two two' too".to_string())]);
        let found = commands("/bin/echo $T ${T}", &|t| Ok(t.into()), &mut |_| {}).unwrap();
        assert_eq!(found[0].arguments(&set).0[1..], ["two two", "too", "'two two' too"]);
    }

    #[test]
    fn environment_files() {
        let set = environment_file("# c \\\nmore=1\n;x\nA=1\nB = two words  \nC='a b'\nD=\"x\\\"y\\z\"\n9=no\nE=a\\\nb\nF=\nG\nH='q'r");
        let shown: Vec<String> = set.iter().map(|(name, value)| format!("{name}={value}")).collect();
        assert_eq!(shown, ["A=1", "B=two words", "C=a b", "D=x\"y\\z", "E=ab", "F=", "H=qr"]);
    }
}
