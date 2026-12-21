use super::*;
use bu_time::{Timestamp, Zone};

fn instant(day: u32) -> Result<Timestamp> {
    Timestamp::new(i64::from(day) * 86400, 0).map_err(|_| "date out of range".into())
}
fn format_day(day: u32, iso: bool) -> Result<String> {
    Zone::utc()
        .format(instant(day)?, if iso { "%F" } else { "%b %d, %Y" })
        .map_err(|_| "invalid date".into())
}
pub fn date(value: &[u8]) -> Result<Vec<u8>> {
    if value == b"-1" || value.is_empty() {
        return Ok(Vec::new());
    }
    if value.iter().all(u8::is_ascii_digit) {
        return Ok(number(value)?.to_string().into_bytes());
    }
    let text = std::str::from_utf8(value).map_err(|_| "invalid date")?;
    if text.len() != 10 {
        return Err("expected YYYY-MM-DD".into());
    }
    let t = Zone::utc()
        .parse(text, instant(0)?)
        .map_err(|_| "invalid calendar date")?;
    let days = u32::try_from(t.seconds().div_euclid(86400)).map_err(|_| "date before epoch")?;
    if format_day(days, true)? != text {
        return Err("invalid calendar date".into());
    }
    Ok(days.to_string().into_bytes())
}
fn list(row: &Row, iso: bool) -> Result<()> {
    let field = |i: usize| parse::id(&row[i]);
    let show = |d: Option<u32>| {
        d.map(|n| format_day(n, iso))
            .unwrap_or_else(|| Ok("never".to_owned()))
    };
    let interval = |i| field(i).map(i64::from).unwrap_or(-1);
    let last = field(2);
    let expiry = last
        .zip(field(4))
        .filter(|(_, max)| *max < 99999)
        .and_then(|(a, b)| a.checked_add(b));
    let inactive = expiry.zip(field(6)).and_then(|(a, b)| a.checked_add(b));
    let display = |d| {
        if last == Some(0) {
            Ok("password must be changed".to_owned())
        } else {
            show(d)
        }
    };
    println!("Last password change\t\t\t\t\t: {}", display(last)?);
    println!("Password expires\t\t\t\t\t: {}", display(expiry)?);
    println!("Password inactive\t\t\t\t\t: {}", display(inactive)?);
    println!("Account expires\t\t\t\t\t\t: {}", show(field(7))?);
    println!(
        "Minimum number of days between password change\t\t: {}",
        interval(3)
    );
    println!(
        "Maximum number of days between password change\t\t: {}",
        interval(4)
    );
    println!(
        "Number of days of warning before password expires\t: {}",
        interval(5)
    );
    Ok(())
}
pub fn change(db: &mut Db, args: &Args, user: &[u8]) -> Result<()> {
    if index(&db.users, user).is_none() {
        // The reference names the file it searched: with -P db, db//etc/passwd.
        let file = match args.get("prefix") {
            Some(prefix) => format!("{}//etc/passwd", shown(prefix)),
            None => "/etc/passwd".to_owned(),
        };
        return Err(format!("user '{}' does not exist in {file}", shown(user)));
    }
    let i = lookup(&db.passwords, user)?;
    let row = &mut db.passwords[i];
    let mut changed = false;
    for (key, n) in [
        ("lastday", 2),
        ("mindays", 3),
        ("maxdays", 4),
        ("warndays", 5),
        ("inactive", 6),
        ("expiredate", 7),
    ] {
        if let Some(v) = args.get(key) {
            if args.has("list") {
                return Err("cannot combine list and update".into());
            }
            row[n] = if n == 2 || n == 7 {
                date(v)?
            } else if v == b"-1" {
                Vec::new()
            } else {
                number(v)?.to_string().into_bytes()
            };
            changed = true;
        }
    }
    if args.has("list") {
        list(row, args.has("iso8601"))
    } else if changed {
        Ok(())
    } else {
        Err("specify an aging field or --list".into())
    }
}
