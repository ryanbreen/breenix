//! Command aliases. An alias replaces the first word of a command line with
//! its text; the rest of the line follows unchanged. After a replacement the
//! new first word is looked up again, but an alias that has already been used
//! on the line is not, so `alias("ls", "ls -F")` cannot expand itself again.
//! Only an unquoted first word is replaced: `\ls`, `'ls'` and `/bin/ls` run
//! the command itself.
use std::cell::{Cell, RefCell};
use std::collections::BTreeMap;

#[derive(Default)]
pub struct Aliases(BTreeMap<String, String>);

thread_local! {
    static ALIASES: RefCell<Aliases> = RefCell::new(Aliases::default());
    /// Whether the code running is a line typed at an interactive prompt.
    static TYPED: Cell<bool> = const { Cell::new(false) };
}

/// Run `f` on the shell's aliases.
pub fn with<R>(f: impl FnOnce(&mut Aliases) -> R) -> R {
    ALIASES.with(|aliases| f(&mut aliases.borrow_mut()))
}

/// Run `f` as a line typed at an interactive prompt when `typed`, so the
/// `pipe()` stages it runs may start with an alias. Startup files, sourced
/// scripts and script files run outside it and keep their commands.
pub fn typed_line<R>(typed: bool, f: impl FnOnce() -> R) -> R {
    struct Restore(bool);
    impl Drop for Restore {
        fn drop(&mut self) {
            TYPED.with(|t| t.set(self.0));
        }
    }
    let _restore = Restore(TYPED.with(|t| t.replace(typed)));
    f()
}

/// A name the command-line shorthand treats as a command: a letter, then
/// letters, digits, `_`, `-` or `+`.
pub fn valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphabetic())
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '+'))
}

/// `text` as one shell word in single quotes.
pub fn quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

impl Aliases {
    pub fn define(&mut self, name: &str, value: &str) -> Result<(), String> {
        if !valid_name(name) {
            return Err(format!("alias: invalid name {}", quote(name)));
        }
        if value.trim().is_empty() {
            return Err(format!("alias: {name}: empty command"));
        }
        self.0.insert(name.to_string(), value.to_string());
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> bool {
        self.0.remove(name).is_some()
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0.get(name).map(String::as_str)
    }

    pub fn names(&self) -> impl Iterator<Item = &String> {
        self.0.keys()
    }

    /// The definition of `name` in the form the `alias` command accepts.
    pub fn describe(&self, name: &str) -> Option<String> {
        self.get(name).map(|value| format!("alias {name}={}", quote(value)))
    }

    /// `line` with its leading aliases replaced, if its first word names one.
    pub fn expand(&self, line: &[u8]) -> Option<Vec<u8>> {
        let mut line = line.to_vec();
        let mut used: Vec<&str> = Vec::new();
        loop {
            let start = line.iter().position(|b| !b.is_ascii_whitespace()).unwrap_or(line.len());
            let end = line[start..]
                .iter()
                .position(|b| b.is_ascii_whitespace())
                .map_or(line.len(), |n| start + n);
            let word = std::str::from_utf8(&line[start..end]).ok();
            let Some((name, value)) = word.and_then(|w| self.0.get_key_value(w)) else { break };
            if used.contains(&name.as_str()) {
                break;
            }
            used.push(name);
            line.splice(start..end, value.bytes());
        }
        (!used.is_empty()).then_some(line)
    }

    /// The words of one `pipe()` stage. A stage of a typed line whose first
    /// word is an alias runs as if typed, so it splits with the prompt's
    /// quoting; any other stage splits at blanks, as `pipe()` did before.
    pub fn command_words(&self, stage: &str) -> Result<Vec<String>, String> {
        let expanded = TYPED.with(Cell::get).then(|| self.expand(stage.as_bytes())).flatten();
        match expanded {
            Some(line) => {
                let line = String::from_utf8(line).map_err(|_| String::from("pipe: invalid alias text"))?;
                crate::bsh_words::words(&line).map_err(|why| format!("pipe: {why}"))
            }
            None => Ok(stage.split_whitespace().map(String::from).collect()),
        }
    }
}

/// The JavaScript for the shell forms `alias`, `alias name=value... name...`
/// and `unalias name...`, when `cmd` is one of the two.
pub fn builtin_js(cmd: &str, args: &str) -> Option<String> {
    use crate::bsh_words::{js_string, words};
    if cmd != "alias" && cmd != "unalias" {
        return None;
    }
    let words = match words(args) {
        Ok(words) => words,
        Err(why) => return Some(format!("throw new Error({})", js_string(&format!("{cmd}: {why}")))),
    };
    if words.is_empty() {
        return Some(match cmd {
            "alias" => String::from("alias()"),
            _ => String::from(r#"throw new Error("usage: unalias name...")"#),
        });
    }
    let calls = words.iter().map(|word| match word.split_once('=') {
        Some((name, value)) if cmd == "alias" => {
            format!("alias({}, {})", js_string(name), js_string(value))
        }
        _ => format!("{cmd}({})", js_string(word)),
    });
    Some(calls.collect::<Vec<_>>().join("; "))
}
