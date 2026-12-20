//! anacrontab(5) uses civil dates, including across offset changes.
use super::{invalid, token, Env, Timestamp, Zone};
use std::{
    ffi::OsStr,
    fs::OpenOptions,
    io::{self, Read, Seek, Write},
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::Path,
    process::Command,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
pub struct Job {
    period: Option<u32>,
    delay: u32,
    id: Vec<u8>,
    command: Vec<u8>,
    env: Env,
}
fn number(v: &[u8]) -> io::Result<u32> {
    std::str::from_utf8(v)
        .ok()
        .and_then(|s| s.parse().ok())
        .ok_or_else(invalid)
}
pub fn parse(data: &[u8]) -> io::Result<Vec<Job>> {
    if data.contains(&0) {
        return Err(invalid());
    }
    let mut env = Env::new();
    let mut jobs = Vec::new();
    let mut ids = std::collections::BTreeSet::new();
    for mut line in data.split(|b| *b == b'\n').map(<[u8]>::trim_ascii_start) {
        if line.is_empty() || line.starts_with(b"#") {
            continue;
        }
        if let Some(i) = line.iter().position(|b| *b == b'=') {
            let key = line[..i].trim_ascii_end();
            if !key.is_empty() && key.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_') {
                env.insert(key.to_vec(), line[i + 1..].to_vec());
                continue;
            }
        }
        let period = match token(&mut line).ok_or_else(invalid)? {
            b"@monthly" => None,
            b"@daily" => Some(1),
            b"@weekly" => Some(7),
            v => Some(number(v)?),
        };
        let delay = number(token(&mut line).ok_or_else(invalid)?)?;
        let id = token(&mut line).ok_or_else(invalid)?;
        if id.contains(&b'/') || matches!(id, b"." | b"..") || line.is_empty() || !ids.insert(id) {
            return Err(invalid());
        }
        jobs.push(Job {
            period,
            delay,
            id: id.to_vec(),
            command: line.to_vec(),
            env: env.clone(),
        });
    }
    Ok(jobs)
}
fn day(date: &[u8]) -> io::Result<i64> {
    if date.len() != 8 || !date.iter().all(u8::is_ascii_digit) {
        return Err(invalid());
    }
    let date = format!(
        "{:04}-{:02}-{:02}",
        number(&date[..4])?,
        number(&date[4..6])?,
        number(&date[6..])?
    );
    let epoch = Timestamp::new(0, 0).map_err(|_| invalid())?;
    Ok(Zone::utc()
        .parse(&date, epoch)
        .map_err(|_| invalid())?
        .seconds()
        .div_euclid(86400))
}
fn today(fmt: &str) -> io::Result<String> {
    let sec = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_secs();
    Zone::load(std::env::var("TZ").ok().as_deref())
        .and_then(|z| z.format(Timestamp::new(sec as i64, 0)?, fmt))
        .map_err(|_| invalid())
}
pub struct Options<'a> {
    pub spool: &'a Path,
    pub patterns: &'a [&'a OsStr],
    pub update: bool,
    pub force: bool,
    pub serial: bool,
    pub now: bool,
    pub quiet: bool,
}
impl Options<'_> {
    pub fn execute(&self, mut jobs: Vec<Job>) -> io::Result<()> {
        let start = Instant::now();
        let date = today("%Y%m%d")?;
        let mut workers = Vec::new();
        jobs.sort_by_key(|j| j.delay);
        for job in jobs {
            if !self.patterns.is_empty()
                && !self
                    .patterns
                    .iter()
                    .any(|p| bu_walk::matches_bytes(p.as_bytes(), &job.id, false))
            {
                continue;
            }
            let path = self.spool.join(OsStr::from_bytes(&job.id));
            let mut file = OpenOptions::new()
                .read(true)
                .write(true)
                .create(true)
                .truncate(false)
                .mode(0o600)
                .custom_flags((bu_sys::OpenFlags::NOFOLLOW | bu_sys::OpenFlags::NONBLOCK) as i32)
                .open(path)?;
            let meta = file.metadata()?;
            if !meta.is_file() || meta.nlink() != 1 {
                return Err(invalid());
            }
            if let Err(e) = bu_sys::lock_exclusive(file.as_fd()) {
                if e.kind() == io::ErrorKind::WouldBlock {
                    continue;
                }
                return Err(e);
            }
            let mut previous = Vec::new();
            Read::by_ref(&mut file)
                .take(32)
                .read_to_end(&mut previous)?;
            let last = previous.trim_ascii();
            if !self.force && !self.update && !last.is_empty() {
                let elapsed = day(date.as_bytes())? - day(last)?;
                if elapsed >= 0
                    && match job.period {
                        Some(n) => elapsed < i64::from(n),
                        None => last[..6] == date.as_bytes()[..6],
                    }
                {
                    continue;
                }
            }
            let run = move || -> io::Result<()> {
                if !self.update {
                    if !self.now {
                        let delay = Duration::from_secs(u64::from(job.delay) * 60);
                        if let Some(left) = delay.checked_sub(start.elapsed()) {
                            bu_sys::screen::poll_input(None, left)?;
                        }
                        if let Some(range) = job.env.get(&b"START_HOURS_RANGE"[..]) {
                            let mut v = range.split(|b| *b == b'-');
                            let lo = number(v.next().ok_or_else(invalid)?)?;
                            let hi = number(v.next().ok_or_else(invalid)?)?;
                            if !(lo..hi).contains(&number(today("%H")?.as_bytes())?) {
                                return Ok(());
                            }
                        }
                    }
                    if !self.quiet {
                        let mut err = io::stderr().lock();
                        err.write_all(b"Running job ")?;
                        err.write_all(&job.id)?;
                        writeln!(err)?
                    }
                    let mut cmd = Command::new(
                        job.env
                            .get(&b"SHELL"[..])
                            .map_or(OsStr::new("/bin/sh"), |x| OsStr::from_bytes(x)),
                    );
                    for (k, v) in job.env {
                        cmd.env(OsStr::from_bytes(&k), OsStr::from_bytes(&v));
                    }
                    cmd.arg("-c")
                        .arg(OsStr::from_bytes(&job.command))
                        .status()?;
                }
                file.rewind()?;
                writeln!(file, "{}", today("%Y%m%d")?)?;
                file.set_len(9)
            };
            if self.serial || self.update {
                run()?
            } else {
                workers.push(run)
            }
        }
        std::thread::scope(|scope| {
            let handles: Vec<_> = workers.into_iter().map(|run| scope.spawn(run)).collect();
            for h in handles {
                h.join()
                    .map_err(|_| io::Error::other("job worker failed"))??
            }
            Ok(())
        })
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dates_and_names() {
        assert_eq!(day(b"20240301").unwrap() - day(b"20240228").unwrap(), 2);
        assert!(parse(b"1 0 ../escape echo x\n").is_err());
        assert_eq!(
            parse(b"1 0 a\xff echo \xfe\n").unwrap()[0].command,
            b"echo \xfe"
        );
    }
}
