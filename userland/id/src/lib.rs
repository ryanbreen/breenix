#![forbid(unsafe_code)]
use bu_diag::Diagnostics;
use bu_opt::{Arg, Spec};
use bu_quote::Style;
use bu_sys::identity::{parse::id, session};
#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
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
    Spec::new("context", Some('Z'), Arg::Flag),
    Spec::new("group", Some('g'), Arg::Flag),
    Spec::new("groups", Some('G'), Arg::Flag),
    Spec::new("name", Some('n'), Arg::Flag),
    Spec::new("real", Some('r'), Arg::Flag),
    Spec::new("user", Some('u'), Arg::Flag),
    Spec::new("zero", Some('z'), Arg::Flag),
    Spec::new("", Some('a'), Arg::Flag),
    Spec::new("help", None, Arg::Flag),
    Spec::new("version", None, Arg::Flag),
];

fn login_owner(
    terminal: Option<&std::ffi::OsStr>,
    owner: impl FnOnce() -> Option<u32>,
) -> Option<u32> {
    match terminal {
        // grant_terminal leaves the console owned by root for every login.
        None => None,
        Some(t) if t == "console" => None,
        Some(_) => owner(),
    }
}

#[test]
fn login_requires_a_terminal_granted_to_the_account() {
    assert_eq!(login_owner(Some("console".as_ref()), || Some(0)), None);
    assert_eq!(login_owner(Some("tty1".as_ref()), || Some(0)), Some(0));
    assert_eq!(
        login_owner(Some("pts/2".as_ref()), || Some(1000)),
        Some(1000)
    );
}

pub fn main(argv: impl Iterator<Item = std::ffi::OsString>) -> ExitCode {
    run_with_args("id", env!("CARGO_PKG_VERSION"), argv)
}

pub fn run_with_args(
    name: &str,
    version: &str,
    argv: impl Iterator<Item = std::ffi::OsString>,
) -> ExitCode {
    let diag = Diagnostics(name);
    if let Err(e) = bu_sys::default_sigpipe() {
        return diag.error(e, 1);
    }
    let args: Vec<_> = argv.skip(1).collect();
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
            "version" => return diag.version(version, 0),
            _ => {}
        }
    }
    let operands = parsed.operands;

    if matches!(name, "whoami" | "logname") {
        if let Some(arg) = operands.first() {
            return diag.usage(
                format!(
                    "extra operand {}",
                    String::from_utf8(Style::Locale.quote_bytes(arg.as_encoded_bytes()))
                        .expect("locale quoting escapes invalid bytes")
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
            return diag.error("printing only names or real IDs requires -u, -g, or -G", 1)
        }
        0 if zero => return diag.error("option --zero not permitted in default format", 1),
        0 => true,
        1 => false,
        _ => return diag.error("cannot print \"only\" of more than one choice", 1),
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    let passwd = std::fs::read("/etc/passwd").unwrap_or_default();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    let group_file = std::fs::read("/etc/group").unwrap_or_default();
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    let (users, by_name, group_names, members) = {
        let mut users = BTreeMap::new();
        let mut by_name = BTreeMap::new();
        for line in passwd.split(|&b| b == b'\n') {
            let fields: Vec<_> = line.split(|&b| b == b':').collect();
            if let [key, _, uid, gid, _, _, _] = fields.as_slice() {
                if let (Some(u), Some(g)) = (id(uid), id(gid)) {
                    users.entry(u).or_insert(*key);
                    by_name.entry(*key).or_insert((u, g));
                }
            }
        }
        let mut group_names = BTreeMap::new();
        let mut members = Vec::new();
        for line in group_file.split(|&b| b == b'\n') {
            let fields: Vec<_> = line.split(|&b| b == b':').collect();
            if let [key, _, gid, list] = fields.as_slice() {
                if let Some(g) = id(gid) {
                    group_names.entry(g).or_insert(*key);
                    members.push((g, *list));
                }
            }
        }

        (users, by_name, group_names, members)
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
    let name_of = |id, user| {
        let db = if user { &users } else { &group_names };
        db.get(&id).map(|s| s.to_vec())
    };
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
    let name_of = |id, user| {
        use std::os::unix::ffi::OsStringExt;
        if user {
            bu_sys::owner_name(id)
        } else {
            bu_sys::group_name(id)
        }
        .map(|s| s.into_vec())
    };
    let login = if name == "logname" {
        let owner = (0..=2).find_map(|fd| {
            login_owner(
                session::terminal_name(fd)
                    .as_ref()
                    .map(std::ffi::OsStr::new),
                || session::terminal_owner(fd),
            )
        });
        match owner.filter(|uid| name_of(*uid, true).is_some()) {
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
                let key = arg.as_encoded_bytes();
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
                let account = bu_sys::identity::user_by_name(key).or_else(|| {
                    if name == "groups" {
                        return None;
                    }
                    let number = id(key.strip_prefix(b"+").unwrap_or(key))?;
                    bu_sys::identity::user_by_uid(number)
                });
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
                let account = by_name.get_key_value(key).or_else(|| {
                    if name == "groups" {
                        return None;
                    }
                    // Only the operand syntax permits a leading plus.
                    let number = id(key.strip_prefix(b"+").unwrap_or(key))?;
                    by_name.get_key_value(users.get(&number)?)
                });
                let Some(account) = account else {
                    diag.error(
                        format!(
                            "{}: no such user",
                            String::from_utf8(Style::Locale.quote_bytes(key))
                                .expect("locale quoting escapes invalid bytes")
                        ),
                        1,
                    );
                    failed = true;
                    continue;
                };
                if name == "groups" {
                    out.write_all(key)?;
                    out.write_all(b" : ")?;
                }
                #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
                let (uid, gid, extra) = (
                    account.uid,
                    account.gid,
                    if groups || default {
                        account.group_list()?
                    } else {
                        Vec::new()
                    },
                );
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
                let (&login, &(uid, gid)) = account;
                #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "freebsd")))]
                let extra = members
                    .iter()
                    .filter_map(|&(g, list)| {
                        list.split(|&b| b == b',').any(|v| v == login).then_some(g)
                    })
                    .collect();
                (uid, uid, gid, gid, extra)
            } else {
                let (uid, euid) = bu_sys::user_ids();
                (
                    uid,
                    login.unwrap_or(euid),
                    bu_sys::real_gid(),
                    bu_sys::effective_gid(),
                    #[cfg(not(any(
                        target_os = "linux",
                        target_os = "macos",
                        target_os = "freebsd"
                    )))]
                    session::groups(),
                    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
                    if groups || default {
                        session::groups()?
                    } else {
                        Vec::new()
                    },
                )
            };
            let mut ids = Vec::new();
            for g in [gid, egid].into_iter().chain(supplementary) {
                if !ids.contains(&g) {
                    ids.push(g);
                }
            }
            let mut display = |id: u32, is_user: bool| match name_of(id, is_user).as_deref() {
                Some(s) if names => s.to_vec(),
                Some(s) if default => [format!("{id}(").as_bytes(), s, b")"].concat(),
                None if names => {
                    let kind = if is_user { "user" } else { "group" };
                    diag.error(format!("cannot find name for {kind} ID {id}"), 1);
                    failed = true;
                    if matches!(name, "whoami" | "logname") {
                        Vec::new()
                    } else {
                        id.to_string().into_bytes()
                    }
                }
                _ => id.to_string().into_bytes(),
            };
            if user {
                let value = display(if real { uid } else { euid }, true);
                if value.is_empty() {
                    continue;
                }
                out.write_all(&value)?;
            } else if group {
                out.write_all(&display(if real { gid } else { egid }, false))?;
            } else {
                if default {
                    out.write_all(b"uid=")?;
                    out.write_all(&display(uid, true))?;
                    out.write_all(b" gid=")?;
                    out.write_all(&display(gid, false))?;
                    if uid != euid {
                        out.write_all(b" euid=")?;
                        out.write_all(&display(euid, true))?;
                    }
                    if gid != egid {
                        out.write_all(b" egid=")?;
                        out.write_all(&display(egid, false))?;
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
                    out.write_all(&display(g, false))?;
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
