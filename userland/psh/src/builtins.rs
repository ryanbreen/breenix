//! Built-in utilities, POSIX.1-2024 XCU 2.15 and the pages it names.
use crate::{
    ast::Bytes,
    condition::MATCHES,
    directory, exec,
    exec::{Found, Lookup},
    fc,
    input::{Host, Input},
    jobs, options,
    parser::{is_keyword, is_name},
    pattern::Charset,
    quote,
    script::Script,
    shell::{read_part, write_all, End, Flow, Opt, Shell, Unwind},
    traps, umask,
};
use bu_diag::{file_error, NOT_FOUND, TROUBLE};
use bu_fmt::escape;
use bu_sys::{
    screen::poll_input,
    shell::{self as sys, Limit},
    signal::{Signal, SignalSet, SIGALRM, SIGPIPE},
    terminal::lflag,
    terminal_attributes,
};
use std::{
    ffi::{OsStr, OsString},
    fs::File,
    io,
    os::{
        fd::AsFd,
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::FileTypeExt,
        },
    },
    path::Path,
    process::ExitCode,
    time::{Duration, Instant},
};

pub struct Builtin {
    name: &'static str,
    /// Found before functions, and an error in it ends a script.
    pub special: bool,
    pub run: fn(&mut Shell, &[Bytes]) -> Flow<i32>,
}

const fn special(name: &'static str, run: fn(&mut Shell, &[Bytes]) -> Flow<i32>) -> Builtin {
    Builtin {
        name,
        special: true,
        run,
    }
}
const fn regular(name: &'static str, run: fn(&mut Shell, &[Bytes]) -> Flow<i32>) -> Builtin {
    Builtin {
        name,
        special: false,
        run,
    }
}

static BUILTINS: [Builtin; 40] = [
    special(".", dot),
    special(":", |_, _| Ok(0)),
    regular("[", |shell, args| {
        utility(shell, args, |argv| {
            test_expr::run_with_args(true, env!("CARGO_PKG_VERSION"), argv)
        })
    }),
    regular("alias", alias),
    regular("bg", jobs::bg),
    special("break", |shell, args| {
        leave_loop(shell, args, Unwind::Break)
    }),
    regular("cd", directory::cd),
    regular("command", command),
    special("continue", |shell, args| {
        leave_loop(shell, args, Unwind::Continue)
    }),
    regular("echo", echo),
    special("eval", eval),
    special("exec", exec_command),
    special("exit", exit),
    special("export", |shell, args| attribute(shell, args, false)),
    regular("false", |_, _| Ok(1)),
    regular("fc", fc::fc),
    regular("fg", jobs::fg),
    regular("getopts", getopts),
    regular("hash", hash),
    regular("jobs", jobs::jobs),
    regular("kill", jobs::kill),
    regular("local", local),
    regular("printf", |shell, args| {
        utility(shell, args, printf::builtin)
    }),
    regular("pwd", directory::pwd),
    regular("read", read),
    special("readonly", |shell, args| attribute(shell, args, true)),
    special("return", return_),
    special("set", options::set),
    special("shift", shift),
    special("source", dot),
    regular("test", |shell, args| {
        // As a built-in, the utility has no options of its own.
        utility(shell, args, test_expr::main)
    }),
    special("times", times),
    special("trap", traps::trap),
    regular("true", |_, _| Ok(0)),
    regular("type", type_),
    regular("ulimit", ulimit),
    regular("umask", umask::run),
    regular("unalias", unalias),
    special("unset", unset),
    regular("wait", jobs::wait),
];

pub fn find(name: &[u8]) -> Option<&'static Builtin> {
    BUILTINS.iter().find(|b| b.name.as_bytes() == name)
}

/// End a script with a status, after the message is written.
pub fn failed(shell: &mut Shell, status: u8) -> Unwind {
    shell.status = status.into();
    Unwind::Abort
}

/// The result of a special built-in that tried each operand. One that was not
/// valid is an error of the utility, which ends a script.
fn all_valid(shell: &mut Shell, valid: bool) -> Flow<i32> {
    if valid {
        Ok(0)
    } else {
        Err(failed(shell, 1))
    }
}

pub fn write_out(shell: &Shell, name: &[u8], text: &[u8]) -> Flow<i32> {
    if let Err(error) = write_all(1, text) {
        if shell.traps.ending() == Some(SIGPIPE) {
            // The signal ends the shell, which is silent then.
            return Ok(1);
        }
        let reason = format!("write error: {}", file_error(&error));
        shell.error_about(name, &reason);
        return Ok(1);
    }
    Ok(0)
}

pub fn usage(shell: &Shell, name: &str, synopsis: &str) -> i32 {
    shell.error_text(format!("{name}: usage: {name} {synopsis}\n").as_bytes());
    TROUBLE.into()
}

/// Read the option letters of a built-in, up to the first operand. Returns
/// the letters and the operands, or the status after an unknown one.
pub fn letters<'a>(
    shell: &Shell,
    args: &'a [Bytes],
    known: &[u8],
    synopsis: &str,
) -> Result<(Bytes, &'a [Bytes]), i32> {
    let mut found = Vec::new();
    let mut rest = &args[1..];
    while let Some(word) = rest.first() {
        if word == b"--" {
            rest = &rest[1..];
            break;
        }
        let Some(group) = word.strip_prefix(b"-").filter(|g| !g.is_empty()) else {
            break;
        };
        if let Some(bad) = group.iter().find(|b| !known.contains(b)) {
            let name = String::from_utf8_lossy(&args[0]);
            let reason = [&b": -"[..], &[*bad], b": invalid option"].concat();
            shell.error(&[name.as_bytes(), &reason].concat());
            return Err(usage(shell, &name, synopsis));
        }
        found.extend(group);
        rest = &rest[1..];
    }
    Ok((found, rest))
}

/// Run a command of ours inside the shell.
fn utility(
    shell: &mut Shell,
    args: &[Bytes],
    run: impl FnOnce(std::vec::IntoIter<OsString>) -> ExitCode,
) -> Flow<i32> {
    let argv: Vec<_> = args.iter().cloned().map(OsString::from_vec).collect();
    // The command chooses the default action of SIGPIPE for itself, which must
    // not end a shell that has another one.
    let mut pipe = SignalSet::default();
    if shell.traps.changed(SIGPIPE) {
        pipe.insert(Signal::PIPE);
    }
    let old = pipe.block();
    let code = run(argv.into_iter());
    bu_sys::restore_sigpipe();
    shell.traps.reset(SIGPIPE);
    let _ = old.and_then(SignalSet::restore);
    let status = (0..=u8::MAX).find(|&n| code == ExitCode::from(n));
    Ok(status.unwrap_or(1).into())
}

pub fn number(text: &[u8]) -> Option<i64> {
    let text = std::str::from_utf8(text).ok()?.trim();
    text.strip_prefix('+').unwrap_or(text).parse().ok()
}

fn numeric(shell: &Shell, args: &[Bytes]) -> Option<i64> {
    let value = number(&args[1]);
    if value.is_none() {
        let subject = [&args[0][..], b": ", &args[1]].concat();
        shell.error_about(&subject, "numeric argument required");
    }
    value
}

/// Drop the `--` that a special built-in may have.
pub fn operands(args: &[Bytes]) -> Vec<Bytes> {
    let mut args = args.to_vec();
    if args.get(1).is_some_and(|a| a == b"--") {
        args.remove(1);
    }
    args
}

fn leave_loop(shell: &mut Shell, args: &[Bytes], unwind: fn(usize) -> Unwind) -> Flow<i32> {
    let args = operands(args);
    if shell.loops == 0 {
        return Ok(0);
    }
    let mut count = 1;
    if args.len() > 1 {
        match numeric(shell, &args) {
            None => return Err(failed(shell, 128)),
            Some(n) if n < 1 => {
                let subject = [&args[0][..], b": ", &args[1]].concat();
                shell.error_about(&subject, "loop count out of range");
                shell.status = 1;
                return Err(Unwind::Break(shell.loops));
            }
            Some(n) => count = usize::try_from(n).unwrap_or(usize::MAX),
        }
    }
    shell.status = 0;
    Err(unwind(count.min(shell.loops)))
}

fn exit(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    if shell.interactive {
        shell.error_text(b"exit\n");
    }
    let args = operands(args);
    if args.len() > 1 {
        shell.status = match numeric(shell, &args) {
            Some(n) => (n & 0xff) as i32,
            None => TROUBLE.into(),
        };
    } else if let Some((status, _)) = shell.trapped {
        shell.status = status;
    }
    if !shell.may_leave() {
        return Ok(1);
    }
    Err(Unwind::Exit)
}

fn return_(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let args = operands(args);
    if shell.returns == 0 {
        shell.error(b"return: can only `return' from a function or sourced script");
        return Err(failed(shell, TROUBLE));
    }
    if args.len() > 1 {
        shell.status = match numeric(shell, &args) {
            Some(n) => (n & 0xff) as i32,
            None => TROUBLE.into(),
        };
    } else if let Some((status, returns)) = shell.trapped {
        // In a function that the action calls, this does not end the action.
        if shell.returns == returns {
            shell.status = status;
        }
    }
    Err(Unwind::Return)
}

fn shift(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let args = operands(args);
    let count = if args.len() > 1 {
        match numeric(shell, &args) {
            Some(n) => n,
            None => return Ok(1),
        }
    } else {
        1
    };
    match usize::try_from(count) {
        Ok(n) if n <= shell.parameters.len() => {
            shell.parameters.drain(..n);
            Ok(0)
        }
        _ => {
            let subject = [b"shift: ", count.to_string().as_bytes()].concat();
            shell.error_about(&subject, "shift count out of range");
            Ok(1)
        }
    }
}

fn eval(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let text = operands(args)[1..].join(&b' ');
    let line = shell.line.max(1);
    shell.run(&mut Input::text(text, line), "eval")?;
    Ok(shell.status)
}

/// Find the first readable file in `PATH`. Unlike a command, it need not be
/// executable.
fn open_in_path(shell: &Shell, name: &[u8]) -> io::Result<Script> {
    let path = shell.value(b"PATH").unwrap_or_default();
    let mut result: io::Result<Script> = Err(io::ErrorKind::NotFound.into());
    for candidate in exec::candidates(name, &path) {
        if !Path::new(OsStr::from_bytes(&candidate)).is_file() {
            continue;
        }
        let script = Script::open(&candidate);
        if script.is_ok() {
            return script;
        }
        // Say why the first one was passed over, if there is no other.
        if matches!(&result, Err(error) if error.kind() == io::ErrorKind::NotFound) {
            result = script;
        }
    }
    result
}

/// `.`, and `source`, which POSIX leaves to the shell.
fn dot(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let args = operands(args);
    let Some(name) = args.get(1) else {
        let command = String::from_utf8_lossy(&args[0]);
        shell.error(format!("{command}: filename argument required").as_bytes());
        usage(shell, &command, "filename [arguments]");
        return Err(failed(shell, TROUBLE));
    };
    let script = if name.contains(&b'/') {
        Script::open(name)
    } else {
        open_in_path(shell, name)
    };
    let script = match script {
        Ok(script) => script,
        Err(error) => {
            shell.error_about(name, &file_error(&error));
            return Err(failed(shell, 1));
        }
    };
    let parameters =
        (args.len() > 2).then(|| std::mem::replace(&mut shell.parameters, args[2..].to_vec()));
    let source = std::mem::replace(&mut shell.source, name.clone());
    let line = shell.line;
    shell.returns += 1;
    shell.scripts.push(script);
    let mut input = Input::script();
    let result = shell.run(&mut input, "");
    shell.scripts.pop();
    shell.returns -= 1;
    shell.line = line;
    shell.source = source;
    if let Some(parameters) = parameters {
        shell.parameters = parameters;
    }
    if input.failed.is_some() {
        // Unlike the shell's own input, this is an error of the utility.
        return Err(failed(shell, 1));
    }
    match result {
        Err(Unwind::Return) => {}
        result => result?,
    }
    Ok(shell.status)
}

fn exec_command(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let args = operands(args);
    if args.len() == 1 {
        shell.keeps_redirects = true;
        return Ok(0);
    }
    let found = shell.look_up(&args[1]);
    if let Found::Nothing = found {
        let name = [b"exec: ", &args[1][..]].concat();
        shell.error_about(&name, "not found");
        shell.status = NOT_FOUND.into();
    } else {
        // A program that takes the shell's place also gets its group.
        let control = shell.control;
        shell.stop_control();
        shell.execute(&args[1..], found)?;
        if control {
            shell.start_control();
        }
    }
    Err(Unwind::Abort)
}

/// `export` and `readonly`.
fn attribute(shell: &mut Shell, args: &[Bytes], readonly: bool) -> Flow<i32> {
    let (synopsis, known): (_, &[u8]) = if readonly {
        ("[name[=value] ...] or readonly -p", b"p")
    } else {
        ("[-n] [name[=value] ...] or export -p", b"np")
    };
    let (letters, names) = match letters(shell, args, known, synopsis) {
        Ok(found) => found,
        Err(_) => return Err(failed(shell, TROUBLE)),
    };
    if names.is_empty() {
        let mut list: Vec<_> = shell
            .variables
            .iter()
            .filter(|(_, v)| if readonly { v.readonly } else { v.export })
            .collect();
        list.sort_unstable_by_key(|(name, _)| *name);
        let mut text = Vec::new();
        for (name, variable) in list {
            text.extend([&args[0][..], b" ", name].concat());
            if let Some(value) = &variable.value {
                text.push(b'=');
                text.extend(quote::double(value));
            }
            text.push(b'\n');
        }
        return write_out(shell, &args[0], &text);
    }
    let mut valid = true;
    for word in names {
        let end = word.iter().position(|&b| b == b'=');
        let name = &word[..end.unwrap_or(word.len())];
        if !is_name(name) {
            let mut command = String::from_utf8_lossy(&args[0]).into_owned();
            command.push_str(": ");
            shell.error(&[command.as_bytes(), b"`", word, b"': not a valid identifier"].concat());
            valid = false;
            continue;
        }
        if let Some(end) = end {
            shell.assign(name, word[end + 1..].to_vec())?;
        }
        let variable = shell.variable(name);
        if readonly {
            variable.readonly = true;
        } else {
            variable.export = !letters.contains(&b'n');
        }
    }
    all_valid(shell, valid)
}

/// Keep variables, or with `-` the settings, to the function that runs. POSIX
/// leaves `local` to the shell, and scripts for sh use it.
fn local(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let names = match letters(shell, args, b"", "name[=value] ...") {
        Ok((_, names)) => names,
        Err(status) => return Ok(status),
    };
    let Some(depth) = shell.frames.len().checked_sub(1) else {
        shell.error(b"local: can only be used in a function");
        return Ok(1);
    };
    let mut status = 0;
    for word in names {
        if word == b"-" {
            let options = shell.options;
            shell.frames[depth].options.get_or_insert(options);
            continue;
        }
        let end = word.iter().position(|&b| b == b'=');
        let name = &word[..end.unwrap_or(word.len())];
        if !is_name(name) {
            shell.error(&[b"local: `", &word[..], b"': not a valid identifier"].concat());
            status = 1;
            continue;
        }
        let old = shell.variables.get(name).cloned();
        if old.as_ref().is_some_and(|variable| variable.readonly) {
            shell.error_about(&[b"local: ", name].concat(), "readonly variable");
            status = 1;
            continue;
        }
        // In `x=1 local x` the name keeps that value, and what the caller gets
        // back is the variable from before the assignment.
        let frame = &mut shell.frames[depth];
        let assigned = shell.temporary[frame.temporary..]
            .iter_mut()
            .filter_map(|entry| entry.take_if(|(known, _)| known == name))
            .reduce(|oldest, _| oldest);
        if !frame.outer.iter().any(|(known, _)| known == name) {
            let given = assigned.is_some() || frame.given.iter().any(|known| known == name);
            let old = assigned.map_or(old, |(_, before)| before);
            frame.outer.push((name.to_vec(), old));
            if name == b"OPTIND" {
                frame.getopts = Some(shell.getopts.clone());
                shell.getopts.1 = 0;
            }
            if name == b"PATH" {
                shell.hashed.clear();
            }
            if !given {
                // It has no value yet. It still goes to the environment.
                shell.variable(name).value = None;
            }
        }
        if let Some(end) = end {
            shell.assign(name, word[end + 1..].to_vec())?;
        }
    }
    Ok(status)
}

fn unset(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let Ok((letters, names)) = letters(shell, args, b"fv", "[-f] [-v] [name ...]") else {
        return Err(failed(shell, TROUBLE));
    };
    let mut valid = true;
    for name in names {
        if letters.contains(&b'f') {
            shell.functions.remove(name);
            continue;
        }
        if !shell.check_name("unset", name) {
            valid = false;
            continue;
        }
        match shell.variables.get(name) {
            Some(variable) if variable.readonly => {
                let subject = [b"unset: ", &name[..]].concat();
                shell.error_about(&subject, "cannot unset: readonly variable");
                valid = false;
            }
            Some(_) => {
                shell.variables.remove(name);
                if name == b"PATH" {
                    shell.hashed.clear();
                }
                if name == MATCHES {
                    shell.matches.clear();
                }
            }
            // Without an option a name can also be a function's.
            None if letters.is_empty() => drop(shell.functions.remove(name)),
            None => {}
        }
    }
    all_valid(shell, valid)
}

fn times(shell: &mut Shell, _: &[Bytes]) -> Flow<i32> {
    let seconds = match sys::times() {
        Ok(seconds) => seconds,
        Err(error) => {
            shell.error_about(b"times", &file_error(&error));
            return Ok(1);
        }
    };
    let clock = |s: f64| format!("{}m{:.3}s", (s / 60.0) as u64, s % 60.0);
    let [a, b, c, d] = seconds.map(clock);
    write_out(shell, b"times", format!("{a} {b}\n{c} {d}\n").as_bytes())
}

fn echo(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let mut words = &args[1..];
    let (mut newline, mut escapes) = (true, false);
    while let Some(flags) = words.first().and_then(|w| w.strip_prefix(b"-")) {
        if flags.is_empty() || !flags.iter().all(|b| b"neE".contains(b)) {
            break;
        }
        for flag in flags {
            match flag {
                b'n' => newline = false,
                flag => escapes = *flag == b'e',
            }
        }
        words = &words[1..];
    }
    let mut text = words.join(&b' ');
    if escapes {
        let source = std::mem::take(&mut text);
        // Writing to memory cannot fail. `\c` also drops the newline.
        newline &= escape::expand(&mut text, &source, escape::Mode::Echo).unwrap_or(true);
    }
    text.extend(newline.then_some(b'\n'));
    write_out(shell, b"echo", &text)
}

fn alias_line(name: &[u8], value: &[u8]) -> Bytes {
    [name, b"=", &quote::single(value), b"\n"].concat()
}

fn alias(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (letters, names) = match letters(shell, args, b"p", "[-p] [name[=value] ... ]") {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    let mut text = Vec::new();
    if names.is_empty() || !letters.is_empty() {
        for (name, value) in &shell.aliases {
            let prefix: &[u8] = if letters.is_empty() { b"" } else { b"alias " };
            text.extend([prefix, &alias_line(name, value)].concat());
        }
    }
    let mut status = 0;
    for word in names {
        let end = word.iter().skip(1).position(|&b| b == b'=');
        if let Some(end) = end {
            let (name, value) = (&word[..=end], &word[end + 2..]);
            if name.iter().any(|b| b" \t\n/$`='\"\\&;()<>|".contains(b)) {
                let subject = [b"alias: `", name, b"'"].concat();
                shell.error_about(&subject, "invalid alias name");
                status = 1;
            } else {
                shell.aliases.insert(name.to_vec(), value.to_vec());
            }
        } else if let Some(value) = shell.aliases.get(word) {
            text.extend(alias_line(word, value));
        } else {
            shell.error_about(&[b"alias: ", &word[..]].concat(), "not found");
            status = 1;
        }
    }
    Ok(write_out(shell, b"alias", &text)?.max(status))
}

fn unalias(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    const SYNOPSIS: &str = "[-a] name [name ...]";
    let (letters, names) = match letters(shell, args, b"a", SYNOPSIS) {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    if !letters.is_empty() {
        shell.aliases.clear();
        return Ok(0);
    }
    if names.is_empty() {
        return Ok(usage(shell, "unalias", SYNOPSIS));
    }
    let mut status = 0;
    for name in names {
        if shell.aliases.remove(name).is_none() {
            shell.error_about(&[b"unalias: ", &name[..]].concat(), "not found");
            status = 1;
        }
    }
    Ok(status)
}

/// The utilities POSIX keeps in one place, for `command -p`.
pub const STANDARD_PATH: &[u8] = b"/usr/bin:/bin";

fn command(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (letters, words) = match letters(shell, args, b"pvV", "[-pVv] command [arg ...]") {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    let standard = letters.contains(&b'p');
    if let Some(&verbose) = letters.iter().rfind(|b| b"vV".contains(b)) {
        let mut status = i32::from(!words.is_empty());
        for word in words {
            if describe(shell, word, b"command", verbose == b'V', standard)? {
                status = 0;
            }
        }
        return Ok(status);
    }
    let Some(name) = words.first() else {
        return Ok(0);
    };
    if standard && find(name).is_none() {
        let found = exec::search(name, STANDARD_PATH);
        shell.external(words, &[], found, false)?;
        return Ok(shell.status);
    }
    let is_special = find(name).is_some_and(|b| b.special);
    match shell.run_words(words.to_vec(), &[], &[], Lookup::NoFunctions, false) {
        // An error in a special built-in no longer ends the shell.
        Err(Unwind::Abort) if is_special => Ok(shell.status),
        result => result.map(|()| shell.status),
    }
}

fn type_(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let names = operands(args);
    let mut status = 0;
    for name in &names[1..] {
        if !describe(shell, name, b"type", true, false)? {
            status = 1;
        }
    }
    Ok(status)
}

/// Say what a command name means, and report whether it means anything.
fn describe(
    shell: &mut Shell,
    name: &[u8],
    command: &[u8],
    verbose: bool,
    standard: bool,
) -> Flow<bool> {
    let says = |text: &str| [name, b" is ", text.as_bytes(), b"\n"].concat();
    let plain = [name, b"\n"].concat();
    let text = if let Some(value) = shell.alias(name) {
        if verbose {
            [name, b" is aliased to `", &value, b"'\n"].concat()
        } else {
            [b"alias ", &alias_line(name, &value)[..]].concat()
        }
    } else if is_keyword(name) {
        if verbose {
            says("a shell keyword")
        } else {
            plain
        }
    } else if find(name).is_some_and(|b| b.special) {
        if verbose {
            says("a special shell builtin")
        } else {
            plain
        }
    } else if shell.functions.contains_key(name) {
        if verbose {
            says("a function")
        } else {
            plain
        }
    } else if find(name).is_some() {
        if verbose {
            says("a shell builtin")
        } else {
            plain
        }
    } else {
        let remembers = !standard && shell.option(Opt::HashAll);
        let hashed = shell.hashed.get(name).filter(|_| remembers);
        let hashed = hashed.map(|(path, _)| path.clone());
        let path = if standard {
            STANDARD_PATH.to_vec()
        } else {
            shell.value(b"PATH").unwrap_or_default()
        };
        match (hashed, exec::search(name, &path)) {
            (Some(path), _) if verbose => [name, b" is hashed (", &path[..], b")\n"].concat(),
            (_, Found::Path(mut path)) if exec::is_executable(&path) => {
                // Both reference shells preserve explicit paths for type.
                // XCU command -v and -V require absolute paths.
                let explicit = command == b"type" && name.contains(&b'/');
                if !explicit && !path.starts_with(b"/") {
                    let pwd = match directory::logical(shell) {
                        Ok(pwd) => pwd,
                        Err(error) => {
                            shell.error_about(command, &file_error(&error));
                            return Ok(false);
                        }
                    };
                    let relative = path.strip_prefix(b"./").unwrap_or(&path);
                    let slash: &[u8] = if pwd.ends_with(b"/") { b"" } else { b"/" };
                    path = [&pwd[..], slash, relative].concat();
                }
                if verbose {
                    [name, b" is ", &path[..], b"\n"].concat()
                } else {
                    [&path[..], b"\n"].concat()
                }
            }
            _ => {
                if verbose {
                    shell.error_about(&[command, b": ", name].concat(), "not found");
                }
                return Ok(false);
            }
        }
    };
    Ok(write_out(shell, command, &text)? == 0)
}

fn hash(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (letters, names) = match letters(shell, args, b"r", "[-r] [name ...]") {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    if !shell.option(Opt::HashAll) {
        shell.error(b"hash: hashing disabled");
        return Ok(1);
    }
    if !letters.is_empty() {
        shell.hashed.clear();
    } else if names.is_empty() && !shell.hashed.is_empty() {
        let mut text = b"hits\tcommand\n".to_vec();
        for (path, uses) in shell.hashed.values() {
            text.extend(format!("{uses:4}\t").as_bytes());
            text.extend(path);
            text.push(b'\n');
        }
        return write_out(shell, b"hash", &text);
    }
    let mut status = 0;
    for name in names {
        if find(name).is_some() || shell.functions.contains_key(name) || name.contains(&b'/') {
            continue;
        }
        shell.hashed.remove(name);
        if !matches!(shell.look_up(name), Found::Path(_)) {
            shell.error_about(&[b"hash: ", &name[..]].concat(), "not found");
            status = 1;
        } else if let Some((_, uses)) = shell.hashed.get_mut(name) {
            *uses = 0;
        }
    }
    Ok(status)
}

fn getopts(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let args = operands(args);
    if args.len() < 3 {
        return Ok(usage(shell, "getopts", "optstring name [arg ...]"));
    }
    let (options, name) = (&args[1], &args[2]);
    let words = if args.len() > 3 {
        args[3..].to_vec()
    } else {
        shell.parameters.clone()
    };
    let current = shell.value(b"OPTIND").unwrap_or_default();
    // A script that sets OPTIND starts over there.
    let mut offset = if current == shell.getopts.0 {
        shell.getopts.1
    } else {
        0
    };
    let mut index = number(&current).map_or(1, |n| usize::try_from(n).unwrap_or(1).max(1));
    let silent = options.starts_with(b":");
    let word = words.get(index - 1);
    // The arguments can change between calls.
    if word.is_none_or(|w| offset >= w.len()) {
        offset = 0;
    }
    let mut found = b"?".to_vec();
    let mut argument = None;
    let mut status = 0;
    let group = word.filter(|w| offset > 0 || w.len() > 1 && w[0] == b'-');
    match group {
        Some(word) if offset > 0 || word != b"--" => {
            offset = offset.max(1);
            let width = shell.charset().first(&word[offset..]).max(1);
            let letter = word[offset..offset + width].to_vec();
            offset += width;
            let place = options
                .windows(letter.len())
                .position(|w| w == letter)
                .filter(|_| letter != b":");
            let takes = place.is_some_and(|i| options.get(i + letter.len()) == Some(&b':'));
            let rest = word[offset..].to_vec();
            if rest.is_empty() || takes {
                index += 1;
                offset = 0;
            }
            let complain = |reason: &str| {
                let text = [&shell.name[..], b": ", reason.as_bytes(), b" -- ", &letter].concat();
                shell.error_text(&[&text[..], b"\n"].concat());
            };
            if place.is_none() {
                if silent {
                    argument = Some(letter);
                } else {
                    complain("illegal option");
                }
            } else if !takes {
                found = letter;
            } else if !rest.is_empty() {
                argument = Some(rest);
                found = letter;
            } else if let Some(next) = words.get(index - 1) {
                argument = Some(next.clone());
                index += 1;
                found = letter;
            } else if silent {
                argument = Some(letter);
                found = b":".to_vec();
            } else {
                complain("option requires an argument");
            }
        }
        group => {
            // `--` ends the options and is not an operand.
            index += usize::from(group.is_some());
            index = index.min(words.len() + 1);
            offset = 0;
            status = 1;
        }
    }
    let index: Bytes = index.to_string().into();
    let mut set = shell.try_assign(b"OPTIND", index.clone());
    shell.getopts = (index, offset);
    match argument {
        Some(argument) => set &= shell.try_assign(b"OPTARG", argument),
        None => {
            if shell
                .variables
                .get(&b"OPTARG"[..])
                .is_some_and(|v| !v.readonly)
            {
                shell.variables.remove(&b"OPTARG"[..]);
            }
        }
    }
    // A name that cannot be set is an error, and the option is still used up.
    set &= shell.check_name("getopts", name) && shell.try_assign(name, found);
    Ok(if set { status } else { TROUBLE.into() })
}

/// What `read` was asked for.
struct Reading {
    raw: bool,
    delimiter: u8,
    /// The most characters to read.
    count: Option<usize>,
    /// When to give up.
    deadline: Option<Instant>,
}

impl Reading {
    /// How many more characters there is room for. One that has only begun
    /// still needs a byte.
    fn missing(&self, charset: Charset, line: &[u8]) -> usize {
        let Some(count) = self.count else {
            return usize::MAX;
        };
        let last = line.utf8_chunks().last().map_or(&[][..], |c| c.invalid());
        let begun = std::str::from_utf8(last).is_err_and(|e| e.error_len().is_none());
        let begun = if begun && charset == Charset::Utf8 {
            last.len()
        } else {
            0
        };
        count.saturating_sub(charset.units(&line[..line.len() - begun]).count())
    }

    /// The text, which of its bytes a backslash protects, and why it ends.
    fn line(&self, shell: &Shell) -> io::Result<(Bytes, Vec<bool>, End)> {
        let charset = shell.charset();
        let stops = || shell.traps.interrupting().is_some();
        let (mut line, mut escaped) = (Vec::new(), Vec::new());
        let mut backslash = false;
        loop {
            let most = self.missing(charset, &line);
            if most == 0 {
                return Ok((line, escaped, End::Full));
            }
            let (mut text, end) = read_part(self.delimiter, most, self.deadline, stops)?;
            if end == End::Delimiter {
                text.pop();
            }
            for b in text {
                if std::mem::take(&mut backslash) {
                    // A newline after a backslash is not part of the line.
                    if b != b'\n' {
                        line.push(b);
                        escaped.push(true);
                    }
                } else if !self.raw && b == b'\\' {
                    backslash = true;
                } else {
                    line.push(b);
                    escaped.push(false);
                }
            }
            let continued = end == End::Delimiter && std::mem::take(&mut backslash);
            if end != End::Full && !continued {
                return Ok((line, escaped, end));
            }
            if continued && shell.interactive && bu_sys::isatty_fd(0) {
                let prompt = shell.value(b"PS2").unwrap_or_default();
                shell.error_text(&prompt);
            }
        }
    }
}

/// A time in seconds, with or without a fraction.
fn seconds(text: &[u8]) -> Option<Duration> {
    let text = std::str::from_utf8(text).ok()?;
    let digits = text.strip_prefix('+').unwrap_or(text);
    let known = digits.bytes().all(|b| b.is_ascii_digit() || b == b'.');
    let time = digits.parse().ok().filter(|_| known)?;
    Duration::try_from_secs_f64(time).ok()
}

/// Whether standard input is a terminal, which only a character device can be.
/// One that does not report its modes could show what is typed, whatever the
/// error is, so that is an error here too.
fn terminal_input() -> io::Result<bool> {
    let input = io::stdin();
    let file = File::from(input.as_fd().try_clone_to_owned()?);
    if !file.metadata()?.file_type().is_char_device() {
        return Ok(false);
    }
    terminal_attributes(input.as_fd()).map(|_| true)
}

fn read(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    const SYNOPSIS: &str =
        "[-rs] [-d delim] [-n count] [-p prompt] [-t seconds] [-u fd] [name ...]";
    let mut reading = Reading {
        raw: false,
        delimiter: b'\n',
        count: None,
        deadline: None,
    };
    let (mut silent, mut prompt, mut time, mut from) = (false, None, None, None);
    let mut names = &args[1..];
    while let Some(group) = names.first().and_then(|w| w.strip_prefix(b"-")) {
        if group.is_empty() {
            break;
        }
        names = &names[1..];
        if group == b"-" {
            break;
        }
        let mut group = group;
        while let Some((&letter, rest)) = group.split_first() {
            group = rest;
            match letter {
                b'r' => reading.raw = true,
                b's' => silent = true,
                b'd' | b'n' | b'p' | b't' | b'u' => {
                    let value = if !rest.is_empty() {
                        std::mem::take(&mut group)
                    } else if let Some((value, after)) = names.split_first() {
                        names = after;
                        &value[..]
                    } else {
                        let reason = b": option requires an argument";
                        shell.error(&[b"read: -", &[letter][..], reason].concat());
                        return Ok(usage(shell, "read", SYNOPSIS));
                    };
                    let number = std::str::from_utf8(value).ok();
                    let valid = match letter {
                        b'd' => {
                            reading.delimiter = value.first().copied().unwrap_or(0);
                            true
                        }
                        b'n' => {
                            reading.count = number.and_then(|n| n.parse().ok());
                            reading.count.is_some()
                        }
                        b'p' => {
                            prompt = Some(value);
                            true
                        }
                        b't' => {
                            time = seconds(value);
                            time.is_some()
                        }
                        _ => {
                            from = number.filter(|n| n.parse::<u16>().is_ok());
                            from.is_some()
                        }
                    };
                    if !valid {
                        let reason = match letter {
                            b'n' => "invalid number",
                            b't' => "invalid timeout specification",
                            _ => "invalid file descriptor specification",
                        };
                        shell.error_about(&[b"read: ", value].concat(), reason);
                        return Ok(1);
                    }
                }
                _ => {
                    let reason = [b"read: -", &[letter][..], b": invalid option"].concat();
                    shell.error(&reason);
                    return Ok(usage(shell, "read", SYNOPSIS));
                }
            }
        }
    }
    let default = [b"REPLY".to_vec()];
    let reply = names.is_empty();
    let names = if reply { &default } else { names };
    for name in names {
        if !shell.check_name("read", name) {
            return Ok(1);
        }
    }
    // The end of the command puts the descriptor back.
    if from.is_some_and(|from| !shell.duplicate(0, from.as_bytes())) {
        return Ok(1);
    }
    if time == Some(Duration::ZERO) {
        // Only say whether there is something to read.
        let ready = poll_input(Some(io::stdin().as_fd()), Duration::ZERO);
        return Ok((!ready.unwrap_or(false)).into());
    }
    let refuse = |shell: &Shell, error: &io::Error| {
        shell.error_about(b"read: cannot set the terminal's modes", &file_error(error));
        Ok(1)
    };
    let terminal = match terminal_input() {
        Ok(terminal) => terminal,
        Err(error) if silent => return refuse(shell, &error),
        Err(_) => false,
    };
    // A time that the clock cannot hold is as good as no limit.
    reading.deadline = time.and_then(|time| Instant::now().checked_add(time));
    let mut off = 0;
    if reading.count.is_some() {
        off |= lflag::ICANON;
    }
    if silent {
        off |= lflag::ECHO;
    }
    let run = |shell: &Shell| {
        if let Some(prompt) = prompt.filter(|_| terminal) {
            shell.error_text(prompt);
        }
        reading.line(shell)
    };
    let result = if terminal && off != 0 {
        match shell.with_modes(off, run) {
            Ok(result) => result,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => Err(error),
            Err(error) => return refuse(shell, &error),
        }
    } else {
        run(shell)
    };
    let (mut line, mut escaped, end) = match result {
        Ok(found) => found,
        Err(error) if error.kind() == io::ErrorKind::Interrupted => {
            return Ok(128 + shell.traps.interrupting().unwrap_or(0));
        }
        Err(error) => {
            shell.error_about(b"read: read error: 0", &file_error(&error));
            return Ok(1);
        }
    };
    // Shell variables cannot hold a NUL.
    let mut kept = line.iter().map(|&b| b != 0);
    escaped.retain(|_| kept.next() == Some(true));
    line.retain(|&b| b != 0);
    let mut fields = if reply {
        vec![line]
    } else {
        shell.split_line(&line, &escaped, names.len())
    };
    fields.resize(names.len(), Vec::new());
    for (name, value) in names.iter().zip(fields) {
        if !shell.try_assign(name, value) {
            return Ok(TROUBLE.into());
        }
    }
    Ok(match end {
        End::Delimiter | End::Full => 0,
        End::File => 1,
        End::Time => 128 + SIGALRM,
    })
}

struct Resource {
    letter: u8,
    limit: Limit,
    name: &'static str,
    unit: &'static str,
    size: u64,
}

const fn resource(
    letter: u8,
    limit: Limit,
    name: &'static str,
    unit: &'static str,
    size: u64,
) -> Resource {
    Resource {
        letter,
        limit,
        name,
        unit,
        size,
    }
}

const RESOURCES: [Resource; 8] = [
    resource(b'c', Limit::Core, "core file size", "blocks, ", 512),
    resource(b'd', Limit::Data, "data seg size", "kbytes, ", 1024),
    resource(b'f', Limit::FileSize, "file size", "blocks, ", 512),
    resource(b'n', Limit::Files, "open files", "", 1),
    resource(b's', Limit::Stack, "stack size", "kbytes, ", 1024),
    resource(b't', Limit::Cpu, "cpu time", "seconds, ", 1),
    resource(b'u', Limit::Processes, "max user processes", "", 1),
    resource(
        b'v',
        Limit::AddressSpace,
        "virtual memory",
        "kbytes, ",
        1024,
    ),
];

fn ulimit(shell: &mut Shell, args: &[Bytes]) -> Flow<i32> {
    let (letters, operands) = match letters(shell, args, b"HSacdfnstuv", "[-HSacdfnstuv] [limit]") {
        Ok(found) => found,
        Err(status) => return Ok(status),
    };
    let (hard, soft) = (letters.contains(&b'H'), letters.contains(&b'S'));
    let all = letters.contains(&b'a');
    let mut chosen: Vec<_> = RESOURCES
        .iter()
        .filter(|r| all || letters.contains(&r.letter))
        .collect();
    if chosen.is_empty() {
        chosen.extend(RESOURCES.iter().filter(|r| r.letter == b'f'));
    }
    let fail = |shell: &Shell, subject: &[u8], reason: &str| {
        shell.error_about(&[b"ulimit: ", subject].concat(), reason);
        Ok(1)
    };
    let setting = operands.first().filter(|_| !all);
    let mut text = String::new();
    let labelled = chosen.len() > 1;
    for resource in chosen {
        let current = match sys::limit(resource.limit) {
            Ok(current) => current,
            Err(error) => return fail(shell, resource.name.as_bytes(), &file_error(&error)),
        };
        let Some(setting) = setting else {
            let value = current[usize::from(hard && !soft)];
            if labelled {
                let unit = format!("({}-{})", resource.unit, char::from(resource.letter));
                let width = 40 - unit.len();
                text.push_str(&format!("{:width$}{unit} ", resource.name));
            }
            match value {
                Some(value) => text.push_str(&(value / resource.size).to_string()),
                None => text.push_str("unlimited"),
            }
            text.push('\n');
            continue;
        };
        let value = match &setting[..] {
            b"unlimited" => None,
            b"hard" => current[1],
            b"soft" => current[0],
            digits => {
                let count = number(digits).and_then(|n| u64::try_from(n).ok());
                let Some(count) = count else {
                    return fail(shell, digits, "invalid number");
                };
                let Some(bytes) = count.checked_mul(resource.size) else {
                    return fail(shell, digits, "limit out of range");
                };
                Some(bytes)
            }
        };
        // Without -H or -S both limits change.
        let next = [
            if hard && !soft { current[0] } else { value },
            if soft && !hard { current[1] } else { value },
        ];
        if let Err(error) = sys::set_limit(resource.limit, next) {
            let reason = format!("cannot modify limit: {}", file_error(&error));
            return fail(shell, resource.name.as_bytes(), &reason);
        }
    }
    write_out(shell, b"ulimit", text.as_bytes())
}
