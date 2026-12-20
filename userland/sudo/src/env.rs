//! The command's environment, sudoers(5), "Command environment".
use super::request::{Request, Shell};
use bu_login::launch::Env;
use bu_sudoers::{listed, Defaults};
use libbreenix::accounts::Account;
use std::{
    ffi::{OsStr, OsString},
    os::unix::ffi::{OsStrExt, OsStringExt},
};

/// Variables that change what a program loads or runs. They come from the
/// caller only where the rule lets the caller name them.
const DELETE: &[&[u8]] = &[
    b"LD_*",
    b"DYLD_*",
    b"LDR_*",
    b"_RLD*",
    b"LIBPATH",
    b"SHLIB_PATH",
    b"IFS",
    b"CDPATH",
    b"ENV",
    b"BASH_ENV",
    b"BASHOPTS",
    b"SHELLOPTS",
    b"PS4",
    b"GLOBIGNORE",
    b"LOCALDOMAIN",
    b"RES_OPTIONS",
    b"HOSTALIASES",
    b"NLSPATH",
    b"PATH_LOCALE",
    b"TERMCAP",
    b"TERMINFO",
    b"TERMINFO_DIRS",
    b"TERMPATH",
    b"PERL*",
    b"PYTHON*",
    b"RUBY*",
    b"ZDOTDIR",
    b"*=()*",
];
/// Variables that programs use in formats and file names.
const CHECK: &[&[u8]] = &[
    b"COLORTERM",
    b"LANG",
    b"LANGUAGE",
    b"LC_*",
    b"LINGUAS",
    b"TERM",
];
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// Whether a variable of the caller's has a harmless value.
fn safe(name: &[u8], value: &[u8]) -> bool {
    if name == b"TZ" {
        let path = value.strip_prefix(b":").unwrap_or(value);
        let parent = path.split(|&b| b == b'/').any(|part| part == b"..");
        return !parent
            && (!path.starts_with(b"/") || path.starts_with(b"/usr/share/zoneinfo/"))
            && value.iter().all(u8::is_ascii_graphic)
            && value.len() < 4096;
    }
    let named = listed(CHECK.iter().copied(), name, b"");
    !named
        || !value
            .iter()
            .any(|b| b"%/".contains(b) || b.is_ascii_control())
}

pub struct Scene<'a> {
    pub request: &'a Request,
    pub defaults: &'a Defaults,
    /// Whether the rule lets the caller choose variables.
    pub free: bool,
    pub caller: &'a Account,
    pub target: &'a Account,
    /// The shell of -i or -s.
    pub shell: &'a OsStr,
    pub path: &'a OsStr,
    pub args: &'a [OsString],
    pub tty: Option<&'a str>,
}

/// The PATH to search for a command: the policy's, or else the caller's.
pub fn search_path(defaults: &Defaults) -> OsString {
    match &defaults.secure_path {
        Some(path) => OsStr::from_bytes(path).to_owned(),
        None => std::env::var_os("PATH").unwrap_or_else(|| PATH.into()),
    }
}

/// The environment, or what the caller may not do.
pub fn build(
    scene: &Scene,
    inherited: impl Iterator<Item = (OsString, OsString)>,
) -> Result<Env, Vec<u8>> {
    let Scene {
        request,
        defaults,
        free,
        caller,
        target,
        ..
    } = *scene;
    if request.preserve && !free {
        return Err(b"sorry, you are not allowed to preserve the environment".to_vec());
    }
    let login = request.shell == Some(Shell::Login);
    let reset = login || (defaults.env_reset && !request.preserve);
    let inherited: Env = inherited.collect();
    let keeps = |name: &[u8], value: &[u8]| {
        defaults.keeps(name, value) && safe(name, value) && !listed([&b"LD_*"[..]], name, b"")
    };

    let mut env: Env = inherited
        .iter()
        .filter(|(name, value)| {
            let (name, value) = (name.as_bytes(), value.as_bytes());
            if reset {
                return keeps(name, value);
            }
            !listed(DELETE.iter().copied(), name, b"")
                && !value.starts_with(b"()")
                && safe(name, value)
        })
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect();

    // What describes the target. env_keep can hold on to the caller's values.
    let kept = |names: &[&str]| {
        !login
            && names.iter().any(|name| {
                let value = inherited.get(OsStr::new(name));
                reset && value.is_some_and(|value| keeps(name.as_bytes(), value.as_bytes()))
            })
    };
    let mut put = |name: &str, value: &str| env.insert(name.into(), value.into());
    if request.set_home || (reset && !kept(&["HOME"])) {
        put("HOME", &target.home);
    }
    if !kept(&["LOGNAME", "USER"]) {
        put("LOGNAME", &target.name);
        put("USER", &target.name);
    }
    if reset {
        if !kept(&["MAIL"]) {
            put("MAIL", &format!("/var/mail/{}", target.name));
        }
        if !kept(&["SHELL"]) {
            put("SHELL", &target.shell);
        }
    }
    if request.shell.is_some() {
        env.insert("SHELL".into(), scene.shell.to_owned());
    }
    // One of these two names without the other would contradict it.
    for (one, other) in [("LOGNAME", "USER"), ("USER", "LOGNAME")] {
        if let (Some(value), None) = (
            env.get(OsStr::new(one)).cloned(),
            env.get(OsStr::new(other)),
        ) {
            env.insert(other.into(), value);
        }
    }

    // What the caller asks for by name.
    let named = request.keep.iter().filter_map(|name| {
        let value = inherited.get(OsStr::from_bytes(name))?;
        Some((name.clone(), value.as_bytes().to_vec()))
    });
    let mut refused: Vec<Vec<u8>> = Vec::new();
    let mut own_path = false;
    for (name, value) in named.chain(request.set.iter().cloned()) {
        if !free && !keeps(&name, &value) {
            refused.push(name);
            continue;
        }
        own_path |= free && name == b"PATH";
        env.insert(OsString::from_vec(name), OsString::from_vec(value));
    }
    if !refused.is_empty() {
        let mut why =
            b"sorry, you are not allowed to set the following environment variables: ".to_vec();
        why.extend(refused.join(&b", "[..]));
        return Err(why);
    }
    if free {
        if let Some(prompt) = inherited.get(OsStr::new("SUDO_PS1")) {
            env.insert("PS1".into(), prompt.clone());
        }
    }
    match &defaults.secure_path {
        Some(path) if !own_path => {
            env.insert("PATH".into(), OsStr::from_bytes(path).to_owned());
        }
        _ => {
            env.entry("PATH".into()).or_insert_with(|| PATH.into());
        }
    }
    env.entry("TERM".into()).or_insert_with(|| "unknown".into());

    let mut command = scene.path.as_bytes().to_vec();
    for arg in scene.args {
        command.push(b' ');
        command.extend(arg.as_bytes());
    }
    command.truncate(4096);
    env.insert("SUDO_COMMAND".into(), OsString::from_vec(command));
    let mut put = |name: &str, value: String| env.insert(name.into(), value.into());
    put("SUDO_USER", caller.name.clone());
    put("SUDO_UID", caller.uid.to_string());
    put("SUDO_GID", caller.gid.to_string());
    put("SUDO_HOME", caller.home.clone());
    env.remove(OsStr::new("SUDO_TTY"));
    if let Some(tty) = scene.tty {
        env.insert("SUDO_TTY".into(), format!("/dev/{tty}").into());
    }
    Ok(env)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request;

    fn account(name: &str, uid: u32) -> Account {
        Account {
            name: name.into(),
            uid,
            gid: uid,
            gecos: String::new(),
            home: format!("/home/{name}"),
            shell: "/bin/sh".into(),
            groups: vec![uid],
        }
    }
    fn run(args: &[&str], free: bool, edit: impl FnOnce(&mut Defaults)) -> Result<String, String> {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let request = request::parse(&args).unwrap();
        let mut defaults = Defaults {
            secure_path: Some(b"/secure".to_vec()),
            ..Defaults::default()
        };
        edit(&mut defaults);
        let (caller, target) = (account("ua", 2001), account("ub", 2002));
        let scene = Scene {
            request: &request,
            defaults: &defaults,
            free,
            caller: &caller,
            target: &target,
            shell: OsStr::new("/bin/ash"),
            path: OsStr::new("/bin/x"),
            args: &["a b".into()],
            tty: None,
        };
        let inherited = [
            ("PATH", "/evil"),
            ("TERM", "xterm"),
            ("HOME", "/home/ua"),
            ("USER", "ua"),
            ("LANG", "a/b"),
            ("LC_ALL", "C"),
            ("TZ", "../x"),
            ("LD_PRELOAD", "/evil.so"),
            ("FN", "() { :; }"),
            ("EDITOR", "ed"),
            ("SUDO_USER", "root"),
            ("SUDO_TTY", "/dev/x"),
        ];
        let env = build(
            &scene,
            inherited
                .iter()
                .map(|(name, value)| (name.into(), value.into())),
        )
        .map_err(|why| String::from_utf8(why).unwrap())?;
        let shown = |(name, value): (&OsString, &OsString)| {
            let name = name.to_str().unwrap();
            let fixed = [
                "SUDO_COMMAND",
                "SUDO_GID",
                "SUDO_HOME",
                "SUDO_UID",
                "SUDO_USER",
            ];
            (!fixed.contains(&name)).then(|| format!("{name}={}", value.to_str().unwrap()))
        };
        assert_eq!(env[OsStr::new("SUDO_USER")], "ua");
        assert_eq!(env[OsStr::new("SUDO_COMMAND")], "/bin/x a b");
        Ok(env.iter().filter_map(shown).collect::<Vec<_>>().join(" "))
    }

    #[test]
    fn a_reset_environment_is_the_targets() {
        let reset = "HOME=/home/ub LC_ALL=C LOGNAME=ub MAIL=/var/mail/ub PATH=/secure SHELL=/bin/sh TERM=xterm USER=ub";
        assert_eq!(run(&["x"], false, |_| {}).unwrap(), reset);
        assert_eq!(
            run(&["-i"], false, |d| d.env_reset = false).unwrap(),
            reset.replace("/bin/sh", "/bin/ash")
        );
        let kept = run(&["x"], false, |d| {
            d.env_keep = vec![b"HOME".to_vec(), b"USER".to_vec(), b"LD_*".to_vec()]
        });
        assert_eq!(kept.unwrap(), "HOME=/home/ua LOGNAME=ua MAIL=/var/mail/ub PATH=/secure SHELL=/bin/sh TERM=unknown USER=ua");
        // Without a reset only dangerous variables go.
        let all = run(&["x"], false, |d| d.env_reset = false).unwrap();
        assert_eq!(
            all,
            "EDITOR=ed HOME=/home/ua LC_ALL=C LOGNAME=ub PATH=/secure TERM=xterm USER=ub"
        );
        assert_eq!(run(&["-E", "x"], true, |_| {}).unwrap(), all);
        assert!(run(&["-EH", "x"], true, |_| {})
            .unwrap()
            .contains("HOME=/home/ub"));
    }

    #[test]
    fn the_caller_names_variables_only_within_the_policy() {
        assert!(run(&["-E", "x"], false, |_| {})
            .unwrap_err()
            .ends_with("preserve the environment"));
        let why = run(
            &["--preserve-env=EDITOR,LC_ALL,NONE", "LD_PRELOAD=x", "x"],
            false,
            |_| {},
        )
        .unwrap_err();
        assert!(why.ends_with("variables: EDITOR, LD_PRELOAD"), "{why}");
        // A variable that the policy keeps may also be set, but PATH stays.
        let set = run(&["LC_ALL=de", "PATH=/evil", "x"], false, |_| {}).unwrap();
        assert!(
            set.contains("LC_ALL=de") && set.contains("PATH=/secure"),
            "{set}"
        );
        assert!(run(&["LANG=%s", "x"], false, |_| {}).is_err());
        let free = run(
            &["--preserve-env=EDITOR", "LD_PRELOAD=x", "PATH=/mine", "x"],
            true,
            |_| {},
        )
        .unwrap();
        assert!(
            free.starts_with("EDITOR=ed HOME=/home/ub LC_ALL=C LD_PRELOAD=x "),
            "{free}"
        );
        assert!(free.contains("PATH=/mine"), "{free}");
    }
}
