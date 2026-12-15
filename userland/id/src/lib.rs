use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use bu_sys::accounts::{
    self,
    parse::{Group, Passwd},
    session,
};
use std::collections::BTreeMap;
use std::io::Write;
use std::process::ExitCode;

const HELP: &str = "Usage: id [OPTION]... [USER]...
Show process credentials or look up each USER by name or numeric ID.
  -u, --user       Show the user ID
  -g, --group      Show the primary group ID
  -G, --groups     List group IDs
  -n, --name       Select names instead of numbers
  -r, --real       Use real IDs
  -z, --zero       Separate values with NUL
  -Z, --context    Request a security label (unsupported)
  -a               Accepted for compatibility
      --help       Show usage
      --version    Show the release
";

const OPTIONS: &[Spec] = &[
    Spec::new("user", Some('u'), Arg::Flag),
    Spec::new("group", Some('g'), Arg::Flag),
    Spec::new("groups", Some('G'), Arg::Flag),
    Spec::new("name", Some('n'), Arg::Flag),
    Spec::new("real", Some('r'), Arg::Flag),
    Spec::new("zero", Some('z'), Arg::Flag),
    Spec::new("context", Some('Z'), Arg::Flag),
    Spec::new("", Some('a'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn login_owner(terminal: Option<&str>, owner: impl FnOnce() -> Option<u32>) -> Option<u32> {
    match terminal {
        // grant_terminal leaves the console owned by root for every login.
        None | Some("console") => None,
        Some(_) => owner(),
    }
}

#[test]
fn login_requires_a_terminal_granted_to_the_account() {
    assert_eq!(login_owner(Some("console"), || Some(0)), None);
    assert_eq!(login_owner(Some("tty1"), || Some(0)), Some(0));
    assert_eq!(login_owner(Some("pts/2"), || Some(1000)), Some(1000));
}

pub fn run(name: &str) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    let table = if name == "id" { OPTIONS } else { &OPTIONS[8..] };
    let parsed = match bu_opt::getopt_long(table, &args) {
        Ok(parsed) => parsed,
        Err(e) => return diag.usage(e, 1),
    };
    for option in &parsed.options {
        match option.name {
            "help" => return diag.help(match name {
                "groups" => "Usage: groups [USER]...\nList group names for each USER or this process.\n",
                "whoami" => "Usage: whoami [--help] [--version]\nShow the effective account name.\n",
                "logname" => "Usage: logname [--help] [--version]\nShow the login account for this terminal.\n",
                _ => HELP
            }, 0),
            "version" => return diag.version(env!("CARGO_PKG_VERSION"), 0),
            _ => {}
        }
    }
    let operands = parsed.operands;

    if matches!(name, "whoami" | "logname") {
        if let Some(arg) = operands.first() {
            return diag.usage(
                format!(
                    "extra operand {}",
                    Style::Locale.quote(&arg.to_string_lossy())
                ),
                1,
            );
        }
    }
    let has = |key| parsed.options.iter().any(|o| o.name == key);
    if has("context") {
        return diag.error("--context (-Z) works only on an SELinux-enabled kernel", 1);
    }
    let user = has("user") || matches!(name, "whoami" | "logname");
    let group = has("group");
    let groups = has("groups") || name == "groups";
    let names = has("name") || name != "id";
    let real = has("real");
    let zero = has("zero");
    let default = match u8::from(user) + u8::from(group) + u8::from(groups) {
        0 if names || real => {
            return diag.error("cannot print only names or real IDs in default format", 1)
        }
        0 if zero => return diag.error("option --zero not permitted in default format", 1),
        0 => true,
        1 => false,
        _ => return diag.error("cannot print \"only\" of more than one choice", 1),
    };
    let passwd = std::fs::read_to_string("/etc/passwd").unwrap_or_default();
    let group_file = std::fs::read_to_string("/etc/group").unwrap_or_default();
    let users: BTreeMap<_, _> = passwd
        .lines()
        .filter_map(|line| Passwd::parse(line.as_bytes()))
        .map(|p| (p.uid, String::from_utf8_lossy(p.fields[0])))
        .collect();
    let group_names: BTreeMap<_, _> = group_file
        .lines()
        .filter_map(|line| Group::parse(line.as_bytes()))
        .map(|g| (g.gid, String::from_utf8_lossy(g.fields[0])))
        .collect();
    let login = if name == "logname" {
        let owner = (0..=2).find_map(|fd| {
            login_owner(session::terminal_name(fd).as_deref(), || {
                session::terminal_owner(fd)
            })
        });
        match owner.filter(|uid| users.contains_key(uid)) {
            Some(uid) => Some(uid),
            None => return diag.error("no login name", 1),
        }
    } else {
        None
    };
    let mut failed = false;
    let output = bu_io::stdout(|out| {
        for index in 0..operands.len().max(1) {
            let (uid, euid, gid, egid, supplementary) = if let Some(arg) = operands.get(index) {
                let key = arg.to_string_lossy();
                let lookup = |s: &str| accounts::lookup(&passwd, &group_file, s);
                let account = lookup(&key).or_else(|| {
                    let number = key.parse::<u32>().ok()?;
                    lookup(users.get(&number)?)
                });
                let Some(account) = account else {
                    let reason = if name == "groups" {
                        "no such user"
                    } else {
                        "no such user: Invalid argument"
                    };
                    diag.error(format!("{}: {reason}", Style::Locale.quote(&key)), 1);
                    failed = true;
                    continue;
                };
                if name == "groups" {
                    write!(out, "{key} : ")?;
                }
                (
                    account.uid,
                    account.uid,
                    account.gid,
                    account.gid,
                    account.groups,
                )
            } else {
                let (uid, euid) = bu_sys::user_ids();
                (
                    uid,
                    login.unwrap_or(euid),
                    bu_sys::real_gid(),
                    bu_sys::effective_gid(),
                    session::groups(),
                )
            };
            let mut ids = Vec::new();
            for g in [gid, egid].into_iter().chain(supplementary) {
                if !ids.contains(&g) {
                    ids.push(g);
                }
            }
            let mut display = |id: u32, is_user: bool| {
                let db = if is_user { &users } else { &group_names };
                match db.get(&id) {
                    Some(s) if names => s.to_string(),
                    Some(s) if default => format!("{id}({s})"),
                    None if names => {
                        let kind = if is_user { "user" } else { "group" };
                        diag.error(format!("cannot find name for {kind} ID {id}"), 1);
                        failed = true;
                        if matches!(name, "whoami" | "logname") {
                            String::new()
                        } else {
                            id.to_string()
                        }
                    }
                    _ => id.to_string(),
                }
            };
            if user {
                let value = display(if real { uid } else { euid }, true);
                if value.is_empty() {
                    continue;
                }
                write!(out, "{value}")?;
            } else if group {
                write!(out, "{}", display(if real { gid } else { egid }, false))?;
            } else {
                if default {
                    write!(
                        out,
                        "uid={} gid={}",
                        display(uid, true),
                        display(gid, false)
                    )?;
                    if uid != euid {
                        write!(out, " euid={}", display(euid, true))?;
                    }
                    if gid != egid {
                        write!(out, " egid={}", display(egid, false))?;
                    }
                    write!(out, " groups=")?;
                }
                let sep = if zero {
                    "\0"
                } else if default {
                    ","
                } else {
                    " "
                };
                for (i, g) in ids.into_iter().enumerate() {
                    if i != 0 {
                        write!(out, "{sep}")?;
                    }
                    write!(out, "{}", display(g, false))?;
                }
                if zero && operands.len() > 1 {
                    out.write_all(b"\0")?;
                }
            }
            out.write_all(if zero { b"\0" } else { b"\n" })?;
        }
        Ok(())
    });
    diag.finish(output, u8::from(failed))
}
