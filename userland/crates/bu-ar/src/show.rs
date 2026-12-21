//! ar(1) listing, printing, and extraction.
use super::{line, publish, shown, Member, Options, Result, Source};
use std::env;
use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::{self, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Component, Path};
use std::time::{Duration, UNIX_EPOCH};

// Gregorian calendar arithmetic from Breenix bu-time::civil. Unix days
// start 719162 days after 1 Jan 1. A 400-year cycle has 146097 days.
fn date(seconds: i64) -> String {
    let day = seconds.div_euclid(86400) + 719162;
    let mut year = 1 + 400 * day.div_euclid(146097);
    let mut left = day.rem_euclid(146097);
    let leap = |y: i64| y % 4 == 0 && (y % 100 != 0 || y % 400 == 0);
    loop {
        let length = 365 + i64::from(leap(year));
        if left < length {
            break;
        }
        year += 1;
        left -= length;
    }
    let mut month = 0;
    for length in [
        31,
        28 + i64::from(leap(year)),
        31,
        30,
        31,
        30,
        31,
        31,
        30,
        31,
        30,
        31,
    ] {
        if left < length {
            break;
        }
        month += 1;
        left -= length;
    }
    let name = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ][month];
    let minutes = seconds.rem_euclid(86400) / 60;
    format!(
        "{name} {:>2} {:02}:{:02} {year}",
        left + 1,
        minutes / 60,
        minutes % 60
    )
}

pub(super) fn header(m: &Member, out: &mut dyn Write) -> io::Result<()> {
    let mut mode = *b"rwxrwxrwx";
    for (i, c) in mode.iter_mut().enumerate() {
        if m.attrs.mode & (0o400 >> i) == 0 {
            *c = b'-';
        }
    }
    out.write_all(&mode)?;
    write!(
        out,
        " {}/{} {:>6} {} ",
        m.attrs.uid,
        m.attrs.gid,
        m.size,
        date(m.attrs.date)
    )
}

fn list(m: &Member, name: &[u8], verbose: bool, offsets: bool) -> Result<()> {
    let mut out = io::stdout().lock();
    if verbose {
        header(m, &mut out)?;
    }
    out.write_all(&shown(name))?;
    if offsets {
        write!(out, " {:#x}", m.offset)?;
    }
    writeln!(out)?;
    Ok(())
}

// The command is single threaded. Pin the current directory one component
// at a time, without following a member-supplied link. Check the identity
// after chdir, before using the directory, in case it changed during lookup.
// A leaf is replaced by rename, so a hard link cannot redirect writes.
fn enter(path: &Path, expected: &fs::Metadata) -> Result<()> {
    if !expected.is_dir() {
        return Err("unsafe member path".into());
    }
    env::set_current_dir(path)?;
    let here = fs::metadata(".")?;
    if (here.dev(), here.ino()) != (expected.dev(), expected.ino()) {
        return Err("unsafe member path".into());
    }
    Ok(())
}

fn extract(archive: &mut Option<File>, m: &Member, root: &Path, keep_time: bool) -> Result<()> {
    let path = Path::new(OsStr::from_bytes(&m.name));
    let leaf = path.file_name().ok_or("unsafe member path")?;
    let parent = path.parent().ok_or("unsafe member path")?;
    if parent
        .components()
        .any(|part| !matches!(part, Component::Normal(_) | Component::CurDir))
    {
        return Err("unsafe member path".into());
    }
    let cwd = env::current_dir()?;
    let result = (|| {
        enter(root, &fs::metadata(root)?)?;
        for dir in parent.components() {
            let part = Path::new(dir.as_os_str());
            enter(part, &fs::symlink_metadata(part)?)?;
        }
        publish(Path::new(leaf), Some(m.attrs.mode), None, |temp| {
            m.copy(archive, temp)?;
            if keep_time {
                let delta = Duration::from_secs(m.attrs.date.unsigned_abs());
                let stamp = if m.attrs.date < 0 {
                    UNIX_EPOCH.checked_sub(delta)
                } else {
                    UNIX_EPOCH.checked_add(delta)
                };
                temp.set_modified(stamp.ok_or("member date out of range")?)?;
            }
            Ok(())
        })
    })();
    env::set_current_dir(cwd)?;
    result
}

impl Options {
    pub(super) fn show(&self, archive: &mut Option<File>, members: &[Member]) -> Result<()> {
        let show = |archive: &mut Option<File>, m: &Member| -> Result<()> {
            let name = match &m.source {
                Source::File(path) => path.as_os_str().as_bytes(),
                _ => &m.name,
            };
            match self.op {
                b't' => list(m, name, self.verbose, self.offsets)?,
                b'p' => {
                    if self.verbose {
                        line(&[&b"\n<"[..], &shown(name), b">\n"].concat())?;
                    }
                    m.copy(archive, &mut io::stdout().lock())?;
                }
                b'x' => {
                    let root = self.output.as_deref().unwrap_or(Path::new("."));
                    extract(archive, m, root, self.preserve)?;
                    let path = if self.output.is_some() {
                        root.join(OsStr::from_bytes(name))
                    } else {
                        Path::new(OsStr::from_bytes(name)).into()
                    };
                    self.action(b'x', path.as_os_str().as_bytes())?;
                }
                _ => unreachable!(),
            }
            Ok(())
        };
        if self.inputs.is_empty() {
            for m in members {
                show(archive, m)?;
            }
        } else {
            for input in &self.inputs {
                if let Some(i) = self.find(members, input.as_bytes()) {
                    show(archive, &members[i])?;
                } else {
                    io::stderr()
                        .lock()
                        .write_all(&[b"no entry ", input.as_bytes(), b" in archive\n"].concat())?;
                }
            }
        }
        Ok(())
    }
}
