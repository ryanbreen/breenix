//! The policy language: what parses, which rule decides, and that the one
//! migration of the old policy keeps its decisions.
use bu_sudoers::{load, Error, Person, Policy, Wish};
use bu_accounts::policy::{parse_policy, translate, Who};
use std::{
    ffi::OsString,
    fs,
    os::unix::ffi::OsStringExt,
    path::{Path, PathBuf},
};

fn read(text: &[u8]) -> Result<Policy, Vec<Error>> {
    load(Path::new("/nowhere/sudoers"), b"box.lan", &mut |_, _| {
        Ok(text.to_vec())
    })
    .map_err(|(_, errors)| errors)
}
fn policy(text: &str) -> Policy {
    read(text.as_bytes()).unwrap_or_else(|e| panic!("{text}: {e:?}"))
}
fn person(name: &str, uid: u32, groups: &[(&str, u32)]) -> Person {
    Person {
        name: name.into(),
        uid,
        gids: groups.iter().map(|g| g.1).collect(),
        groups: groups.iter().map(|g| g.0.into()).collect(),
    }
}
fn root() -> Person {
    person("root", 0, &[("root", 0)])
}
fn words(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// `Some(needs a password)` for a call that is allowed.
fn decide(
    policy: &Policy,
    caller: &Person,
    target: &Person,
    command: &str,
    args: &[&str],
) -> Option<bool> {
    let wish = Wish {
        caller,
        target,
        named: true,
        group: None,
    };
    policy
        .decide(&wish, Path::new(command), &words(args))
        .map(|grant| grant.needs_password())
}

#[test]
fn what_is_not_supported_or_not_correct_refuses_the_policy() {
    for (text, at, why) in [
        ("ua ALL=/nowhere/a\nua ALL", (2, 7), "'=' was expected"),
        ("ua box=ALL", (1, 4), "only host"),
        ("ua ALL, box=ALL", (1, 4), "only host"),
        ("ua !ALL=ALL", (1, 4), "only host"),
        ("ua ALL=relative", (1, 8), "absolute path"),
        ("ua ALL=/nowhere/a b=c", (1, 20), "needs a backslash"),
        ("ua ALL=(root ALL", (1, 14), "')' was expected"),
        ("ua ALL=NOEXEC: ALL", (1, 8), "NOEXEC is not supported"),
        ("ua ALL=CWD=/ ALL", (1, 8), "CWD is not supported"),
        (
            "ua ALL=sha224:00 /nowhere/a",
            (1, 8),
            "sha224 is not supported",
        ),
        (
            "ua ALL=sudoedit /nowhere/a",
            (1, 8),
            "sudoedit is not supported",
        ),
        ("ua ALL=/nowhere/a ^x$", (1, 19), "regular expressions"),
        (
            "ua ALL=/nowhere/ x",
            (1, 19),
            "a directory takes no arguments",
        ),
        ("User_Alias A = ua", (1, 11), "aliases are not supported"),
        ("ADMINS ALL=ALL", (1, 1), "undefined alias"),
        ("+net ALL=ALL", (1, 1), "netgroups"),
        ("#4294967295 ALL=ALL", (1, 1), "numeric ID"),
        ("\"ua ALL=ALL", (1, 1), "unclosed quote"),
        ("Defaults:ua setenv", (1, 1), "Defaults for one"),
        (
            "Defaults env_reset, insults",
            (1, 21),
            "unknown defaults entry \"insults\"",
        ),
        (
            "Defaults timestamp_timeout=inf",
            (1, 10),
            "number of minutes",
        ),
        ("Defaults secure_path=bin", (1, 10), "absolute paths"),
        ("Defaults env_reset=1", (1, 10), "takes no value"),
        ("@incldue /x", (1, 1), "unknown directive"),
    ] {
        let errors = read(text.as_bytes()).expect_err(text);
        assert_eq!(errors[0].at, Some(at), "{text}: {errors:?}");
        assert!(errors[0].why.contains(why), "{text}: {errors:?}");
    }
    // Each bad line is named, and a continued one counts its own lines.
    let errors = read(b"bad\nua ALL=/nowhere/a,\\\n  bad\nua ALL=ALL\nbad").unwrap_err();
    let lines: Vec<_> = errors.iter().map(|e| e.at.unwrap().0).collect();
    assert_eq!(lines, [1, 3, 5]);
}

#[test]
fn the_last_matching_rule_decides() {
    let ua = person("ua", 2001, &[("ua", 2001), ("ops", 2100)]);
    let rules = policy(
        "%ops ALL=(root) ALL, !/nowhere/b, NOPASSWD: /nowhere/c, PASSWD: /nowhere/d\n\
         # comment \\\n\
         #2001 ALL=(ub) NOPASSWD: /nowhere/a, (root) /nowhere/e : ALL = /nowhere/f # more\n\
         ALL, !%#2100 ALL=(root) NOPASSWD: ALL\n",
    );
    let ask = |command| decide(&rules, &ua, &root(), command, &[]);
    assert_eq!(ask("/nowhere/a"), Some(true));
    assert_eq!(ask("/nowhere/b"), None);
    assert_eq!(ask("/nowhere/c"), Some(false));
    assert_eq!(ask("/nowhere/d"), Some(true));
    // Tags and the runas list go on to the commands behind them, within `=`.
    assert_eq!(ask("/nowhere/e"), Some(false));
    assert_eq!(ask("/nowhere/f"), Some(true));
    let ub = person("ub", 2002, &[("ub", 2002)]);
    assert_eq!(decide(&rules, &ua, &ub, "/nowhere/a", &[]), Some(false));
    assert_eq!(decide(&rules, &ua, &ub, "/nowhere/c", &[]), None);
    assert_eq!(decide(&rules, &ub, &root(), "/nowhere/b", &[]), Some(false));
}

#[test]
fn a_name_can_have_hexadecimal_escapes() {
    let ua = person("ua", 2001, &[("ua", 2001), ("ops", 2100)]);
    for (rule, allowed) in [
        ("u\\x61 ALL=ALL", true),
        ("\"\\x75a\" ALL=ALL", true),
        ("%\\x6Fps ALL=ALL", true),
        ("ALL, !u\\x61 ALL=ALL", false),
        ("ua ALL=(ALL, !r\\x6fot) ALL", false),
    ] {
        let found = decide(&policy(rule), &ua, &root(), "/nowhere/a", &[]);
        assert_eq!(found.is_some(), allowed, "{rule}");
    }
}

#[test]
fn runas_lists_cover_users_and_groups() {
    let ua = person("ua", 2001, &[("ua", 2001), ("ops", 2100)]);
    let ub = person("ub", 2002, &[("ub", 2002), ("tape", 26)]);
    let (tape, ops, disk) = (("tape", 26), ("ops", 2100), ("disk", 6));
    // No target means -g alone, which keeps the caller's own identity.
    let ask = |runas: &str, target: Option<&Person>, group: Option<(&'static str, u32)>| {
        let rules = policy(&format!("ua ALL={runas} ALL"));
        let wish = Wish {
            caller: &ua,
            target: target.unwrap_or(&ua),
            named: target.is_some(),
            group: group.map(|(name, gid)| (name.as_bytes(), gid)),
        };
        rules.decide(&wish, Path::new("/nowhere/a"), &[]).is_some()
    };
    let zero = root();
    assert!(ask("", Some(&zero), None) && ask("", Some(&zero), Some(("root", 0))));
    assert!(
        !ask("", Some(&ub), None) && !ask("", Some(&zero), Some(disk)) && !ask("", None, Some(ops))
    );
    assert!(ask("()", Some(&ua), None) && ask("()", None, Some(ops)));
    assert!(!ask("()", Some(&zero), None) && !ask("()", None, Some(disk)));
    assert!(ask("(ub)", Some(&ub), None) && ask("(ub)", Some(&ub), Some(tape)));
    assert!(!ask("(ub)", Some(&ub), Some(disk)) && !ask("(ub)", None, Some(tape)));
    assert!(ask("(ub:disk)", Some(&ub), Some(disk)) && ask("(ub:disk)", None, Some(disk)));
    assert!(!ask("(ub:disk)", Some(&zero), Some(disk)));
    assert!(ask("(:#6)", None, Some(disk)) && !ask("(:#6)", Some(&ub), Some(disk)));
    assert!(ask("(%tape, !root)", Some(&ub), None) && !ask("(ALL, !root)", Some(&zero), None));
    assert!(
        !ask("(ALL, !#0)", Some(&zero), None) && !ask("(ALL:ALL, !disk)", Some(&ub), Some(disk))
    );
}

struct Dir(PathBuf);
impl Dir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("bu-sudoers-{name}-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        Self(fs::canonicalize(dir).unwrap())
    }
}
impl Drop for Dir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn commands_match_by_real_directory_pattern_and_arguments() {
    let dir = Dir::new("commands");
    fs::create_dir(dir.0.join("real")).unwrap();
    std::os::unix::fs::symlink("real", dir.0.join("alias")).unwrap();
    let base = dir.0.to_str().unwrap();
    let ua = person("ua", 2001, &[]);
    let ask = |rule: &str, command: &str, args: &[&str]| {
        let rules = policy(&format!("ua ALL={}", rule.replace('@', base)));
        decide(&rules, &ua, &root(), &command.replace('@', base), args).is_some()
    };
    // A directory is the same one by each of its names.
    assert!(ask("@/alias/tool", "@/real/tool", &[]) && ask("@/alias/t*", "@/real/tool", &["x"]));
    assert!(!ask("@/alias/tool", "@/real/other", &[]) && !ask("@/tool", "@/real/tool", &[]));
    // A wildcard stays within one directory and out of hidden names.
    assert!(ask("/n/*", "/n/a", &[]) && !ask("/n/*", "/n/a/b", &[]) && !ask("/n/*", "/n/.a", &[]));
    assert!(ask("/n/*/b", "/n/a/b", &[]) && ask("/n/", "/n/.a", &[]) && !ask("/n/", "/n/a/b", &[]));
    assert!(
        ask("/n/[[\\:alpha\\:]]?", "/n/ab", &[])
            && ask("/n/a\\*", "/n/a*", &[])
            && !ask("/n/a\\*", "/n/ab", &[])
    );
    // No arguments, exact ones, and a pattern that covers slashes and blanks.
    assert!(
        ask("/n/a", "/n/a", &["x"])
            && ask("/n/a \"\"", "/n/a", &[])
            && !ask("/n/a \"\"", "/n/a", &["x"])
    );
    assert!(
        ask("/n/a -x   b\\,c", "/n/a", &["-x", "b,c"]) && !ask("/n/a -x", "/n/a", &["-x", "y"])
    );
    assert!(
        ask("/n/a -x *", "/n/a", &["-x", "/y z"]) && !ask("/n/a -x *", "/n/a", &["-y", "-x", "z"])
    );
    // Escaped quotes are an argument.
    assert!(ask("/n/a \\\"\\\"", "/n/a", &["\"\""]) && !ask("/n/a \\\"\\\"", "/n/a", &[]));
    // Bytes that are not text match themselves and one `?`.
    let rules = read(b"ua ALL=/n/\xff, /n/b \xfe?").unwrap();
    let (ua, zero) = (person("ua", 1, &[]), root());
    let wish = Wish {
        caller: &ua,
        target: &zero,
        named: true,
        group: None,
    };
    let bytes = |b: &[u8]| OsString::from_vec(b.to_vec());
    let allowed = |path: &[u8], args: &[OsString]| {
        rules.decide(&wish, Path::new(&bytes(path)), args).is_some()
    };
    assert!(
        allowed(b"/n/\xff", &[])
            && !allowed(b"/n/\xfe", &[])
            && !allowed("/n/\u{fffd}".as_bytes(), &[])
    );
    assert!(allowed(b"/n/b", &[bytes(b"\xfe\xfd")]) && !allowed(b"/n/b", &[bytes(b"\xfd\xfd")]));
}

#[test]
fn includes_are_read_in_place_and_in_order() {
    let dir = Dir::new("includes");
    fs::create_dir(dir.0.join("d")).unwrap();
    for (name, text) in [
        (
            "main",
            "ua ALL=/n/a\n#include \"part.%h\"\n@includedir d\n@includedir missing\nua ALL=!/n/z\n",
        ),
        ("part.box", "ua ALL=/n/b\n"),
        ("d/10", "ua ALL=/n/z\n"),
        ("d/9", "ua ALL=NOPASSWD: /n/z\n"),
        ("d/x.rpmsave", "bad"),
        ("d/x~", "bad"),
        ("loop", "@include loop\n"),
    ] {
        fs::write(dir.0.join(name), text).unwrap();
    }
    let load = |name: &str| {
        load(&dir.0.join(name), b"box.lan", &mut |path, directory| {
            if directory {
                return Ok(Vec::new());
            }
            fs::read(path).map_err(|e| format!(": {e}"))
        })
    };
    let rules = load("main").unwrap();
    let names: Vec<_> = rules
        .files
        .iter()
        .map(|f| {
            (
                f.path.strip_prefix(&dir.0).unwrap().to_str().unwrap(),
                f.directory,
            )
        })
        .collect();
    assert_eq!(
        names,
        [
            ("main", false),
            ("part.box", false),
            ("d/10", true),
            ("d/9", true)
        ]
    );
    let ua = person("ua", 2001, &[]);
    assert_eq!(decide(&rules, &ua, &root(), "/n/b", &[]), Some(true));
    assert_eq!(decide(&rules, &ua, &root(), "/n/z", &[]), None);
    let (files, errors) = load("loop").unwrap_err();
    assert!(
        files.len() == 129 && errors[0].why.contains("too many levels"),
        "{errors:?}"
    );
    // One bad file among them refuses everything.
    fs::write(dir.0.join("d/9"), "bad").unwrap();
    assert_eq!(load("main").unwrap_err().1[0].file, dir.0.join("d/9"));
}

#[test]
fn defaults_apply_in_order() {
    let rules = policy(
        "Defaults !env_reset, setenv, env_keep += \"EDITOR A_*\", env_keep -= PATH\n\
         Defaults secure_path=/bin:/sbin, timestamp_timeout=-1, passwd_tries = 1\n\
         Defaults timestamp_timeout=2.5, env_reset\n",
    );
    let d = &rules.defaults;
    assert!(d.env_reset && d.setenv && d.passwd_tries == 1 && d.timestamp_timeout == 2.5);
    assert_eq!(d.secure_path.as_deref(), Some(&b"/bin:/sbin"[..]));
    assert!(
        d.keeps(b"EDITOR", b"")
            && d.keeps(b"A_b", b"x")
            && !d.keeps(b"PATH", b"")
            && !d.keeps(b"A", b"")
    );
    assert!(!d.keeps(b"EDITOR", b"() { :; }"));
    assert_eq!(d.shown[2], b"env_keep+=\"EDITOR A_*\"");
}

/// mail_badpass reads. use_pty refuses the file, as any setting this sudo
/// does not carry out does: accepting it would run the command on the
/// caller's own terminal after the policy asked for a pseudoterminal.
#[test]
fn a_distribution_policy_reads() {
    let rules = policy(
        "Defaults\tenv_reset\nDefaults\tmail_badpass\n\
         Defaults\tsecure_path=\"/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin\"\n\
         root\tALL=(ALL:ALL) ALL\n",
    );
    assert!(rules.defaults.mail_badpass);
    assert!(read(b"Defaults\tuse_pty\nroot\tALL=(ALL:ALL) ALL\n").is_err());
    assert!(read(b"Defaults insults\n").is_err());
}

/// The first matching rule decided in the old policy, and without one there
/// was no grant.
#[test]
fn the_migration_keeps_every_decision() {
    let odd = "/nowhere/a,b:c=d#e*f?g[h]i\\j\"k!l(m)";
    let lines = [
        "permit ua as root cmd /nowhere/id nopass".to_string(),
        "permit ua as root cmd /nowhere/id".into(),
        "permit %wheel".into(),
        "permit %wheel as root nopass".into(),
        "permit %wheel as ub nopass".into(),
        "permit uw as ub cmd /nowhere/sh".into(),
        format!("permit ua cmd {odd} nopass"),
        "permit ua cmd /".into(),
    ];
    let people = [
        person("ua", 2001, &[("ua", 2001)]),
        person("uw", 2003, &[("uw", 2003), ("wheel", 10)]),
        person("ux", 2004, &[]),
    ];
    let targets = [root(), person("ub", 2002, &[])];
    let commands = [
        "/nowhere/id",
        "/nowhere/sh",
        "/id",
        odd,
        "/nowhere/a,b:c=d#eXfYghi\\j\"k!l(m)",
    ];
    let mut granted = 0;
    // Each ordered triple of lines.
    for n in 0..lines.len().pow(3) {
        let pick = [
            n % lines.len(),
            n / lines.len() % lines.len(),
            n / lines.len().pow(2),
        ];
        let old = parse_policy(&pick.map(|i| &lines[i][..]).join("\n")).unwrap();
        let new = policy(&translate(&old));
        for caller in &people {
            for target in &targets {
                for command in commands {
                    let before = old
                        .iter()
                        .find(|rule| {
                            let who = match &rule.who {
                                Who::User(name) => name.as_bytes() == caller.name,
                                Who::Group(name) => {
                                    caller.groups.iter().any(|g| g == name.as_bytes())
                                }
                            };
                            let named = rule.command.as_deref().is_none_or(|c| c == command);
                            who && rule.target.as_bytes() == target.name && named
                        })
                        .map(|rule| !rule.nopass);
                    let after = decide(&new, caller, target, command, &["-x", "a b"]);
                    assert_eq!(before, after, "{old:?} {caller:?} {target:?} {command}");
                    granted += usize::from(after.is_some());
                }
            }
        }
    }
    assert!(granted > 1000, "{granted}");
}

#[test]
fn images_ship_the_migrated_stock_policy() {
    let script = include_str!("../../../../scripts/install-layout.sh");
    let (_, rest) = script.split_once("<<'SUDOERS'\n").unwrap();
    let (shipped, _) = rest.split_once("SUDOERS\n").unwrap();
    let stock = parse_policy("permit %wheel as root nopass\n").unwrap();
    assert_eq!(shipped, translate(&stock));
    // Root keeps what it could do without a rule.
    let rules = policy(shipped);
    assert_eq!(
        decide(&rules, &root(), &person("ub", 2, &[]), "/n/a", &[]),
        Some(true)
    );
}
