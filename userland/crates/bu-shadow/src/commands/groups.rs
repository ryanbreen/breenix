use super::*;
use std::{os::unix::process::CommandExt, process::Command};

pub(super) fn protected(db: &mut Db) -> &mut Table {
    db.secrets.get_or_insert_with(|| {
        db.groups
            .iter()
            .map(|g| vec![g[0].clone(), b"!".to_vec(), vec![], g[3].clone()])
            .collect()
    })
}
fn checked_list(users: &Table, value: &[u8]) -> Result<Vec<u8>> {
    let mut seen = std::collections::BTreeSet::new();
    if !value.is_empty() {
        for member in value.split(|b| *b == b',') {
            user_row(users, name(member)?)?;
            if !seen.insert(member) {
                return Err("duplicate member".into());
            }
        }
    }
    Ok(value.to_vec())
}

pub(super) fn manage(db: &mut Db, a: &Args, uid: u32, group: &[u8]) -> Result<()> {
    let i = lookup(&db.groups, group)?;
    let j = lookup(protected(db), group)?;
    let lists = a.has("administrators") || a.has("members");
    let modes = ["add", "delete", "remove-password", "restrict"]
        .iter()
        .filter(|k| a.has(k))
        .count()
        + usize::from(lists);
    if modes > 1 {
        return Err("incompatible options".into());
    }
    if uid != 0 {
        let login = &caller(db, uid)?[0];
        let admins = &db.secrets.as_ref().ok_or("missing gshadow")?[j][2];
        if lists || !members(admins).any(|m| m == login) {
            return Err("group administrator required".into());
        }
    }
    let secret = &mut db.secrets.as_mut().ok_or("missing gshadow")?[j];
    if let Some(v) = a.get("administrators") {
        secret[2] = checked_list(&db.users, v)?;
    }
    if let Some(v) = a.get("members") {
        secret[3] = checked_list(&db.users, v)?;
    }
    if let Some(v) = a.get("add").or(a.get("delete")) {
        user_row(&db.users, name(v)?)?;
        let mut current: Vec<_> = members(&secret[3]).collect();
        if a.has("delete") {
            if !current.contains(&v) {
                return Err("not a member".into());
            }
            current.retain(|m| *m != v)
        } else if !current.contains(&v) {
            current.push(v)
        }
        secret[3] = current.join(&b',');
    }
    db.groups[i][3] = secret[3].clone();
    if a.has("remove-password") {
        secret[1].clear()
    }
    if a.has("restrict") {
        secret[1] = b"!".to_vec()
    }
    if modes == 0 {
        secret[1] = passwords::new_password()?
    }
    Ok(())
}

fn operands<'a>(a: &'a Args) -> (bool, &'a [&'a OsStr]) {
    let words = a.0.operands.as_slice();
    if words.first().is_some_and(|w| *w == "-") {
        (true, &words[1..])
    } else {
        (false, words)
    }
}

/// The reference names an unknown group before it checks privilege, from the
/// system's group file, which every user may read.
pub(super) fn require_listed(a: &Args) -> Result<()> {
    let Some(group) = operands(a).1.first() else {
        return Ok(());
    };
    let file = fs::read("/etc/group").map_err(ioerr)?;
    let mut prefix = group.as_bytes().to_vec();
    prefix.push(b':');
    if file
        .split(|b| *b == b'\n')
        .any(|line| line.starts_with(&prefix))
    {
        Ok(())
    } else {
        Err("no such group".into())
    }
}

// sg has no installed privilege. Reparse only a fixed set of switches in
// the installed newgrp, with the group following the end-of-options marker.
pub(super) fn forward(a: &Args) -> Result<()> {
    let (login, args) = operands(a);
    let (group, command) = match args {
        [g] => (*g, a.get("command")),
        [g, c] if !a.has("command") => (*g, Some(c.as_bytes())),
        _ => return Err("expected a group and optional command".into()),
    };
    name(group.as_bytes())?;
    if bu_sys::user_ids() == (0, 0) {
        return enter(a, 0, Some((group, command)));
    }
    let mut cmd = Command::new("/usr/bin/newgrp");
    if let Some(text) = command {
        cmd.arg("-c").arg(OsStr::from_bytes(text));
    }
    cmd.arg("--");
    if login {
        cmd.arg("-");
    }
    Err(ioerr(cmd.arg(group).exec()))
}

pub(super) fn enter(a: &Args, uid: u32, sg: Option<(&OsStr, Option<&[u8]>)>) -> Result<()> {
    let (login, args) = operands(a);
    let args = match &sg {
        Some((group, _)) => std::slice::from_ref(group),
        None => args,
    };
    let root = Path::new("/");
    let db = snapshot(root)?;
    let user = caller(&db, uid)?;
    let group = match args {
        [] => db
            .groups
            .iter()
            .find(|g| g[2] == user[3])
            .ok_or("missing primary group")?,
        [g] => &db.groups[lookup(&db.groups, name(g.as_bytes())?)?],
        _ => return Err("expected at most one group".into()),
    };
    let gid = number(&group[2])?;
    let protected = db
        .secrets
        .as_ref()
        .map(|s| lookup(s, &group[0]).map(|i| &s[i]))
        .transpose()?;
    let member = group[2] == user[3]
        || members(&group[3]).any(|m| m == user[0])
        || protected.is_some_and(|s| members(&s[2]).any(|m| m == user[0]));
    let hash = protected.map_or(&[][..], |s| s[1].as_slice());
    let empty = db.passwords[lookup(&db.passwords, &user[0])?][1].is_empty();
    if uid != 0 && (!member || empty && hash.starts_with(b"$")) {
        if !hash.starts_with(b"$") {
            return Err("group access denied".into());
        }
        passwords::verify(hash, &passwords::prompt("Password: ")?)?;
    }
    let mut groups = session::groups();
    for id in [bu_sys::real_gid(), gid] {
        if !groups.contains(&id) {
            groups.push(id)
        }
    }
    let user_name = std::str::from_utf8(&user[0]).map_err(|_| "invalid login")?;
    {
        let _lock = ac::Lock::acquire(root)?;
        if Db::load(root)? != db {
            return Err("account database changed".into());
        }
        session::take_identity(user_name, uid, gid, &groups)?;
    }
    // The identity change checks all saved IDs. No program lookup, home
    // traversal, or interpretation of the command happens before that point.
    let command = sg.map_or_else(|| a.get("command"), |(_, cmd)| cmd);
    let shell = if command.is_some() {
        Path::new("/bin/sh")
    } else {
        path(&user[6])
    };
    let mut child = Command::new(shell);
    if login {
        let mut arg0 = OsString::from("-");
        arg0.push(shell.file_name().ok_or("invalid shell")?);
        child
            .arg0(arg0)
            .env_clear()
            .env("HOME", path(&user[5]))
            .env("SHELL", path(&user[6]))
            .env("USER", user_name)
            .env("LOGNAME", user_name)
            .env("PATH", "/usr/bin:/bin")
            .current_dir(path(&user[5]));
        if let Some(term) = std::env::var_os("TERM") {
            child.env("TERM", term);
        }
    }
    if let Some(text) = command {
        child.arg("-c").arg(OsStr::from_bytes(text));
    }
    Err(ioerr(child.exec()))
}
