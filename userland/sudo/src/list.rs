//! What -l prints.
use bu_sudoers::{Args, Command, Grant, Item, Person, Policy, Runas, Spec, What, Who};
use std::os::unix::ffi::OsStrExt;

fn who(item: &Item<Who>) -> Vec<u8> {
    let mut text = if item.negated {
        b"!".to_vec()
    } else {
        Vec::new()
    };
    match &item.value {
        Who::All => text.extend(b"ALL"),
        Who::Name(name) => text.extend(name),
        Who::Id(id) => text.extend(format!("#{id}").bytes()),
        Who::Group(name) => {
            text.push(b'%');
            text.extend(name);
        }
        Who::GroupId(id) => text.extend(format!("%#{id}").bytes()),
    }
    text
}
fn join(items: &[Item<Who>]) -> Vec<u8> {
    items.iter().map(who).collect::<Vec<_>>().join(&b", "[..])
}

fn command(command: &Command) -> Vec<u8> {
    let mut text = if command.negated {
        b"!".to_vec()
    } else {
        Vec::new()
    };
    match &command.what {
        What::All => text.extend(b"ALL"),
        What::Path(path, args) => {
            text.extend(path);
            match args {
                Args::Any => {}
                Args::None => text.extend(b" \"\""),
                Args::Like(pattern) => {
                    text.push(b' ');
                    text.extend(pattern);
                }
            }
        }
    }
    text
}

fn short(spec: &Spec, out: &mut Vec<u8>) {
    let mut before: Option<&Command> = None;
    for own in &spec.commands {
        // Commands with the same runas list share a line.
        if before.is_some_and(|b| b.runas == own.runas) {
            out.extend(b", ");
        } else {
            out.extend(if before.is_some() {
                &b"\n    ("[..]
            } else {
                b"    ("
            });
            out.extend(runas(own.runas.as_deref()));
            out.extend(b") ");
            before = None;
        }
        let tag = |now: Option<bool>, old: Option<bool>, on: &'static str, off: &'static str| {
            let tag = match now {
                Some(value) if now != old => [off, on][usize::from(value)],
                _ => "",
            };
            tag.bytes()
        };
        out.extend(tag(
            own.passwd,
            before.and_then(|b| b.passwd),
            "PASSWD: ",
            "NOPASSWD: ",
        ));
        out.extend(tag(
            own.setenv,
            before.and_then(|b| b.setenv),
            "SETENV: ",
            "NOSETENV: ",
        ));
        out.extend(command(own));
        before = Some(own);
    }
    out.push(b'\n');
}
fn runas(runas: Option<&Runas>) -> Vec<u8> {
    let Some(runas) = runas else {
        return b"root".to_vec();
    };
    let mut text = join(&runas.users);
    if !runas.groups.is_empty() {
        text.extend(b" : ");
        text.extend(join(&runas.groups));
    }
    text
}

fn long<'a>(spec: &Spec, commands: impl Iterator<Item = &'a Command>, out: &mut Vec<u8>) {
    let mut before: Option<&Command> = None;
    for own in commands {
        let same = before.is_some_and(|b| {
            (&b.runas, b.passwd, b.setenv) == (&own.runas, own.passwd, own.setenv)
        });
        if !same {
            out.extend(b"\nSudoers entry: ");
            out.extend(spec.file.as_os_str().as_bytes());
            out.extend(format!(", line {}\n", spec.line).bytes());
            let (users, groups) = match own.runas.as_deref() {
                None => (b"root".to_vec(), Vec::new()),
                Some(runas) => (join(&runas.users), join(&runas.groups)),
            };
            for (name, list) in [("RunAsUsers", users), ("RunAsGroups", groups)] {
                if !list.is_empty() {
                    out.extend(format!("    {name}: ").bytes());
                    out.extend(list);
                    out.push(b'\n');
                }
            }
            let mut options = Vec::new();
            options.extend(
                own.passwd
                    .map(|on| if on { "authenticate" } else { "!authenticate" }),
            );
            options.extend(own.setenv.map(|on| if on { "setenv" } else { "!setenv" }));
            if !options.is_empty() {
                out.extend(format!("    Options: {}\n", options.join(", ")).bytes());
            }
            out.extend(b"    Commands:\n");
        }
        out.push(b'\t');
        out.extend(command(own));
        out.push(b'\n');
        before = Some(own);
    }
}

/// The rules for this person.
pub fn rules(policy: &Policy, person: &Person, host: &[u8], verbose: bool) -> Vec<u8> {
    let mut out = Vec::new();
    let on = [&person.name[..], b" on ", host, b":\n"].concat();
    if !policy.defaults.shown.is_empty() {
        out.extend(b"Matching Defaults entries for ");
        out.extend(&on);
        out.extend(b"    ");
        out.extend(policy.defaults.shown.join(&b", "[..]));
        out.extend(b"\n\n");
    }
    out.extend(b"User ");
    out.extend(&person.name);
    out.extend(b" may run the following commands on ");
    out.extend(host);
    out.extend(b":\n");
    for spec in policy.entries(person) {
        if verbose {
            long(spec, spec.commands.iter(), &mut out);
        } else {
            short(spec, &mut out);
        }
    }
    out
}

/// The one rule that allows a command, for -ll.
pub fn rule(grant: &Grant) -> Vec<u8> {
    let mut out = Vec::new();
    long(grant.spec, std::iter::once(grant.command), &mut out);
    out
}

#[test]
fn listings_show_each_rule() {
    let text = "Defaults env_reset, secure_path=/bin\n\
        ua ALL=(ub, !#5 : g) NOPASSWD: /bin/a \"\", SETENV: !/bin/b x, (root) PASSWD: ALL\nua ALL=/bin/c\nub ALL=ALL\n";
    let path = std::path::Path::new("/etc/sudoers");
    let policy = bu_sudoers::load(path, b"", &mut |_, _| Ok(text.into())).unwrap();
    let person = Person {
        name: b"ua".to_vec(),
        ..Person::default()
    };
    let shown = |verbose| String::from_utf8(rules(&policy, &person, b"box", verbose)).unwrap();
    assert_eq!(
        shown(false),
        "Matching Defaults entries for ua on box:\n    env_reset, secure_path=/bin\n\n\
         User ua may run the following commands on box:\n    \
         (ub, !#5 : g) NOPASSWD: /bin/a \"\", SETENV: !/bin/b x\n    \
         (root) PASSWD: SETENV: ALL\n    (root) /bin/c\n"
    );
    assert!(shown(true).ends_with(
        "Sudoers entry: /etc/sudoers, line 2\n    RunAsUsers: root\n    \
         Options: authenticate, setenv\n    Commands:\n\tALL\n\n\
         Sudoers entry: /etc/sudoers, line 3\n    RunAsUsers: root\n    Commands:\n\t/bin/c\n"
    ));
}
