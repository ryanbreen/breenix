//! logoutd(8). A foreground service, or one non-signaling pass under -R.
use super::*;
use bu_utmp as ut;
use std::os::unix::fs::MetadataExt;

fn matches(list: &[u8], word: &[u8]) -> bool {
    members(list).any(|item| {
        item == word
            || item
                .strip_suffix(b"*")
                .is_some_and(|prefix| word.starts_with(prefix))
    })
}
fn hour(bytes: &[u8]) -> Result<u32> {
    let n = number(bytes)?;
    if bytes.len() != 4 || n > 2400 || n % 100 >= 60 {
        return Err("invalid porttime hour".into());
    }
    Ok(n)
}
fn window(value: &[u8], day: u32, time: u32) -> Result<bool> {
    let at = value
        .iter()
        .position(u8::is_ascii_digit)
        .ok_or("missing time")?;
    let (mut days, range) = value.split_at(at);
    let mut selected = days.is_empty();
    while !days.is_empty() {
        let (code, rest) = days.split_at_checked(2).ok_or("invalid day")?;
        selected |= match code {
            b"Al" => true,
            b"Wk" => (1..=5).contains(&day),
            _ => {
                [b"Su", b"Mo", b"Tu", b"We", b"Th", b"Fr", b"Sa"]
                    .iter()
                    .position(|d| *d == code)
                    .ok_or("invalid day")?
                    == day as usize
            }
        };
        days = rest;
    }
    if range.get(4) != Some(&b'-') {
        return Err("missing time range".into());
    }
    let (from, to) = (hour(&range[..4])?, hour(&range[5..])?);
    Ok(selected
        && if from <= to {
            (from..=to).contains(&time)
        } else {
            time >= from || time <= to
        })
}
fn allowed(rules: &[u8], record: &ut::Record, day: u32, time: u32) -> Result<bool> {
    for line in rules.split(|b| *b == b'\n') {
        let line = line.split(|b| *b == b'#').next().unwrap().trim_ascii();
        if line.is_empty() {
            continue;
        }
        let mut fields = line.split(|b| *b == b':');
        let (Some(ports), Some(users), Some(times), None) =
            (fields.next(), fields.next(), fields.next(), fields.next())
        else {
            return Err("invalid porttime rule".into());
        };
        if matches(ports, &record.line) && matches(users, &record.user) {
            for interval in members(times) {
                if window(interval, day, time)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
    }
    Ok(true)
}
pub(super) fn run(root: &Path, offline: bool) -> Result<()> {
    let live = root.join("run/utmp");
    loop {
        let rules = read(root, "porttime", 0o644)?.ok_or("missing porttime")?;
        let m = fs::symlink_metadata(&live).map_err(ioerr)?;
        if !m.is_file() || !offline && (m.uid() != 0 || m.mode() & 0o022 != 0) {
            return Err("unsafe login records".into());
        }
        let clock = ut::date(&zone(root), ut::now(), "%w%H%M");
        let (day, time) = clock.as_bytes().split_first().ok_or("missing clock")?;
        let (day, time) = (number(&[*day])?, hour(time)?);
        for r in ut::read(&fs::read(&live).map_err(ioerr)?)
            .map_err(ioerr)?
            .into_iter()
            .filter(ut::Record::active)
        {
            if allowed(&rules, &r, day, time)? {
                continue;
            }
            if offline {
                io::stdout()
                    .write_all(&[r.user.as_slice(), b" ", &r.line, b"\n"].concat())
                    .map_err(ioerr)?;
            } else if r.pid > 1
                && r.session == i64::from(r.pid)
                && bu_sys::shell::session_of(r.pid).ok() == Some(r.pid)
            {
                bu_sys::process::kill(r.pid, bu_sys::Signal::HUP.number()).map_err(ioerr)?;
            }
        }
        if offline {
            return Ok(());
        }
        session::wait_ready(&mut [], Some(std::time::Duration::from_secs(60))).map_err(ioerr)?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn wave8_login_windows() {
        let record = ut::Record {
            line: b"pts/0".to_vec(),
            user: b"ann".to_vec(),
            ..Default::default()
        };
        let rules = b"pts/*:ann:Wk0900-1700,Sa2200-0200\n*:*:\n";
        assert!(allowed(rules, &record, 1, 1200).unwrap());
        assert!(!allowed(rules, &record, 0, 1200).unwrap());
        assert!(allowed(rules, &record, 6, 2300).unwrap());
    }
}
