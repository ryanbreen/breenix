use super::*;
use std::{io::Read, os::fd::AsFd};

pub(super) fn prompt(message: &str) -> Result<Secret> {
    let tty = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/tty")
        .map_err(ioerr)?;
    session::read_password(tty.as_fd(), message)
}

pub(super) fn verify(stored: &[u8], input: &Secret) -> Result<()> {
    let reject = "authentication failed";
    let setting = std::str::from_utf8(stored)
        .ok()
        .and_then(|s| s.rsplit_once('$'))
        .ok_or(reject)?
        .0;
    let computed = bu_crypt::crypt(&input.0, setting).map_err(|_| reject)?;
    if computed.len() != stored.len()
        || computed
            .bytes()
            .zip(stored)
            .fold(0, |d, (a, b)| d | (a ^ b))
            != 0
    {
        return Err(reject.into());
    }
    Ok(())
}
pub(super) fn hash(pw: &[u8], rounds: u32) -> Result<Vec<u8>> {
    if !(8..=1024).contains(&pw.len()) {
        return Err("password must contain 8 to 1024 bytes".into());
    }
    Ok(bu_crypt::crypt(pw, &format!("$6$rounds={rounds}${}", bu_crypt::salt()?))?.into_bytes())
}
pub(super) fn new_password() -> Result<Vec<u8>> {
    let first = prompt("New password: ")?;
    confirmed(&first, &prompt("Retype new password: ")?)
}
pub(super) fn confirmed(first: &Secret, second: &Secret) -> Result<Vec<u8>> {
    if first.0 != second.0 {
        return Err("the passwords do not match".into());
    }
    hash(&first.0, bu_crypt::DEFAULT_ROUNDS)
}
fn report(row: &Row) -> Result<()> {
    let state = match row[1].first() {
        None => "NP",
        Some(b'!' | b'*') => "L",
        _ => "P",
    };
    let date = if row[2].is_empty() {
        "-1".into()
    } else {
        bu_time::Zone::utc()
            .format(
                bu_time::Timestamp::new(i64::from(number(&row[2])?) * 86400, 0)
                    .map_err(|_| "invalid date")?,
                "%F",
            )
            .map_err(|_| "invalid date")?
    };
    let age = |n: usize| parse::id(&row[n]).map(i64::from).unwrap_or(-1);
    println!(
        "{} {state} {date} {} {} {} {}",
        std::str::from_utf8(&row[0]).map_err(|_| "invalid login")?,
        age(3),
        age(4),
        age(5),
        age(6)
    );
    Ok(())
}
fn updates(a: &Args) -> bool {
    [
        "delete", "lock", "unlock", "expire", "mindays", "maxdays", "inactive", "warndays",
    ]
    .iter()
    .any(|k| a.has(k))
}
pub(super) fn all(db: &Db, a: &Args, uid: u32) -> Result<()> {
    if uid != 0 || !a.has("status") || updates(a) || !a.0.operands.is_empty() {
        return Err("incompatible options".into());
    }
    for user in &db.users {
        report(&db.passwords[lookup(&db.passwords, &user[0])?])?;
    }
    Ok(())
}

pub(super) fn change(db: &mut Db, a: &Args, uid: u32, user: &[u8]) -> Result<()> {
    let n = user_row(&db.passwords, user)?;
    let row = &mut db.passwords[n];
    if a.has("status") {
        if updates(a) {
            return Err("incompatible options".into());
        }
        return report(row);
    }
    if !updates(a) {
        if uid != 0 {
            verify(&row[1], &prompt("Current password: ")?)?;
            let today = ac::today();
            if parse::id(&row[7]).is_some_and(|day| day < today)
                || parse::id(&row[2])
                    .zip(parse::id(&row[3]))
                    .is_some_and(|(last, min)| last != 0 && today < last.saturating_add(min))
            {
                return Err("password change not permitted".into());
            }
        }
        row[1] = new_password()?;
        row[2] = change_day().to_string().into_bytes();
        return Ok(());
    }
    if uid != 0 {
        return Err("root required".into());
    }
    if ["lock", "unlock", "delete"]
        .iter()
        .filter(|k| a.has(k))
        .count()
        > 1
    {
        return Err("incompatible options".into());
    }
    if a.has("lock") && !row[1].starts_with(b"!") {
        row[1].insert(0, b'!')
    }
    if a.has("unlock") && row[1].starts_with(b"!") {
        if row[1].len() == 1 {
            return Err("unlock would leave a passwordless account".into());
        }
        row[1].remove(0);
    }
    // The reference records the change day for -l and -u, even when the
    // password was already locked.
    if a.has("lock") || a.has("unlock") {
        row[2] = change_day().to_string().into_bytes()
    }
    if a.has("delete") {
        row[1].clear();
        row[2] = change_day().to_string().into_bytes()
    }
    if a.has("expire") {
        row[2] = b"0".to_vec()
    }
    for (i, key) in [
        (3, "mindays"),
        (4, "maxdays"),
        (5, "warndays"),
        (6, "inactive"),
    ] {
        if let Some(v) = a.get(key) {
            row[i] = if v == b"-1" {
                vec![]
            } else {
                number(v)?.to_string().into_bytes()
            }
        }
    }
    Ok(())
}

pub(super) fn batch(db: &mut Db, a: &Args) -> Result<()> {
    batch_from(db, a, io::stdin().lock())
}
pub(super) fn batch_from(db: &mut Db, a: &Args, mut stdin: impl Read) -> Result<()> {
    if !a.0.operands.is_empty()
        || a.has("encrypted") && (a.has("crypt-method") || a.has("sha-rounds"))
    {
        return Err("incompatible options".into());
    }
    let method = a.get("crypt-method").unwrap_or(b"SHA512");
    if !matches!(method, b"SHA512" | b"SHA256") {
        return Err("unsupported password method".into());
    }
    let rounds = a
        .get("sha-rounds")
        .map(number)
        .transpose()?
        .unwrap_or(bu_crypt::DEFAULT_ROUNDS);
    const LIMIT: usize = 1 << 20;
    let mut input = Secret(vec![0; LIMIT + 1]);
    let mut used = 0;
    loop {
        let n = stdin.read(&mut input.0[used..]).map_err(ioerr)?;
        if n == 0 {
            break;
        }
        used += n;
        if used > LIMIT {
            return Err("batch exceeds 1 MiB".into());
        }
    }
    // Check the whole input for malformed records even when the requested
    // method is unusable. Never stage a hash that session login will discard.
    let mut unsupported = method == b"SHA256";
    for (line_no, line) in (1..).zip(input.0[..used].split_inclusive(|b| *b == b'\n')) {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let i = line.iter().position(|b| *b == b':').ok_or_else(|| {
            format!(
                "line {line_no}: missing new password\nchpasswd: error detected, changes ignored"
            )
        })?;
        let user = name(&line[..i])?;
        lookup(&db.users, user)?;
        let n = lookup(&db.passwords, user)?;
        let value = &line[i + 1..];
        if a.has("encrypted")
            && value
                .strip_prefix(b"!")
                .unwrap_or(value)
                .starts_with(b"$5$")
        {
            unsupported = true;
        }
        if unsupported {
            continue;
        }
        db.passwords[n][1] = if a.has("encrypted") {
            if value.is_empty() || value.contains(&b':') {
                return Err("invalid password field".into());
            }
            value.to_vec()
        } else {
            hash(value, rounds)?
        };
        db.passwords[n][2] = change_day().to_string().into_bytes();
    }
    if unsupported {
        return Err("SHA256 is unsupported by login, use SHA512".into());
    }
    Ok(())
}
