//! The command line.
use bu_opt::{Arg, Spec};
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
};

pub const HELP: &str = "\
Usage: sudo [OPTION]... [VAR=VALUE]... COMMAND [ARGUMENT]...
  or:  sudo [OPTION]... [VAR=VALUE]... -i|-s [COMMAND [ARGUMENT]...]
  or:  sudo -l [-U USER] [-u USER] [-g GROUP] [COMMAND [ARGUMENT]...]
  or:  sudo -v | -k | -K | -V | -h
Run COMMAND as another user, root by default, if /etc/sudoers allows it.

  -u, --user=USER              run as USER, a name or #UID
  -g, --group=GROUP            run with the primary group GROUP, a name or #GID
  -i, --login                  run the target's shell as a login shell, or
                                 COMMAND through it
  -s, --shell                  run the shell $SHELL names, or COMMAND through it
  -E, --preserve-env           keep the caller's environment, if allowed
      --preserve-env=LIST      keep the variables in LIST, separated by commas
  -H, --set-home               set HOME to the target's home directory
  -P, --preserve-groups        keep the caller's supplementary groups
  -b, --background             run COMMAND in the background
  -l, --list                   list the caller's rules, or check COMMAND
                                 against them; -ll shows more
  -U, --other-user=USER        with -l, list the rules of USER
  -v, --validate               authenticate, and renew the remembered answer
  -k, --reset-timestamp        forget this session's authentication, or ignore
                                 it for COMMAND
  -K, --remove-timestamp       forget all of the caller's authentications
  -N, --no-update              do not remember this authentication
  -n, --non-interactive        fail instead of asking for a password
  -p, --prompt=PROMPT          ask with PROMPT; %H, %h, %p, %U, %u, and %% are
                                 replaced
  -S, --stdin                  read the password from standard input
  -B, --bell                   ring the bell with the prompt
  -h, --host=HOST              with -l, name HOST in the listing
      --help                   show this help and exit; so does -h alone
  -V, --version                show version information and exit
      --                       end the options
";
pub const USAGE: &str = "\
usage: sudo [-BbEHnPS] [-kN] [-g group] [-p prompt] [-u user] [VAR=value] [-i | -s] [command [arg ...]]
usage: sudo -l [-BkNnS] [-g group] [-h host] [-p prompt] [-U user] [-u user] [command [arg ...]]
usage: sudo -v [-BkNnS] [-p prompt] | -h | -K | -k | -V
";

const SPECS: &[Spec] = &[
    Spec::new("askpass", Some('A'), Arg::Flag),
    Spec::new("background", Some('b'), Arg::Flag),
    Spec::new("bell", Some('B'), Arg::Flag),
    Spec::new("chdir", Some('D'), Arg::Required),
    Spec::new("chroot", Some('R'), Arg::Required),
    Spec::new("close-from", Some('C'), Arg::Required),
    Spec::new("command-timeout", Some('T'), Arg::Required),
    Spec::new("edit", Some('e'), Arg::Flag),
    Spec::new("group", Some('g'), Arg::Required),
    Spec::new("help", None, Arg::Flag),
    Spec::new("host", Some('h'), Arg::Required),
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("login", Some('i'), Arg::Flag),
    Spec::new("no-update", Some('N'), Arg::Flag),
    Spec::new("non-interactive", Some('n'), Arg::Flag),
    Spec::new("other-user", Some('U'), Arg::Required),
    Spec::short_only("preserve-env", 'E'),
    Spec::new("preserve-env", None, Arg::Optional),
    Spec::new("preserve-groups", Some('P'), Arg::Flag),
    Spec::new("prompt", Some('p'), Arg::Required),
    Spec::new("remove-timestamp", Some('K'), Arg::Flag),
    Spec::new("reset-timestamp", Some('k'), Arg::Flag),
    Spec::new("set-home", Some('H'), Arg::Flag),
    Spec::new("shell", Some('s'), Arg::Flag),
    Spec::new("stdin", Some('S'), Arg::Flag),
    Spec::new("user", Some('u'), Arg::Required),
    Spec::new("validate", Some('v'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Run,
    List,
    Validate,
    /// -k without a command.
    Reset,
    /// -K
    Remove,
    Help,
    Version,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shell {
    /// -i
    Login,
    /// -s
    Caller,
}

#[derive(Debug)]
pub struct Request {
    pub mode: Mode,
    pub user: Option<OsString>,
    pub group: Option<OsString>,
    pub other: Option<OsString>,
    pub host: Option<OsString>,
    pub prompt: Option<OsString>,
    pub shell: Option<Shell>,
    /// -E
    pub preserve: bool,
    /// The names of --preserve-env.
    pub keep: Vec<Vec<u8>>,
    /// The VAR=VALUE words.
    pub set: Vec<(Vec<u8>, Vec<u8>)>,
    pub set_home: bool,
    pub preserve_groups: bool,
    pub background: bool,
    pub bell: bool,
    pub stdin: bool,
    pub non_interactive: bool,
    pub no_update: bool,
    /// -k with a command.
    pub fresh: bool,
    /// -ll
    pub long: bool,
    pub command: Vec<OsString>,
}

/// Why a command line is not used.
#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Show the usage too.
    Usage(OsString),
    /// The default policy of sudoers(5) refuses this option.
    Policy(&'static str),
}
fn usage<T>(why: impl Into<OsString>) -> Result<T, Refusal> {
    Err(Refusal::Usage(why.into()))
}

/// `NAME=VALUE`, where NAME could be a variable's.
fn assignment(word: &OsStr) -> Option<(Vec<u8>, Vec<u8>)> {
    let word = word.as_bytes();
    let at = word.iter().position(|&b| b == b'=').filter(|&at| at > 0)?;
    let name = &word[..at];
    (!name.contains(&b'/')).then(|| (name.to_vec(), word[at + 1..].to_vec()))
}

pub fn parse(args: &[OsString]) -> Result<Request, Refusal> {
    let mut seen: Vec<(&'static str, Option<OsString>)> = Vec::new();
    let mut set = Vec::new();
    let mut rest = args;
    // Variables and options may alternate, and -- ends both.
    let command = loop {
        if args == ["-h"] {
            seen.push(("help", None));
            break &[][..];
        }
        let parsed = bu_opt::parse_native(SPECS, rest, true, |_| false).map_err(Refusal::Usage)?;
        for option in parsed.options {
            seen.push((option.name, option.value.map(OsStr::to_owned)));
        }
        let left = &rest[rest.len() - parsed.operands.len()..];
        let ended = rest[..rest.len() - left.len()]
            .last()
            .is_some_and(|word| word == "--");
        match left.first().and_then(|word| assignment(word)) {
            Some(pair) if !ended => set.push(pair),
            _ => break left,
        }
        rest = &left[1..];
    };

    let has = |name| seen.iter().any(|(own, _)| *own == name);
    let value = |name| {
        let mut found = seen.iter().filter(|(own, _)| *own == name);
        let first = found.next().and_then(|(_, value)| value.clone());
        // A script that passes on its input must not let it override a value.
        if found.next().is_some() {
            return usage(format!("the --{name} option may be given only once"));
        }
        Ok(first)
    };
    let shell = match (has("login"), has("shell")) {
        (true, true) => return usage("you may not specify both the -i and -s options"),
        (true, _) => Some(Shell::Login),
        (_, true) => Some(Shell::Caller),
        _ => None,
    };
    let runs = !command.is_empty() || shell.is_some();
    let mode = if has("help") {
        Mode::Help
    } else if has("version") {
        Mode::Version
    } else if has("remove-timestamp") {
        if seen.len() > 1 || runs || !set.is_empty() {
            return usage("the -K option may not be used with a command or another option");
        }
        Mode::Remove
    } else if has("list") && has("validate") {
        return usage("you may not specify both the -l and -v options");
    } else if has("list") {
        if shell.is_some() {
            return usage("you may not specify a shell with the -l option");
        }
        Mode::List
    } else if has("validate") {
        if runs {
            return usage("the -v option takes no command");
        }
        Mode::Validate
    } else if has("reset-timestamp") && !runs {
        Mode::Reset
    } else {
        Mode::Run
    };
    if matches!(mode, Mode::List | Mode::Validate) && !set.is_empty() {
        return usage("environment variables may be set only when running a command");
    }
    if matches!(mode, Mode::List | Mode::Validate | Mode::Reset) {
        for name in ["background", "preserve-env", "preserve-groups", "set-home"] {
            if has(name) {
                return usage(format!(
                    "the --{name} option may be used only when running a command"
                ));
            }
        }
    }
    let mut keep = Vec::new();
    for (_, list) in seen.iter().filter(|(name, _)| *name == "preserve-env") {
        let list = list.clone().unwrap_or_default().into_vec();
        keep.extend(
            list.split(|&b| b == b',')
                .filter(|name| !name.is_empty())
                .map(<[u8]>::to_vec),
        );
    }
    if keep.iter().any(|name| name.contains(&b'=')) {
        return usage("invalid environment variable name");
    }
    let request = Request {
        mode,
        user: value("user")?,
        group: value("group")?,
        other: value("other-user")?,
        host: value("host")?,
        prompt: value("prompt")?,
        shell,
        preserve: seen
            .iter()
            .any(|(name, list)| *name == "preserve-env" && list.is_none()),
        keep,
        set,
        set_home: has("set-home"),
        preserve_groups: has("preserve-groups"),
        background: has("background"),
        bell: has("bell"),
        stdin: has("stdin"),
        non_interactive: has("non-interactive"),
        no_update: has("no-update"),
        fresh: has("reset-timestamp"),
        long: seen.iter().filter(|(name, _)| *name == "list").count() > 1,
        command: command.to_vec(),
    };
    for (name, why) in [
        ("edit", "sudoedit is not supported on this platform"),
        ("askpass", "no askpass program is available"),
        ("close-from", "you are not permitted to use the -C option"),
        ("chdir", "you are not permitted to use the -D option"),
        ("chroot", "you are not permitted to use the -R option"),
        (
            "command-timeout",
            "you are not permitted to use the -T option",
        ),
    ] {
        if has(name) {
            return Err(Refusal::Policy(why));
        }
    }
    match mode {
        Mode::Run if !runs => return usage("a command is required"),
        Mode::Help | Mode::Version | Mode::List => {}
        _ if request.other.is_some() => {
            return usage("the -U option may only be used with the -l option");
        }
        _ if request.host.is_some() => {
            return usage("a remote host may only be specified when listing privileges");
        }
        _ => {}
    }
    if request.preserve && shell == Some(Shell::Login) {
        return usage("you may not specify both the -i and -E options");
    }
    Ok(request)
}

/// The words as one shell command that gives the shell the same words. sudo(8)
/// leaves `$` to the shell, so variables expand there.
pub fn escaped(words: &[OsString]) -> OsString {
    let mut line = Vec::new();
    for (i, word) in words.iter().enumerate() {
        if i > 0 {
            line.push(b' ');
        }
        if word.is_empty() {
            line.extend(b"''");
        }
        for &byte in word.as_bytes() {
            match byte {
                // A backslash and a line end would vanish together.
                b'\n' => line.extend(b"'\n'"),
                b'_' | b'-' | b'$' | 0x80.. => line.push(byte),
                _ if byte.is_ascii_alphanumeric() => line.push(byte),
                _ => line.extend([b'\\', byte]),
            }
        }
    }
    OsString::from_vec(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn options_end_at_the_command() {
        let request = parse(&words(&[
            "-nu", "ub", "A=1", "-g", "#5", "B=", "ls", "-l", "C=2",
        ]))
        .unwrap();
        assert_eq!((request.mode, request.non_interactive), (Mode::Run, true));
        assert_eq!(request.user.unwrap(), "ub");
        assert_eq!(request.group.unwrap(), "#5");
        assert_eq!(
            request.set,
            [(b"A".to_vec(), b"1".to_vec()), (b"B".to_vec(), Vec::new())]
        );
        assert_eq!(request.command, words(&["ls", "-l", "C=2"]));
        // Behind -- an assignment is the command's name, and so is a path.
        assert_eq!(
            parse(&words(&["--", "A=1"])).unwrap().command,
            words(&["A=1"])
        );
        assert_eq!(
            parse(&words(&["/a=b/c"])).unwrap().command,
            words(&["/a=b/c"])
        );
        let kept = parse(&words(&["--preserve-env=A,B", "--preserve-env=C", "x"])).unwrap();
        assert!(!kept.preserve && kept.keep == [b"A", b"B", b"C"]);
    }

    #[test]
    fn modes_and_conflicts() {
        let mode = |args: &[&str]| parse(&words(args)).map(|request| request.mode);
        assert_eq!(mode(&["-h"]), Ok(Mode::Help));
        assert_eq!(mode(&["-k"]), Ok(Mode::Reset));
        assert_eq!(mode(&["-k", "ls"]), Ok(Mode::Run));
        assert_eq!(mode(&["-K"]), Ok(Mode::Remove));
        assert_eq!(mode(&["-Nnv"]), Ok(Mode::Validate));
        assert!(parse(&words(&["-ll"])).unwrap().long);
        for bad in [
            &["-u", "a", "-u", "b", "ls"][..],
            &["-K", "ls"],
            &["-is"],
            &["-l", "-v"],
            &["-v", "ls"],
            &["-U", "a", "ls"],
            &["-h", "box", "ls"],
            &["-iE"],
            &["-n"],
            &[],
            &["--preserve-env=A=1", "ls"],
        ] {
            assert!(matches!(mode(bad), Err(Refusal::Usage(_))), "{bad:?}");
        }
        assert!(matches!(mode(&["-e", "f"]), Err(Refusal::Policy(_))));
    }

    #[test]
    fn options_of_a_run_need_one() {
        let mode = |args: &[&str]| parse(&words(args)).map(|request| request.mode);
        for option in ["-b", "-E", "--preserve-env=A", "-H", "-P"] {
            for other in ["-l", "-v", "-k"] {
                let got = mode(&[other, option]);
                assert!(matches!(got, Err(Refusal::Usage(_))), "{other} {option}");
            }
            assert_eq!(mode(&["-k", option, "ls"]), Ok(Mode::Run));
        }
        let listing = ["-lkNnSB", "-g", "a", "-h", "b", "-p", "c", "-U", "d", "-u", "e"];
        assert_eq!(mode(&listing), Ok(Mode::List));
        assert_eq!(mode(&["-vkNnSB", "-p", "c"]), Ok(Mode::Validate));
    }

    #[test]
    fn shells_read_the_same_words_back() {
        let line = escaped(&[
            "a-b_1".into(),
            "x y;'\"`(".into(),
            "$HOME".into(),
            "".into(),
            "l\nm".into(),
            OsString::from_vec(b"\xff\xc3\xa9".to_vec()),
        ]);
        assert_eq!(
            line.as_bytes(),
            b"a-b_1 x\\ y\\;\\'\\\"\\`\\( $HOME '' l'\n'm \xff\xc3\xa9"
        );
    }
}
