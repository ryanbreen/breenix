//! `fc`, which lists the command history or runs commands from it again.
//! POSIX.1-2024 XCU fc.
use crate::{
    ast::Bytes,
    builtins::{usage, write_out},
    input::Input,
    quote,
    shell::{Flow, Shell},
};
use bu_diag::FAILURE;

const SYNOPSIS: &str = "[-r] [-e editor] [first [last]] or fc -l [-nr] [first [last]] \
                        or fc -s [old=new] [first]";
/// How many commands `-l` shows without operands.
const SHOWN: i64 = 16;

/// What the options ask for.
#[derive(Default)]
struct Request {
    list: bool,
    plain: bool,
    reverse: bool,
    again: bool,
    editor: Option<Bytes>,
}

/// Read the options. An error is the status, after its message.
fn options<'a>(shell: &Shell, args: &'a [Bytes]) -> Result<(Request, &'a [Bytes]), i32> {
    let mut request = Request::default();
    let mut rest = &args[1..];
    while let Some(mut letters) = rest.first().and_then(|word| word.strip_prefix(b"-")) {
        // `-5` is an operand.
        if letters.first().is_none_or(u8::is_ascii_digit) {
            break;
        }
        rest = &rest[1..];
        if letters == b"-" {
            break;
        }
        while let Some((&letter, after)) = letters.split_first() {
            letters = after;
            match letter {
                b'l' => request.list = true,
                b'n' => request.plain = true,
                b'r' => request.reverse = true,
                b's' => request.again = true,
                b'e' => {
                    let editor = if !letters.is_empty() {
                        std::mem::take(&mut letters)
                    } else if let Some((word, after)) = rest.split_first() {
                        rest = after;
                        word
                    } else {
                        shell.error(b"fc: -e: option requires an argument");
                        return Err(usage(shell, "fc", SYNOPSIS));
                    };
                    request.editor = Some(editor.to_vec());
                }
                _ => {
                    shell.error(&[b"fc: -", &[letter][..], b": invalid option"].concat());
                    return Err(usage(shell, "fc", SYNOPSIS));
                }
            }
        }
    }
    // The older spelling of `-s`.
    if request.editor.as_deref() == Some(b"-") {
        request.again = true;
    }
    Ok((request, rest))
}

/// The value of an operand that is a number and not the start of a command.
fn number(text: &[u8]) -> Option<i64> {
    let digits = match text.first() {
        Some(b'+' | b'-') => &text[1..],
        _ => text,
    };
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let size = digits.iter().fold(0_i64, |size, digit| {
        size.saturating_mul(10)
            .saturating_add((digit - b'0').into())
    });
    Some(if text[0] == b'-' { -size } else { size })
}

/// The commands before the one that runs, by number.
struct Commands {
    first: i64,
    end: i64,
    /// Whether the command that runs has a number too, which is `end`.
    current: bool,
}

impl Commands {
    fn new(shell: &mut Shell) -> Self {
        // A script has no history.
        if shell.session {
            shell.open_history();
        }
        let numbers = shell.history().numbers();
        let current = shell.editing.current && !numbers.is_empty();
        Self {
            first: numbers.start as i64,
            end: numbers.end as i64 - i64::from(current),
            current,
        }
    }

    fn text<'a>(&self, shell: &'a Shell, number: i64) -> &'a [u8] {
        let found = usize::try_from(number).ok();
        let found = found.and_then(|number| shell.history().command_at(number));
        found.unwrap_or_default()
    }

    /// The number that an operand stands for, which can be out of range.
    fn find(&self, shell: &Shell, operand: &[u8], list: bool) -> Option<i64> {
        match number(operand) {
            // `-0` is the command that runs, for a list.
            Some(0) if list && self.current && operand[0] == b'-' => Some(self.end),
            Some(0) => Some(self.end - 1),
            Some(back) if back < 0 => Some(self.end.saturating_add(back)),
            Some(number) => Some(number),
            None => {
                let mut numbers = (self.first..self.end).rev();
                numbers.find(|&number| self.text(shell, number).starts_with(operand))
            }
        }
    }

    fn has(&self, number: i64) -> bool {
        (self.first..self.end).contains(&number)
    }

    /// The oldest or newest command in place of a number out of range. A list
    /// can have the command that runs, if its number asks for it. Without
    /// commands, the result is not in the history either.
    fn clamp(&self, number: i64, list: bool) -> i64 {
        if list && self.current && number == self.end {
            return number;
        }
        number.max(self.first).min(self.end - 1)
    }
}

pub fn fc(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (request, operands) = match options(shell, args) {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    let commands = Commands::new(shell);
    let missing = |shell: &Shell| {
        shell.error(b"fc: no command found");
        Ok(FAILURE.into())
    };
    if request.again && !request.list {
        let mut operands = operands;
        let mut change = None;
        if let Some((word, rest)) = operands.split_first() {
            if let Some(equals) = word.iter().position(|&b| b == b'=') {
                change = Some((&word[..equals], &word[equals + 1..]));
                operands = rest;
            }
        }
        if operands.len() > 1 {
            return Ok(usage(shell, "fc", SYNOPSIS));
        }
        let operand = operands.first().map_or(&b"-1"[..], |word| word);
        let found = commands.find(shell, operand, false);
        let Some(number) = found.filter(|&number| commands.has(number)) else {
            return missing(shell);
        };
        let mut text = commands.text(shell, number).to_vec();
        let lines = text.contains(&b'\n');
        if let Some((old, new)) = change {
            // An empty string is at the start.
            let mut places = 0..=text.len().saturating_sub(old.len());
            if let Some(at) = places.find(|&at| text[at..].starts_with(old)) {
                text.splice(at..at + old.len(), new.iter().copied());
            }
        }
        // With a change, a command of several lines is still one command.
        let saved = lines.then(|| text.clone());
        // The history has no newline at the end, and an empty line there can
        // be the end of a here-document.
        text.push(b'\n');
        return run(shell, text, saved.into_iter().collect());
    }
    if operands.len() > 2 {
        return Ok(usage(shell, "fc", SYNOPSIS));
    }
    let first = match operands.first() {
        Some(operand) => commands.find(shell, operand, request.list),
        None if request.list => Some(commands.end - SHOWN),
        None => Some(commands.end - 1),
    };
    let last = match operands.get(1) {
        Some(operand) => commands.find(shell, operand, request.list),
        None if request.list => Some(commands.end - 1),
        None => first,
    };
    let (Some(first), Some(last)) = (first, last) else {
        return missing(shell);
    };
    // Only a range can reach past the ends.
    let range = request.list || operands.len() == 2;
    if !range && !commands.has(first) {
        return missing(shell);
    }
    let [first, last] = [first, last].map(|number| commands.clamp(number, request.list));
    let (low, high) = (first.min(last), first.max(last));
    let known = |number: &i64| commands.has(*number) || commands.current && *number == commands.end;
    let mut numbers: Vec<_> = (low..=high).filter(known).collect();
    if request.reverse != (first > last) {
        numbers.reverse();
    }
    let mut text = Vec::new();
    let mut saved = Vec::new();
    for number in numbers {
        let command = commands.text(shell, number);
        if !request.list {
            if command.contains(&b'\n') {
                saved.push(command.to_vec());
            }
            text.extend(command);
            text.push(b'\n');
            continue;
        }
        if !request.plain {
            text.extend(number.to_string().as_bytes());
        }
        for line in command.split(|&b| b == b'\n') {
            text.push(b'\t');
            text.extend(line);
            text.push(b'\n');
        }
    }
    if request.list {
        return write_out(shell, b"fc", &text);
    }
    if text.is_empty() {
        return missing(shell);
    }
    shell.forget_current();
    // The argument of `-e` is the name of one utility, but `FCEDIT` is shell
    // text, which can have arguments.
    let named = request.editor.filter(|editor| !editor.is_empty());
    let editor = named.map(|editor| quote::single(&editor));
    let editor = editor.or_else(|| shell.value(b"FCEDIT"));
    let editor = editor.filter(|editor| !editor.is_empty());
    let editor = editor.unwrap_or_else(|| b"ed".to_vec());
    // The file gets its last newline when it is written.
    text.pop();
    match shell.edit_text(&editor, b"fc", &text)? {
        Some(text) => run(shell, text, saved),
        None => Ok(shell.status),
    }
}

/// Run commands that take the place of this one in the history. Each of
/// `saved` is one command where the text still has it.
fn run(shell: &mut Shell, text: Bytes, saved: Vec<Bytes>) -> Flow<i32> {
    shell.forget_current();
    let line = shell.line;
    let result = shell.run(&mut Input::again(text, saved), "");
    shell.line = line;
    result?;
    Ok(shell.status)
}
