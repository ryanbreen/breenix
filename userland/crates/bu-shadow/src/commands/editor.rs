//! One edit of a public file and its protected counterpart. Both private
//! copies are read and checked before either database changes.
use super::*;
use std::{collections::BTreeSet, os::unix::fs::OpenOptionsExt, process::Command};

struct Edit<'a> {
    root: &'a Path,
    tool: &'a str,
    dir: &'a Path,
    old: &'a Db,
    group: bool,
    quiet: bool,
    files: [&'static str; 2],
    /// False for group records without a gshadow.
    paired: bool,
}

pub(super) fn edit(root: &Path, tool: &str, a: &Args, old: &Db, dir: &Path) -> Result<()> {
    if !a.0.operands.is_empty() || a.has("passwd") && a.has("group") {
        return Err("incompatible options".into());
    }
    let group = a.has("group") || tool == "vigr" && !a.has("passwd");
    let mut files = if group {
        ["group", "gshadow"]
    } else {
        ["passwd", "shadow"]
    };
    if a.has("shadow") {
        files.reverse()
    }
    let edit = Edit {
        root,
        tool,
        dir,
        old,
        group,
        quiet: a.has("quiet"),
        files,
        paired: !group || a.has("shadow") || old.secrets.is_some(),
    };
    let mut second = false;
    loop {
        let Some(result) = edit.attempt(&mut second)? else {
            if !edit.quiet {
                eprintln!("{tool}: no changes")
            }
            return Ok(());
        };
        match result {
            Ok(db) => {
                publish(root, old, &db)?;
                edit.memberships(&db);
                return Ok(());
            }
            Err(why) => {
                if !edit.ask(&format!("{why}\nEdit again?"))? {
                    return Err("the account files are unchanged".into());
                }
            }
        }
    }
}

impl Edit<'_> {
    /// Edit the first file, and the second when it is wanted. The outer
    /// error ends the session, and the inner one allows another attempt.
    fn attempt(&self, second: &mut bool) -> Result<Option<Result<Db>>> {
        let [first, other] = self.files;
        let mut db = self.old.clone();
        let original = encode(table(&mut db, first), first)?;
        let bytes = self.open(first, &original)?;
        if bytes == original && !*second {
            return Ok(None);
        }
        match parsed(&bytes, first) {
            Ok(rows) => *table(&mut db, first) = rows,
            Err(why) => return Ok(Some(Err(why))),
        }
        if self.paired {
            if !*second {
                self.follow(&mut db);
                let lone = self.unmatched(&db).join("\n");
                if !self.quiet || !lone.is_empty() {
                    let break_line = if lone.is_empty() { "" } else { "\n" };
                    let question = format!("{lone}{break_line}{first} changed. Edit {other} too?");
                    *second = self.ask(&question)?;
                }
            }
            if *second {
                let draft = encode(table(&mut db, other), other)?;
                match parsed(&self.open(other, &draft)?, other) {
                    Ok(rows) => *table(&mut db, other) = rows,
                    Err(why) => return Ok(Some(Err(why))),
                }
            }
        }
        if db == *self.old {
            return Ok(None);
        }
        let problems = self.problems(&db);
        Ok(Some(if problems.is_empty() {
            Ok(db)
        } else {
            Err(problems.join("\n"))
        }))
    }

    /// Both group files list the members. An edit of one carries over to the
    /// other, for the groups that are in both.
    fn follow(&self, db: &mut Db) {
        let (true, Some(secrets)) = (self.group, &mut db.secrets) else {
            return;
        };
        for g in &mut db.groups {
            if let Some(s) = index(secrets, &g[0]).map(|i| &mut secrets[i]) {
                if self.files[0] == "group" {
                    s[3].clone_from(&g[3])
                } else {
                    g[3].clone_from(&s[3])
                }
            }
        }
    }

    fn unmatched(&self, db: &Db) -> Vec<String> {
        let (kind, public, secret, names) = if self.group {
            let Some(secrets) = &db.secrets else {
                return Vec::new();
            };
            ("group", &db.groups, secrets, ["group", "gshadow"])
        } else {
            ("user", &db.users, &db.passwords, ["passwd", "shadow"])
        };
        let lone = |rows: &Table, others: &Table, [here, there]: [&str; 2]| {
            rows.iter()
                .filter(|r| index(others, &r[0]).is_none())
                .map(|r| format!("{kind} '{}' is in {here} but not in {there}", shown(&r[0])))
                .collect::<Vec<_>>()
        };
        let mut found = lone(public, secret, names);
        found.extend(lone(secret, public, [names[1], names[0]]));
        found
    }

    fn problems(&self, db: &Db) -> Vec<String> {
        let mut found = self.unmatched(db);
        for u in &db.users {
            if !db.groups.iter().any(|g| g[2] == u[3]) {
                let (user, gid) = (shown(&u[0]), shown(&u[3]));
                found.push(format!(
                    "user '{user}' has primary group {gid}, which does not exist"
                ));
            }
        }
        if !self.group {
            return found;
        }
        for g in &db.groups {
            let secret = db.secrets.iter().flatten().find(|s| s[0] == g[0]);
            if secret.is_some_and(|s| s[3] != g[3]) {
                let group = shown(&g[0]);
                found.push(format!("group '{group}' has other members in gshadow"));
            }
        }
        // The old files can name a user whose account is gone. An edit may
        // keep that name, and may not introduce another.
        let known: BTreeSet<_> = named(self.old).map(|(_, user)| user).collect();
        for (group, user) in named(db) {
            if index(&db.users, user).is_none() && !known.contains(user) {
                let (group, user) = (shown(group), shown(user));
                found.push(format!(
                    "group '{group}' names '{user}', who has no account"
                ));
            }
        }
        found
    }

    /// Removing or renaming an account leaves its name in the group files,
    /// where a later account of that name would take up the membership.
    fn memberships(&self, db: &Db) {
        let gone: BTreeSet<_> = named(db)
            .filter(|(_, user)| {
                index(&self.old.users, user).is_some() && index(&db.users, user).is_none()
            })
            .collect();
        for (group, user) in gone {
            eprintln!(
                "{}: group '{}' still names '{}', who no longer has an account; use vigr to change it",
                self.tool,
                shown(group),
                shown(user)
            );
        }
    }

    /// Ask on standard error, and take a line that starts with y as consent.
    fn ask(&self, question: &str) -> Result<bool> {
        eprint!("{}: {question} [y/N] ", self.tool);
        let mut answer = Vec::new();
        interruptible(|| {
            // Read by byte, so that the next editor finds the rest.
            let mut byte = [0];
            loop {
                match bu_sys::shell::read(0, &mut byte) {
                    Ok(0) => {
                        eprintln!();
                        return Ok(());
                    }
                    Ok(_) if byte == *b"\n" => return Ok(()),
                    Ok(_) if answer.is_empty() => answer.extend(byte),
                    Ok(_) => {}
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                    Err(e) => return Err(ioerr(e)),
                }
            }
        })?;
        Ok(matches!(answer[..], [b'y' | b'Y']))
    }

    /// Run the editor on a private copy. `bytes` fill it on the first visit.
    fn open(&self, file: &str, bytes: &[u8]) -> Result<Vec<u8>> {
        match fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(self.dir.join(file))
        {
            Ok(mut f) => f
                .write_all(bytes)
                .and_then(|_| f.sync_all())
                .map_err(ioerr)?,
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(ioerr(e)),
        }
        let editor = ["VISUAL", "EDITOR"]
            .iter()
            .find_map(|key| std::env::var_os(key).filter(|s| !s.is_empty()))
            .unwrap_or_else(|| "/bin/vi".into());
        let mut cmd = Command::new(editor);
        cmd.arg(file)
            .current_dir(self.dir)
            .env("TMPDIR", fs::canonicalize(self.dir).map_err(ioerr)?);
        if !interruptible(|| cmd.status().map_err(ioerr))?.success() {
            return Err("editor failed".into());
        }
        read(
            self.root,
            &format!(".account-edit-{}/{file}", std::process::id()),
            0o600,
        )?
        .ok_or_else(|| "missing edited file".into())
    }
}

/// Let a signal end the session normally while it waits for the user. The
/// cleanup process keeps its mask and handles the abandoned files.
fn interruptible<T>(wait: impl FnOnce() -> Result<T>) -> Result<T> {
    let blocked = bu_sys::SignalSet::current().map_err(ioerr)?;
    bu_sys::SignalSet::default().restore().map_err(ioerr)?;
    let result = wait();
    blocked.restore().map_err(ioerr)?;
    result
}

fn table<'a>(db: &'a mut Db, file: &str) -> &'a mut Table {
    match file {
        "passwd" => &mut db.users,
        "shadow" => &mut db.passwords,
        "group" => &mut db.groups,
        _ => groups::protected(db),
    }
}

fn parsed(bytes: &[u8], file: &str) -> Result<Table> {
    // A file cut short inside a record has no final newline.
    if !bytes.ends_with(b"\n") {
        return Err(format!("incomplete {file} file"));
    }
    decode(bytes, file)
}

/// Each group's members and administrators.
fn named(db: &Db) -> impl Iterator<Item = (&[u8], &[u8])> {
    db.groups.iter().flat_map(|g| {
        let secret = db.secrets.iter().flatten().filter(|s| s[0] == g[0]);
        let admins = secret.flat_map(|s| members(&s[2]));
        members(&g[3]).chain(admins).map(|user| (&g[0][..], user))
    })
}

fn shown(name: &[u8]) -> std::path::Display<'_> {
    path(name).display()
}
