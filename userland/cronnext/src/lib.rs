use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    process::ExitCode,
};
use std::{
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
const NAME: &str = "cronnext";
const HELP:&str="Usage: cronnext [-sa] [-i USERS] [-e USERS] [-t START] [-q END] [-j TEXT] [-lcf] [TABLE ...]\nFind the earliest matching minute. -l lists tied jobs, -c lists each next run, and -f lists runs through END.";
const OPTIONS: &[Spec] = &[
    Spec::new("i", Some('i'), Arg::Required),
    Spec::new("e", Some('e'), Arg::Required),
    Spec::new("s", Some('s'), Arg::Flag),
    Spec::new("a", Some('a'), Arg::Flag),
    Spec::new("t", Some('t'), Arg::Required),
    Spec::new("q", Some('q'), Arg::Required),
    Spec::new("j", Some('j'), Arg::Required),
    Spec::new("l", Some('l'), Arg::Flag),
    Spec::new("c", Some('c'), Arg::Flag),
    Spec::new("f", Some('f'), Arg::Flag),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let p = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut err = io::stderr().lock();
            let _ = write!(err, "{NAME}: ");
            let _ = err.write_all(e.as_encoded_bytes());
            let _ = writeln!(err);
            return ExitCode::FAILURE;
        }
    };
    for o in &p.options {
        match o.name {
            "help" | "usage" => return bu_sys::finish(NAME, writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    NAME,
                    writeln!(
                        io::stdout(),
                        "{NAME} (Breenix Wonderland) {}",
                        env!("CARGO_PKG_VERSION")
                    ),
                )
            }
            _ => (),
        }
    }
    match run(p) {
        Ok(n) => ExitCode::from(n),
        Err(e) => bu_sys::finish(NAME, Err(e)),
    }
}
fn run(p: Parsed<'_>) -> io::Result<u8> {
    let has = |key| p.options.iter().any(|o| o.name == key);
    let value = |key| {
        p.options
            .iter()
            .rev()
            .find(|o| o.name == key)
            .and_then(|o| o.value)
    };

    let epoch = |k| {
        value(k)
            .map(|s| {
                s.to_str()
                    .and_then(|s| s.parse::<i64>().ok())
                    .filter(|t| *t >= 0 && *t <= 253402300799)
                    .ok_or_else(|| io::Error::other("invalid time"))
            })
            .transpose()
    };
    let start = epoch("t")?.unwrap_or(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?
            .as_secs() as i64,
    );
    let start = start - start % 60;
    let end = epoch("q")?;
    if has("f") && end.is_none() {
        return Err(io::Error::other("-f requires -q"));
    }
    let mut tables: Vec<_> = p.operands.iter().map(|s| PathBuf::from(*s)).collect();
    if has("a") || tables.is_empty() {
        if !has("s") {
            let system = PathBuf::from("/etc/crontab");
            if system.try_exists()? {
                tables.push(system)
            }
        }
        for root in [bu_cron::spool::ROOT, "/etc/cron.d"] {
            if root == "/etc/cron.d" && has("s") {
                continue;
            }
            match std::fs::read_dir(root) {
                Ok(entries) => {
                    for e in entries {
                        let e = e?;
                        if e.file_type()?.is_file()
                            && !e.file_name().as_encoded_bytes().starts_with(b".")
                        {
                            tables.push(e.path())
                        }
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
    }
    let mut hits = Vec::new();
    for path in tables {
        let system = path == Path::new("/etc/crontab") || path.starts_with("/etc/cron.d");
        let user = if system {
            OsStr::new("*system*")
        } else {
            path.file_name().unwrap_or_default()
        };
        let listed = |s: &OsStr| {
            s.as_encoded_bytes()
                .split(|c| *c == b',')
                .any(|x| x == user.as_encoded_bytes())
        };
        if value("i").is_some_and(|s| !listed(s)) || value("e").is_some_and(listed) {
            continue;
        }
        for job in bu_cron::parse(&bu_cron::spool::bounded(std::fs::File::open(&path)?)?)? {
            let mut command = job.command.as_slice();
            if system {
                command = command
                    .splitn(2, u8::is_ascii_whitespace)
                    .nth(1)
                    .unwrap_or_default()
                    .trim_ascii_start();
            }
            if let Some(pattern) = value("j").filter(|s| !s.is_empty()) {
                if !command
                    .windows(pattern.len())
                    .any(|w| w == pattern.as_encoded_bytes())
                {
                    continue;
                }
            }
            let mut after = start - 60;
            loop {
                let limit = end.unwrap_or(start + 8 * 366 * 86400);
                if after >= limit {
                    break;
                }
                let Some(t) =
                    job.next_after(after, ((limit - after) / 60).min(8 * 366 * 1440) as u32)?
                else {
                    break;
                };
                hits.push((t, user.to_owned(), command.to_vec()));
                if !has("f") {
                    break;
                }
                after = t;
            }
        }
    }
    hits.sort();
    let Some(&(next, _, _)) = hits.first() else {
        return Ok(1);
    };
    let mut out = io::stdout().lock();
    if has("c") || has("l") || has("f") {
        for (time, user, cmd) in hits {
            if time != next && !has("c") && !has("f") {
                break;
            }
            write!(out, "{time} ")?;
            out.write_all(user.as_encoded_bytes())?;
            out.write_all(b" ")?;
            out.write_all(&cmd)?;
            writeln!(out)?;
        }
    } else {
        writeln!(out, "{next}")?
    }
    Ok(0)
}
