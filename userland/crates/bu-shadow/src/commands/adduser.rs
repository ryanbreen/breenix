//! Debian adduser(8) policy on the shared useradd and groupadd edits.
use super::*;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

fn free(rows: &Table, id: u32) -> bool {
    !rows.iter().any(|r| parse::id(&r[2]) == Some(id))
}
fn allocate(rows: &Table, other: Option<&Table>, system: bool) -> Result<u32> {
    let range = if system { 100..=999 } else { 1000..=59999 };
    range
        .into_iter()
        .find(|id| free(rows, *id) && other.is_none_or(|table| free(table, *id)))
        .ok_or_else(|| "ID range exhausted".into())
}
fn option<'a>(key: &'static str, value: Option<&'a [u8]>) -> bu_opt::OptionValue<'a> {
    bu_opt::OptionValue {
        name: key,
        value: value.map(OsStr::from_bytes),
    }
}
pub(super) fn prepare(db: &mut Db, a: &Args, user: &[u8]) -> Result<()> {
    let system = a.has("system");
    if let [_, group] = a.0.operands.as_slice() {
        if a.0.options.iter().any(|o| o.name != "root") {
            return Err("incompatible options".into());
        }
        let add = Args(bu_opt::Parsed {
            options: vec![option("add", Some(user))],
            operands: vec![],
        });
        return groups::manage(db, &add, 0, name(group.as_bytes())?);
    }
    one(a)?;
    if a.has("gid") && a.has("ingroup") || a.has("group") && a.has("ingroup") {
        return Err("incompatible options".into());
    }
    if a.has("group") && !system {
        if a.0
            .options
            .iter()
            .any(|o| !matches!(o.name, "root" | "gid" | "group"))
        {
            return Err("incompatible options".into());
        }
        let gid = a
            .get("gid")
            .map(number)
            .transpose()?
            .map_or_else(|| allocate(&db.groups, None, false), Ok)?;
        return edit::insert_group(db, user, gid);
    }
    if let Some(i) = index(&db.users, user) {
        if system
            && (100..1000).contains(&number(&db.users[i][2])?)
            && a.get("uid").is_none_or(|id| id == db.users[i][2])
        {
            return Ok(());
        }
        return Err(format!("fatal: The user `{}' already exists.", shown(user)));
    }
    db.reserve_login(user)?;
    let private = a.has("group") || !system && !a.has("ingroup") && !a.has("gid");
    let uid = a.get("uid").map(number).transpose()?.map_or_else(
        || allocate(&db.users, private.then_some(&db.groups), system),
        Ok,
    )?;
    let gid: &[u8] = if private {
        if !system || index(&db.groups, user).is_none() {
            edit::insert_group(db, user, uid)?;
        }
        user
    } else if let Some(group) = a.get("ingroup").or(a.get("gid")) {
        group
    } else if index(&db.groups, b"nogroup").is_none()
        && db
            .groups
            .iter()
            .any(|g| g[0] == b"nobody" && g[2] == b"65534")
    {
        b"nobody"
    } else {
        if index(&db.groups, b"nogroup").is_none() {
            edit::insert_group(db, b"nogroup", 65534)?
        }
        b"nogroup"
    };
    let default_home = [b"/home/".as_slice(), user].concat();
    let home = a.get("home").unwrap_or(if system {
        b"/nonexistent"
    } else {
        &default_home
    });
    let shell = a.get("shell").unwrap_or(if system {
        b"/usr/sbin/nologin"
    } else {
        b"/bin/bsh"
    });
    let id = uid.to_string();
    let mut options = vec![
        option("uid", Some(id.as_bytes())),
        option("gid", Some(gid)),
        option("home-dir", Some(home)),
        option("shell", Some(shell)),
        option("no-create-home", None),
    ];
    if system {
        options.push(option("system", None))
    } else if let Some(i) = index(&db.groups, b"users") {
        if gid != b"users" && gid != db.groups[i][2] {
            options.push(option("groups", Some(b"users")));
        }
    } else {
        eprintln!("warn: The group `users' does not exist.");
    }
    if let Some(v) = a.get("comment") {
        options.push(option("comment", Some(v)))
    }
    let args = Args(bu_opt::Parsed {
        options,
        operands: vec![],
    });
    edit::user(
        db,
        "useradd",
        &args,
        root_path("adduser", a)?.as_path(),
        user,
        false,
    )?;
    if !system && !a.has("disabled-password") {
        let n = lookup(&db.passwords, user)?;
        db.passwords[n][1] = passwords::new_password()?;
    }
    Ok(())
}
pub(super) fn create(root: &Path, db: &Db, a: &Args, user: &[u8]) -> Result<()> {
    if a.0.operands.len() != 1 || a.has("no-create-home") || a.has("group") && !a.has("system") {
        return Ok(());
    }
    db.preflight()?;
    let row = &db.users[lookup(&db.users, user)?];
    if row[5] == b"/nonexistent" {
        return Ok(());
    }
    let home = path(&row[5]);
    let dest = ac::home_path(root, home)?;
    match fs::symlink_metadata(&dest) {
        Ok(m) if m.is_dir() => return Ok(()),
        Ok(_) => return Err("unsafe home".into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(ioerr(e)),
    }
    let (uid, gid) = (number(&row[2])?, number(&row[3])?);
    if !a.has("system") && bu_sys::user_ids().1 == 0 {
        return ac::create_home(root, home, uid, gid);
    }
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&dest)
        .map_err(ioerr)?;
    // The command sets umask 077. Set the final service mode while the
    // newly created directory is still owned by its creator.
    if a.has("system") {
        fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).map_err(ioerr)?;
    }
    if bu_sys::user_ids().1 == 0 {
        std::os::unix::fs::chown(&dest, Some(uid), Some(gid)).map_err(ioerr)?;
    }
    Ok(())
}
