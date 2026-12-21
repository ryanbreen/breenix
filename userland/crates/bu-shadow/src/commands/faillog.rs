//! faillog(5), 64-bit little-endian layout. Seek over sparse UID ranges.
use super::*;
use std::{
    collections::BTreeMap,
    io::{Read, Seek, SeekFrom},
    os::{fd::AsFd, unix::fs::MetadataExt},
};

fn selection(value: Option<&[u8]>, users: &BTreeMap<u32, Vec<u8>>) -> Result<(u32, u32)> {
    let Some(s) = value else {
        return Ok((0, u32::MAX));
    };
    if let Some(id) = parse::id(s).or_else(|| users.iter().find(|(_, v)| **v == s).map(|(k, _)| *k))
    {
        return Ok((id, id));
    }
    let at = s.iter().position(|b| *b == b'-').ok_or("unknown user")?;
    let first = if at == 0 { 0 } else { number(&s[..at])? };
    let last = if at + 1 == s.len() {
        u32::MAX
    } else {
        number(&s[at + 1..])?
    };
    if first > last || s.len() == 1 {
        return Err("invalid range".into());
    }
    Ok((first, last))
}

pub(super) fn run(root: &Path, a: &Args) -> Result<()> {
    let bytes = read(root, "passwd", 0o644)?.ok_or("missing passwd")?;
    let users = decode(&bytes, "passwd")?
        .into_iter()
        .map(|r| Ok((number(&r[2])?, r[0].clone())))
        .collect::<Result<BTreeMap<_, _>>>()?;
    let (first, last) = selection(a.get("user"), &users)?;
    let max = a
        .get("maximum")
        .map(number)
        .transpose()?
        .map(i16::try_from)
        .transpose()
        .map_err(|_| "maximum out of range")?;
    let lock = a.get("lock-secs").map(number).transpose()?;
    let days = a.get("time").map(number).transpose()?;
    let write = max.is_some() || lock.is_some() || a.has("reset");
    let dir = root.join("var/log");
    trusted(&dir)?;
    let path = dir.join("faillog");
    let m = match fs::symlink_metadata(&path) {
        Err(e) if write && e.kind() == io::ErrorKind::NotFound => {
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .create_new(true)
                .write(true)
                .mode(0o600)
                .open(&path)
                .and_then(|f| f.metadata())
                .map_err(ioerr)?
        }
        result => result.map_err(ioerr)?,
    };
    if !m.is_file() || m.nlink() != 1 || m.uid() != bu_sys::user_ids().1 || m.mode() & 0o022 != 0 {
        return Err("unsafe failure log".into());
    }
    let mut file = fs::OpenOptions::new()
        .read(true)
        .write(write)
        .open(&path)
        .map_err(ioerr)?;
    let opened = file.metadata().map_err(ioerr)?;
    if (m.dev(), m.ino()) != (opened.dev(), opened.ino()) {
        return Err("failure log changed".into());
    }
    if write {
        bu_sys::accounts::lock_whole_file(file.as_fd(), true).map_err(ioerr)?;
    }
    let size = file.metadata().map_err(ioerr)?.len();
    if size % 32 != 0 {
        return Err("incomplete failure record".into());
    }
    let now = bu_utmp::now();
    let zone = zone(root);
    let mut header = true;
    let ids: Box<dyn Iterator<Item = u32>> = if a.has("all") && write {
        let end = if last == u32::MAX {
            (size / 32).min(u64::from(u32::MAX)) as u32
        } else {
            last + 1
        };
        Box::new(first..end)
    } else {
        Box::new(users.range(first..=last).map(|(id, _)| *id))
    };
    let mut out = io::stdout().lock();
    for id in ids {
        let offset = u64::from(id) * 32;
        let mut record = [0u8; 32];
        file.seek(SeekFrom::Start(offset)).map_err(ioerr)?;
        if offset < size {
            file.read_exact(&mut record).map_err(ioerr)?;
        }
        let seconds = i64::from_le_bytes(record[16..24].try_into().unwrap());
        if days.is_some_and(|n| seconds < now - i64::from(n) * 86400) {
            continue;
        }
        if write {
            if a.has("reset") {
                record[..2].fill(0)
            }
            if let Some(n) = max {
                record[2..4].copy_from_slice(&n.to_le_bytes())
            }
            if let Some(n) = lock {
                record[24..].copy_from_slice(&i64::from(n).to_le_bytes())
            }
            file.seek(SeekFrom::Start(offset)).map_err(ioerr)?;
            file.write_all(&record).map_err(ioerr)?;
            continue;
        }
        let failures = i16::from_le_bytes([record[0], record[1]]);
        if failures == 0 && !a.has("all") && !a.has("user") {
            continue;
        }
        if header {
            out.write_all(b"Login       Failures Maximum Latest                   On\n\n")
                .map_err(ioerr)?;
            header = false
        }
        let limit = i16::from_le_bytes([record[2], record[3]]);
        let time = bu_utmp::date(&zone, seconds, "%m/%d/%y %H:%M:%S %z");
        let mut row = Vec::new();
        bu_utmp::column(&mut row, &users[&id], 12);
        write!(row, "{failures:5}{limit:9}   {time}  ").map_err(ioerr)?;
        row.extend_from_slice(record[4..16].split(|b| *b == 0).next().unwrap());
        row.push(b'\n');
        out.write_all(&row).map_err(ioerr)?;
    }
    if write {
        file.sync_all().map_err(ioerr)?
    }
    Ok(())
}
