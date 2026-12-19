//! Option settings, for `set` and for the shell's own command line.
use crate::{
    ast::Bytes,
    builtins::write_out,
    quote,
    shell::{Flow, Opt, Options, Shell, Unwind, OPTIONS},
};
use bu_diag::TROUBLE;

const SYNOPSIS: &str = "[-abCefhmnuvx] [-o option-name] [--] [arg ...]";

/// What the options said besides their settings.
#[derive(Default)]
pub struct Parsed {
    /// The number of words that were options.
    pub used: usize,
    /// `--` was among them, so even no operands replace the parameters.
    pub ended: bool,
    /// `-o` or `+o` without a name asks for a list.
    pub list: Option<bool>,
    /// Letters only the command line has: `c`, `i`, `l`, and `s`.
    pub invocation: Bytes,
    /// The last setting of job control, which then starts or stops.
    pub monitor: Option<bool>,
}

/// Apply option words. An error is a message without the shell's name.
pub fn parse(shell: &mut Shell, words: &[Bytes], known: &[u8]) -> Result<Parsed, Bytes> {
    let mut parsed = Parsed::default();
    while let Some(word) = words.get(parsed.used) {
        let (on, letters) = match word.split_first() {
            Some((b'-', letters)) => (true, letters),
            Some((b'+', letters)) => (false, letters),
            _ => break,
        };
        if letters.is_empty() && on {
            // A lone hyphen also ends the options, and stops tracing.
            parsed.used += 1;
            if known.is_empty() {
                shell.set_option(Opt::Verbose as usize, false);
                shell.set_option(Opt::XTrace as usize, false);
            }
            break;
        }
        if letters.is_empty() {
            break;
        }
        parsed.used += 1;
        if word == b"--" {
            parsed.ended = true;
            break;
        }
        for &letter in letters {
            if letter == b'o' {
                let Some(name) = words.get(parsed.used) else {
                    parsed.list = Some(on);
                    continue;
                };
                parsed.used += 1;
                set_named(shell, name, on, &mut parsed)?;
            } else if known.contains(&letter) {
                if on || letter != b'c' {
                    parsed.invocation.push(letter);
                }
            } else {
                let index = OPTIONS
                    .iter()
                    .position(|(own, _)| *own == letter && letter != 0);
                let Some(index) = index else {
                    let sign = &word[..1];
                    return Err([sign, &[letter], b": invalid option"].concat());
                };
                change(shell, index, on, &mut parsed);
            }
        }
    }
    Ok(parsed)
}

fn set_named(shell: &mut Shell, name: &[u8], on: bool, parsed: &mut Parsed) -> Result<(), Bytes> {
    let index = OPTIONS.iter().position(|(_, own)| own.as_bytes() == name);
    let Some(index) = index else {
        return Err([name, b": invalid option name"].concat());
    };
    change(shell, index, on, parsed);
    Ok(())
}

fn change(shell: &mut Shell, index: usize, on: bool, parsed: &mut Parsed) {
    if index == Opt::Monitor as usize {
        parsed.monitor = Some(on);
    }
    // An interactive shell that ran no commands could not be left.
    if index != Opt::NoExec as usize || !shell.interactive {
        shell.set_option(index, on);
    }
}

pub fn set(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    if args.len() == 1 {
        let mut list: Vec<_> = shell
            .variables
            .iter()
            .filter_map(|(name, variable)| Some((name, variable.value.as_ref()?)))
            .collect();
        list.sort_unstable();
        let mut text = Vec::new();
        for (name, value) in list {
            text.extend(name);
            text.push(b'=');
            if !value.is_empty() {
                text.extend(quote::word(value));
            }
            text.push(b'\n');
        }
        return write_out(shell, b"set", &text);
    }
    let parsed = match parse(shell, &args[1..], b"") {
        Ok(parsed) => parsed,
        Err(message) => {
            shell.error(&[b"set: ", &message[..]].concat());
            if message.ends_with(b": invalid option") {
                shell.error_text(format!("set: usage: set {SYNOPSIS}\n").as_bytes());
            }
            shell.status = TROUBLE.into();
            return Err(Unwind::Abort);
        }
    };
    match parsed.monitor {
        Some(false) => shell.stop_control(),
        Some(true) if !shell.start_control() => {
            shell.set_option(Opt::Monitor as usize, false);
            shell.error(b"set: no terminal for job control");
            return Ok(1);
        }
        _ => {}
    }
    let rest = &args[1 + parsed.used..];
    if parsed.ended || !rest.is_empty() {
        shell.parameters = rest.to_vec();
    }
    match parsed.list {
        Some(table) => list(shell, table),
        None => Ok(0),
    }
}

/// Go back to earlier settings. Job control starts or stops with its own.
pub fn restore(shell: &mut Shell, options: Options) {
    let control = options[Opt::Monitor as usize];
    let changed = shell.option(Opt::Monitor) != control;
    shell.options = options;
    if changed && !control {
        shell.stop_control();
    } else if changed && !shell.start_control() {
        shell.set_option(Opt::Monitor as usize, false);
    }
}

/// List the settings as a table, or as commands that restore them.
fn list(shell: &mut Shell, table: bool) -> Flow<i32> {
    let mut text = String::new();
    let settings = OPTIONS
        .iter()
        .enumerate()
        .map(|(index, (_, name))| (*name, shell.is_set(index)));
    let mut settings: Vec<_> = settings.collect();
    settings.sort_unstable();
    for (name, on) in settings {
        text.push_str(&if table {
            format!("{name:<15}\t{}\n", if on { "on" } else { "off" })
        } else {
            format!("set {}o {name}\n", if on { '-' } else { '+' })
        });
    }
    write_out(shell, b"set", text.as_bytes())
}
