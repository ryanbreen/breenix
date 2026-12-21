use super::*;
use edit::Defaults;
use std::io::Read;
use std::os::unix::fs::DirBuilderExt;

fn input(a: &Args) -> Result<Secret> {
    let mut source: Box<dyn Read> = match a.0.operands.as_slice() {
        [] => Box::new(io::stdin()),
        [file] if file.as_bytes() == b"-" => Box::new(io::stdin()),
        [file] => Box::new(fs::File::open(file).map_err(ioerr)?),
        _ => return Err("expected at most one input file".into()),
    };
    const LIMIT: usize = 1 << 20;
    let mut data = Secret(vec![0; LIMIT + 1]);
    let mut used = 0;
    while used <= LIMIT {
        let n = source.read(&mut data.0[used..]).map_err(ioerr)?;
        if n == 0 {
            data.0.truncate(used);
            return Ok(data);
        }
        used += n;
    }
    Err("batch exceeds 1 MiB".into())
}

pub(super) fn groups(db: &mut Db, a: &Args) -> Result<()> {
    if a.has("encrypted") && (a.has("crypt-method") || a.has("sha-rounds") || a.has("md5")) {
        return Err("incompatible options".into());
    }
    if a.has("md5") || a.get("crypt-method").is_some_and(|v| v != b"SHA512") {
        return Err("unsupported password method".into());
    }
    let rounds = a
        .get("sha-rounds")
        .map(number)
        .transpose()?
        .unwrap_or(bu_crypt::DEFAULT_ROUNDS);
    let data = input(a)?;
    for (i, line) in data.0.split_inclusive(|b| *b == b'\n').enumerate() {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let split = line.iter().position(|b| *b == b':').ok_or_else(|| {
            format!(
                "line {}: missing new password\nchgpasswd: error detected, changes ignored",
                i + 1
            )
        })?;
        let group = name(&line[..split])?;
        group_row(&db.groups, group)?;
        let table = groups::protected(db);
        let row = lookup(table, group)?;
        let value = &line[split + 1..];
        table[row][1] = if a.has("encrypted") {
            if value.is_empty() || value.contains(&b':') || value.iter().any(u8::is_ascii_control) {
                return Err("invalid password field".into());
            }
            value.to_vec()
        } else {
            passwords::hash(value, rounds)?
        };
    }
    Ok(())
}

pub(super) fn membership(db: &mut Db, a: &Args, group: &[u8]) -> Result<()> {
    if ["add", "delete", "purge", "list"]
        .iter()
        .filter(|k| a.has(k))
        .count()
        != 1
    {
        return Err("choose one group operation".into());
    }
    let i = group_row(&db.groups, group)?;
    if a.has("list") {
        let mut out = members(&db.groups[i][3]).collect::<Vec<_>>().join(&b' ');
        if !out.is_empty() {
            out.push(b' ');
        }
        out.push(b'\n');
        return io::stdout().write_all(&out).map_err(ioerr);
    }
    if let Some(login) = a.get("add") {
        user_row(&db.users, name(login)?)?;
    }
    let mut list = members(&db.groups[i][3]).collect::<Vec<_>>();
    if let Some(user) = a.get("add") {
        if list.contains(&user) {
            return Err("already a member".into());
        }
        list.push(user)
    } else if let Some(user) = a.get("delete") {
        let admin = db.secrets.as_ref().is_some_and(|rows| {
            rows.iter()
                .any(|r| r[0] == group && members(&r[2]).any(|m| m == user))
        });
        if !list.contains(&user) && !admin {
            return Err("not a member".into());
        }
        list.retain(|m| *m != user);
    } else {
        list.clear()
    }
    db.groups[i][3] = list.join(&b',');
    if let Some(table) = &mut db.secrets {
        let j = index(table, group).unwrap_or_else(|| {
            table.push(vec![group.to_vec(), b"!".to_vec(), vec![], vec![]]);
            table.len() - 1
        });
        table[j][3] = db.groups[i][3].clone();
        if let Some(user) = a.get("delete") {
            table[j][2] = members(&table[j][2])
                .filter(|m| *m != user)
                .collect::<Vec<_>>()
                .join(&b',');
        }
    }
    db.validate_edit()
}

pub(super) fn expiry(db: &mut Db, a: &Args, uid: u32, login: &[u8]) -> Result<()> {
    if a.has("check") == a.has("force") {
        return Err("choose check or force".into());
    }
    let line = db.passwords[lookup(&db.passwords, login)?].join(&b':');
    let row = parse::Shadow::record(&line).ok_or("invalid shadow entry")?;
    let today = ac::today();
    if row.expired(today) {
        return Err("account expired".into());
    }
    match row.password_age(today) {
        parse::PasswordAge::Inactive => Err("password inactive".into()),
        parse::PasswordAge::ChangeRequired if a.has("force") => {
            passwords::change(db, a, uid, login)
        }
        parse::PasswordAge::ChangeRequired => Err(String::new()),
        parse::PasswordAge::Current => {
            if let (Some(last), Some(max), Some(warn)) =
                (row.last_change, row.maximum, parse::id(row.fields[5]))
            {
                let left = last.saturating_add(max).saturating_sub(today);
                if left <= warn {
                    println!("Your password will expire in {left} days.");
                }
            }
            Ok(())
        }
    }
}

pub(super) fn aging(c: &Defaults, system: bool, user: &[u8], hash: &[u8]) -> Row {
    let age = |key| match c.value(key, b"") {
        b"-1" => vec![],
        _ if system => vec![],
        v => v.to_vec(),
    };
    vec![
        user.to_vec(),
        hash.to_vec(),
        change_day().to_string().into_bytes(),
        age("PASS_MIN_DAYS"),
        age("PASS_MAX_DAYS"),
        age("PASS_WARN_AGE"),
        vec![],
        vec![],
        vec![],
    ]
}

fn primary(db: &mut Db, c: &Defaults, system: bool, user: &[u8], value: &[u8]) -> Result<Vec<u8>> {
    let id = parse::id(value);
    if let Some(group) = db
        .groups
        .iter()
        .find(|g| g[0] == value || id == parse::id(&g[2]) || value.is_empty() && g[0] == user)
    {
        return Ok(group[2].clone());
    }
    let group = if id.is_some() || value.is_empty() {
        user
    } else {
        name(value)?
    };
    let gid = c.id(&db.groups, "GID", system, id)?;
    edit::insert_group(db, group, gid)?;
    Ok(gid.to_string().into_bytes())
}

pub(super) fn users(root: &Path, db: &mut Db, a: &Args) -> Result<Vec<usize>> {
    let c = Defaults::load(root)?;
    let data = input(a)?;
    let system = a.has("system");
    let mut homes = std::collections::BTreeSet::new();
    for (line_no, line) in (1..).zip(data.0.split_inclusive(|b| *b == b'\n')) {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let fields: Vec<_> = line.split(|b| *b == b':').take(8).collect();
        let &[user, password, uid, group, gecos, home, shell] = fields.as_slice() else {
            return Err(format!("line {line_no}: expected seven fields"));
        };
        name(user)?;
        let old = index(&db.users, user);
        let id = if uid.is_empty() {
            match old {
                Some(i) => number(&db.users[i][2])?,
                None => c.id(&db.users, "UID", system, None)?,
            }
        } else if let Some(id) = parse::id(uid) {
            id
        } else {
            number(&db.users[user_row(&db.users, uid)?][2])?
        };
        if (id == 0 && old.is_none_or(|i| db.users[i][2] != b"0"))
            || db
                .users
                .iter()
                .enumerate()
                .any(|(i, r)| Some(i) != old && parse::id(&r[2]) == Some(id))
        {
            return Err("ID reserved or already in use".into());
        }
        if old.is_none() {
            db.reserve_login(user)?;
        }
        let gid = primary(db, &c, system, user, group)?;
        let row = vec![
            user.to_vec(),
            b"x".to_vec(),
            id.to_string().into_bytes(),
            gid,
            gecos.to_vec(),
            home.to_vec(),
            shell.to_vec(),
        ];
        let i = if let Some(i) = old {
            db.users[i] = row;
            i
        } else {
            db.users.push(row);
            db.passwords.push(aging(&c, system, user, b"!"));
            db.users.len() - 1
        };
        homes.insert(i);
        if !password.is_empty() {
            let j = lookup(&db.passwords, user)?;
            db.passwords[j][1] = passwords::hash(password, bu_crypt::DEFAULT_ROUNDS)?;
            db.passwords[j][2] = change_day().to_string().into_bytes();
        }
    }
    Ok(homes.into_iter().collect())
}

// newusers(8) diagnoses a failed mkdir without undoing valid account rows.
pub(super) fn home(root: &Path, row: &Row) {
    if row[5] == b"/" {
        return;
    }
    let create = || -> Result<()> {
        let dest = ac::home_path(root, path(&row[5]))?;
        match fs::symlink_metadata(&dest) {
            Ok(m) if m.is_dir() => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            _ => return Err("unsafe home".into()),
        }
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&dest)
            .map_err(ioerr)?;
        if bu_sys::user_ids().1 == 0 {
            std::os::unix::fs::chown(&dest, Some(number(&row[2])?), Some(number(&row[3])?))
                .map_err(ioerr)?;
        }
        Ok(())
    };
    if let Err(e) = create() {
        eprintln!("newusers: cannot create {}: {e}", shown(&row[5]));
    }
}
