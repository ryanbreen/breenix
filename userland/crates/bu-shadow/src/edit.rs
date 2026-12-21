use super::*;
use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    os::unix::fs::MetadataExt,
};

pub fn check(db: &mut Db, tool: &str, a: &Args, root: &Path) -> Result<()> {
    if a.has("sort") {
        db.validate()?;
        let (primary, other) = if tool == "pwck" {
            (&mut db.users, Some(&mut db.passwords))
        } else {
            (&mut db.groups, db.secrets.as_mut())
        };
        primary.sort_by_key(|r| parse::id(&r[2]));
        if let Some(secondary) = other {
            let order: BTreeMap<_, _> = primary
                .iter()
                .enumerate()
                .map(|(i, r)| (&r[0], i))
                .collect();
            secondary.sort_by_key(|r| order[&r[0]]);
        }
        return Ok(());
    }
    if tool == "grpck" {
        let mut invalid = false;
        for (label, rows) in [
            ("group", Some(&db.groups)),
            ("shadow group", db.secrets.as_ref()),
        ] {
            for row in rows.into_iter().flatten() {
                for member in members(&row[3]) {
                    if index(&db.users, member).is_none() {
                        invalid = true;
                        if !a.has("silence-warnings") {
                            let g = std::str::from_utf8(&row[0]).map_err(|_| "invalid group")?;
                            let n = std::str::from_utf8(member).map_err(|_| "invalid member")?;
                            println!("{label} {g}: no user {n}\ndelete member '{n}'? No");
                        }
                    }
                }
            }
        }
        if invalid {
            println!("grpck: no changes");
            return Err(String::new());
        }
    } else {
        let mut errors = Vec::new();
        let names = |rows: &Table| rows.iter().map(|r| r[0].clone()).collect::<BTreeSet<_>>();
        let users = names(&db.users);
        let passwords = names(&db.passwords);
        let gids: BTreeSet<_> = db.groups.iter().map(|r| &r[2]).collect();
        for (i, row) in db.users.iter().enumerate() {
            let label = format!(
                "passwd line {} user '{}'",
                i + 1,
                String::from_utf8_lossy(&row[0])
            );
            if !passwords.contains(&row[0]) {
                errors.push(format!("{label}: missing shadow entry"));
            }
            if !gids.contains(&row[3]) {
                errors.push(format!(
                    "{label}: missing primary group {}",
                    String::from_utf8_lossy(&row[3])
                ));
            }
            if !a.has("quiet") {
                for (field, kind, exists) in [
                    (
                        &row[5],
                        "home directory",
                        root.join(path(&row[5][1..])).is_dir(),
                    ),
                    (
                        &row[6],
                        "login shell",
                        root.join(path(&row[6][1..])).is_file(),
                    ),
                ] {
                    if !exists {
                        errors.push(format!(
                            "{label}: missing {kind} '{}'",
                            path(field).display()
                        ));
                    }
                }
            }
        }
        for (i, row) in db.passwords.iter().enumerate() {
            let label = format!(
                "shadow line {} user '{}'",
                i + 1,
                String::from_utf8_lossy(&row[0])
            );
            if !users.contains(&row[0]) {
                errors.push(format!("{label}: missing passwd entry"));
            }
            if parse::id(&row[2]).is_some_and(|d| d > ac::today()) {
                errors.push(format!("{label}: future password change date"));
            }
        }
        if !errors.is_empty() {
            return Err(errors.join("\n"));
        }
    }
    db.validate()
}

#[derive(Default)]
pub(super) struct Defaults(BTreeMap<Vec<u8>, Vec<u8>>);
impl Defaults {
    pub(super) fn load(root: &Path) -> Result<Self> {
        let mut config = Self::default();
        for file in ["login.defs", "default/useradd"] {
            if file.contains('/') {
                match fs::symlink_metadata(root.join("etc/default")) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    Ok(m)
                        if m.is_dir()
                            && m.uid() == bu_sys::user_ids().1
                            && m.mode() & 0o022 == 0 => {}
                    _ => return Err("unsafe etc/default".into()),
                }
            }
            if let Some(bytes) = read(root, file, 0o644)? {
                config.parse(&bytes);
            }
        }
        Ok(config)
    }
    pub(super) fn parse(&mut self, bytes: &[u8]) {
        for line in bytes.split(|b| *b == b'\n') {
            let line = line.split(|b| *b == b'#').next().unwrap().trim_ascii();
            if let Some(i) = line
                .iter()
                .position(|b| b.is_ascii_whitespace() || *b == b'=')
            {
                self.0
                    .insert(line[..i].to_vec(), line[i + 1..].trim_ascii().to_vec());
            }
        }
    }
    pub(super) fn value<'a>(&'a self, key: &str, fallback: &'a [u8]) -> &'a [u8] {
        self.0
            .get(key.as_bytes())
            .map(Vec::as_slice)
            .unwrap_or(fallback)
    }
    pub(super) fn number(&self, key: &str, default: u32) -> Result<u32> {
        self.0
            .get(key.as_bytes())
            .map(|v| number(v))
            .unwrap_or(Ok(default))
    }
    pub(super) fn id(
        &self,
        rows: &Table,
        kind: &str,
        system: bool,
        explicit: Option<u32>,
    ) -> Result<u32> {
        let used: BTreeSet<_> = rows.iter().map(|r| number(&r[2])).collect::<Result<_>>()?;
        if let Some(id) = explicit {
            if id == 0 || used.contains(&id) {
                return Err("ID reserved or already in use".into());
            }
            return Ok(id);
        }
        let min = self.number(&format!("{kind}_MIN"), 1000)?;
        let result = if system {
            let first = self.number(&format!("SYS_{kind}_MIN"), 101)?.max(1);
            let last = self.number(&format!("SYS_{kind}_MAX"), min.saturating_sub(1))?;
            (first..=last).rev().find(|n| !used.contains(n))
        } else {
            let max = self.number(&format!("{kind}_MAX"), 60000)?;
            let next = used
                .range(..=max)
                .next_back()
                .map_or(1, |id| id.saturating_add(1))
                .max(min);
            (next <= max && next != u32::MAX).then_some(next)
        };
        result.ok_or_else(|| "ID range exhausted".into())
    }
}
pub(super) fn insert_group(db: &mut Db, group: &[u8], gid: u32) -> Result<()> {
    if gid == 0
        || db
            .groups
            .iter()
            .any(|r| r[0] == group || parse::id(&r[2]) == Some(gid))
    {
        return Err("group or ID in use".into());
    }
    add_group(db, group, gid);
    Ok(())
}
fn add_group(db: &mut Db, group: &[u8], gid: u32) {
    db.groups.push(vec![
        group.to_vec(),
        b"x".to_vec(),
        gid.to_string().into_bytes(),
        vec![],
    ]);
    if let Some(rows) = &mut db.secrets {
        rows.push(vec![group.to_vec(), b"!".to_vec(), vec![], vec![]]);
    }
}
pub(super) fn remove_group(db: &mut Db, i: usize) {
    let row = db.groups.remove(i);
    if let Some(rows) = &mut db.secrets {
        rows.retain(|r| r[0] != row[0]);
    }
}
pub fn group(db: &mut Db, tool: &str, a: &Args, root: &Path, old: &[u8]) -> Result<()> {
    let id = a.get("gid").map(number).transpose()?;
    if tool == "groupadd" {
        if index(&db.groups, old).is_some() {
            return if a.has("force") {
                Ok(())
            } else {
                Err(present("group", old))
            };
        }
        let id = id
            .filter(|v| !a.has("force") || !db.groups.iter().any(|g| parse::id(&g[2]) == Some(*v)));
        let gid = Defaults::load(root)?.id(&db.groups, "GID", a.has("system"), id)?;
        add_group(db, old, gid);
        return Ok(());
    }
    let i = group_row(&db.groups, old)?;
    let gid = db.groups[i][2].clone();
    if number(&gid)? == 0 {
        return Err("protected group".into());
    }
    if tool == "groupdel" {
        if let Some(user) = db.users.iter().find(|r| r[3] == gid) {
            return Err(format!(
                "cannot remove the primary group of user '{}'",
                shown(&user[0])
            ));
        }
        remove_group(db, i);
        return Ok(());
    }
    if id.is_none() && !a.has("new-name") {
        return Err("supply a name or ID".into());
    }
    if let Some(new) = a.get("new-name").filter(|v| *v != old) {
        name(new)?;
        if index(&db.groups, new).is_some() {
            return Err("group already exists".into());
        }
        db.groups[i][0] = new.to_vec();
        if let Some(rows) = &mut db.secrets {
            let j = lookup(rows, old)?;
            rows[j][0] = new.to_vec();
            rows[j..].rotate_left(1);
        }
    }
    if let Some(id) = id {
        if id == 0
            || db
                .groups
                .iter()
                .enumerate()
                .any(|(j, r)| j != i && parse::id(&r[2]) == Some(id))
        {
            return Err("group ID in use".into());
        }
        let new = id.to_string().into_bytes();
        for u in &mut db.users {
            if u[3] == gid {
                u[3] = new.clone()
            }
        }
        db.groups[i][2] = new;
    }
    // Renaming removes the old key and appends its replacement.
    // An ID-only update keeps the record in place.
    if db.groups[i][0] != old {
        db.groups[i..].rotate_left(1);
    }
    Ok(())
}
fn group_index(db: &Db, value: &[u8]) -> Result<usize> {
    db.groups
        .iter()
        .position(|g| g[0] == value || g[2] == value)
        .ok_or_else(|| "unknown group".into())
}
fn update_list(list: &mut Vec<u8>, old: &[u8], new: Option<&[u8]>, include: Option<bool>) {
    let mut items = Vec::new();
    for item in members(list) {
        if item == old {
            if include != Some(false) {
                if let Some(n) = new {
                    items.push(n)
                }
            }
        } else {
            items.push(item)
        }
    }
    if let Some(n) = new {
        if include == Some(true) && !items.contains(&n) {
            items.push(n)
        }
    }
    *list = items.join(&b',');
}
fn membership(db: &mut Db, a: &Args, old: &[u8], new: Option<&[u8]>) -> Result<()> {
    if a.has("append") && !a.has("groups") {
        return Err("append requires groups".into());
    }
    let mut selected = BTreeSet::new();
    if let Some(groups) = a.get("groups") {
        if !groups.is_empty() {
            for g in groups.split(|b| *b == b',') {
                selected.insert(group_index(db, g)?);
            }
        }
    }
    for (i, g) in db.groups.iter_mut().enumerate() {
        let include = if selected.contains(&i) {
            Some(true)
        } else if a.has("groups") && !a.has("append") {
            Some(false)
        } else {
            None
        };
        update_list(&mut g[3], old, new, include);
        if let Some(s) = &mut db.secrets {
            let j = lookup(s, &g[0])?;
            update_list(&mut s[j][2], old, new, None);
            s[j][3] = g[3].clone();
        }
    }
    Ok(())
}
fn add(db: &mut Db, a: &Args, root: &Path, user: &[u8]) -> Result<()> {
    if index(&db.users, user).is_some() {
        return Err(present("user", user));
    }
    db.reserve_login(user)?;
    if a.has("create-home") && a.has("no-create-home") || a.has("user-group") && a.has("gid") {
        return Err("incompatible options".into());
    }
    let c = Defaults::load(root)?;
    let system = a.has("system");
    let uid = c.id(
        &db.users,
        "UID",
        system,
        a.get("uid").map(number).transpose()?,
    )?;
    let gid = if let Some(value) = a.get("gid") {
        number(&db.groups[group_index(db, value)?][2])?
    } else if !a.has("user-group") && c.value("USERGROUPS_ENAB", b"yes") == b"no" {
        number(&db.groups[group_index(db, c.value("GROUP", b"100"))?][2])?
    } else {
        if index(&db.groups, user).is_some() {
            return Err("group exists".into());
        }
        let gid = if !system
            && !db.groups.iter().any(|g| parse::id(&g[2]) == Some(uid))
            && uid >= c.number("GID_MIN", 1000)?
            && uid <= c.number("GID_MAX", 60000)?
        {
            uid
        } else {
            c.id(&db.groups, "GID", system, None)?
        };
        add_group(db, user, gid);
        gid
    };
    let default = [c.value("HOME", b"/home"), b"/", user].concat();
    let home = a.get("home-dir").unwrap_or(&default);
    let shell = a
        .get("shell")
        .unwrap_or_else(|| c.value("SHELL", b"/bin/bsh"));
    db.users.push(vec![
        user.to_vec(),
        b"x".to_vec(),
        uid.to_string().into_bytes(),
        gid.to_string().into_bytes(),
        a.get("comment").unwrap_or_default().to_vec(),
        home.to_vec(),
        shell.to_vec(),
    ]);
    // login.defs(5) takes -1, no limit, for an aging key it does not set,
    // and the shadow field is then empty.
    let age = |key| {
        if system {
            vec![]
        } else {
            c.value(key, b"").to_vec()
        }
    };
    db.passwords.push(vec![
        user.to_vec(),
        b"!".to_vec(),
        change_day().to_string().into_bytes(),
        age("PASS_MIN_DAYS"),
        age("PASS_MAX_DAYS"),
        age("PASS_WARN_AGE"),
        vec![],
        age::date(
            a.get("expiredate")
                .unwrap_or_else(|| c.value("EXPIRE", b"")),
        )?,
        vec![],
    ]);
    membership(db, a, user, Some(user))?;
    if a.has("create-home")
        || (!a.has("no-create-home") && !system && c.value("CREATE_HOME", b"no") == b"yes")
    {
        db.preflight()?;
        match fs::symlink_metadata(ac::home_path(root, path(home))?) {
            Ok(m) if m.is_dir() => warning(
                "useradd",
                &[b"home already exists, skipping skeleton: ", home],
            ),
            Ok(_) => return Err("unsafe home".into()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                ac::create_home(root, path(home), uid, gid)?
            }
            Err(e) => return Err(ioerr(e)),
        }
    }
    Ok(())
}

fn warning(tool: &str, pieces: &[&[u8]]) {
    let mut err = std::io::stderr().lock();
    let _ = write!(err, "{tool}: ");
    for part in pieces {
        let _ = err.write_all(part);
    }
    let _ = writeln!(err);
}
pub(super) fn remove_files(
    tool: &str,
    root: &Path,
    user: &[u8],
    home: &[u8],
    uid: u32,
) -> Result<()> {
    let base = root.as_os_str().as_bytes();
    let mail = [b"/var/mail/".as_slice(), user].concat();
    let spool = root.join(path(&mail[1..]));
    if spool.try_exists().map_err(ioerr)? {
        let checked = ac::home_path(root, path(&mail))?;
        let m = fs::symlink_metadata(&checked).map_err(ioerr)?;
        if !m.is_file() || m.uid() != uid || m.nlink() != 1 {
            return Err("unsafe mail spool".into());
        }
        fs::remove_file(checked).map_err(ioerr)?;
    } else {
        warning(
            tool,
            &[user, b" mail spool (", base, b"/", &mail, b") not found"],
        )
    }
    if root.join(path(&home[1..])).try_exists().map_err(ioerr)? {
        ac::remove_home(root, path(home), uid)?;
    } else {
        warning(
            tool,
            &[user, b" home directory (", base, b"/", home, b") not found"],
        )
    }
    Ok(())
}
pub fn user(db: &mut Db, tool: &str, a: &Args, root: &Path, user: &[u8], live: bool) -> Result<()> {
    if tool == "useradd" {
        return add(db, a, root, user);
    }
    let i = user_row(&db.users, user)?;
    let j = lookup(&db.passwords, user)?;
    let uid = number(&db.users[i][2])?;
    let home = db.users[i][5].clone();
    let deleting = tool == "userdel";
    if deleting && uid == 0 {
        return Err("protected system account".into());
    }
    if live
        && (deleting || a.has("login") || a.has("home"))
        && !a.has("force")
        && ac::user_has_process(root, uid)?
    {
        return Err("user has running processes".into());
    }
    if deleting {
        let row = db.users.remove(i);
        db.passwords.remove(j);
        membership(db, a, user, None)?;
        if let Some(k) = index(&db.groups, user) {
            // The user group stays while it has members, as the reference says.
            if db.groups[k][2] == row[3] && !db.groups[k][3].is_empty() {
                warning(
                    tool,
                    &[
                        b"group ",
                        user,
                        b" not removed because it has other members.",
                    ],
                )
            }
            if db.groups[k][2] == row[3]
                && db.groups[k][3].is_empty()
                && !db.users.iter().any(|u| u[3] == row[3])
                && Defaults::load(root)?.value("USERGROUPS_ENAB", b"yes") == b"yes"
            {
                remove_group(db, k)
            }
        }
        if a.has("remove") {
            if db.users.iter().any(|u| u[5] == home) {
                return Err("shared home".into());
            }
            remove_files(tool, root, user, &home, uid)?;
        }
        return Ok(());
    }
    if (a.has("lock") && a.has("unlock")) || (a.has("move-home") && !a.has("home")) {
        return Err("incompatible options".into());
    }
    let new = name(a.get("login").unwrap_or(user))?;
    if new != user && index(&db.users, new).is_some() {
        return Err("login already in use".into());
    }
    if new != user {
        db.reserve_login(new)?;
    }
    membership(db, a, user, Some(new))?;
    db.users[i][0] = new.to_vec();
    db.passwords[j][0] = new.to_vec();
    if let Some(v) = a.get("gid") {
        db.users[i][3] = db.groups[group_index(db, v)?][2].clone()
    }
    if let Some(v) = a.get("comment") {
        db.users[i][4] = v.to_vec()
    }
    if let Some(v) = a.get("shell") {
        if !root
            .join(path(v).strip_prefix("/").map_err(|_| "invalid shell")?)
            .is_file()
        {
            warning(
                "usermod",
                &[b"Warning: missing or non-executable shell '", v, b"'"],
            )
        }
        db.users[i][6] = v.to_vec()
    }
    if let Some(v) = a.get("expiredate") {
        db.passwords[j][7] = age::date(v)?
    }
    let hash = &mut db.passwords[j][1];
    if a.has("lock") && !hash.starts_with(b"!") {
        hash.insert(0, b'!')
    }
    if a.has("unlock") && hash.starts_with(b"!") {
        if hash.len() == 1 {
            return Err("would leave an empty password".into());
        }
        hash.remove(0);
    }
    if let Some(v) = a.get("home") {
        db.users[i][5] = v.to_vec();
        if a.has("move-home") && v != home {
            db.preflight()?;
            let old = ac::home_path(root, path(&home))?;
            let dest = ac::home_path(root, path(v))?;
            if dest.try_exists().map_err(ioerr)? || fs::symlink_metadata(&dest).is_ok() {
                return Err("destination exists".into());
            }
            match fs::symlink_metadata(&old) {
                Ok(m) if m.is_dir() && m.uid() == uid && uid != 0 => {
                    fs::rename(old, dest).map_err(ioerr)?
                }
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => warning(
                    "usermod",
                    &[
                        b"The previous home directory (",
                        root.as_os_str().as_bytes(),
                        b"/",
                        &home,
                        b") does not exist or is inaccessible. Move cannot be completed.",
                    ],
                ),
                _ => return Err("unsafe home".into()),
            }
        }
    }
    if new != user {
        db.users[i..].rotate_left(1);
        db.passwords[j..].rotate_left(1);
    }
    Ok(())
}
