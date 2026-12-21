//! crontab
#![forbid(unsafe_code)]
use bu_opt::{Arg, Parsed, Spec};
use std::{
    ffi::{OsStr, OsString},
    io::{self, Write},
    os::unix::ffi::OsStrExt,
    process::ExitCode,
};
const OPTIONS: &[Spec] = &[
    Spec::new("user", Some('u'), Arg::Required),
    Spec::new("edit", Some('e'), Arg::Flag),
    Spec::new("list", Some('l'), Arg::Flag),
    Spec::new("remove", Some('r'), Arg::Flag),
    Spec::new("dry-run", Some('n'), Arg::Flag),
    Spec::new("spool", Some('c'), Arg::Required),
    Spec::new("help", Some('h'), Arg::Flag),
    Spec::new("version", Some('V'), Arg::Flag),
];
const HELP:&str="Usage: crontab [-u USER] [-e | -l | -r | [-n] [FILE]]\nInstall a personal schedule from FILE, defaulting to stdin. -n checks syntax only.\n-e opens VISUAL or EDITOR, -l lists the table, and -r removes it.\n-c DIR operates without installed privileges on a private scratch spool.";
fn bad(s: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, s.to_owned())
}
/// Refusals worded as the reference words them: a usage error, which the
/// help text follows, or a bare line with no program name.
#[derive(Debug)]
enum Refusal {
    Usage(&'static str),
    Plain(&'static str),
}
impl std::fmt::Display for Refusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Usage(s) | Self::Plain(s) => f.write_str(s),
        }
    }
}
impl std::error::Error for Refusal {}
impl From<Refusal> for io::Error {
    fn from(refusal: Refusal) -> Self {
        io::Error::other(refusal)
    }
}
pub fn main(argv: impl Iterator<Item = OsString>) -> ExitCode {
    let args: Vec<_> = argv.skip(1).collect();
    let parsed = match bu_opt::getopt_native(OPTIONS, &args) {
        Ok(p) => p,
        Err(e) => {
            let mut out = io::stderr().lock();
            let _ = out.write_all(b"crontab: ");
            let _ = out.write_all(e.as_bytes());
            let _ = writeln!(out);

            return ExitCode::from(1);
        }
    };
    for o in &parsed.options {
        match o.name {
            "help" => return bu_sys::finish("crontab", writeln!(io::stdout(), "{HELP}")),
            "version" => {
                return bu_sys::finish(
                    "crontab",
                    writeln!(
                        io::stdout(),
                        "{}",
                        bu_diag::version_line("crontab", env!("CARGO_PKG_VERSION"))
                    ),
                )
            }
            _ => (),
        }
    }
    match run(parsed) {
        Ok(n) => ExitCode::from(n),
        Err(e) => {
            let _ = match e.get_ref().and_then(|e| e.downcast_ref::<Refusal>()) {
                Some(Refusal::Usage(s)) => {
                    writeln!(io::stderr(), "crontab: usage error: {s}\n{HELP}")
                }
                Some(Refusal::Plain(s)) => writeln!(io::stderr(), "{s}"),
                None => writeln!(io::stderr(), "crontab: {e}"),
            };
            ExitCode::from(1)
        }
    }
}

use bu_cron::spool::{self, denied};
use std::{
    fs::{self, File, OpenOptions},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
};
fn allowed(uid: u32, name: &OsStr) -> io::Result<()> {
    if uid == 0 {
        return Ok(());
    }
    for (path, permit) in [("/etc/cron.allow", true), ("/etc/cron.deny", false)] {
        match fs::read(path) {
            Ok(bytes) => {
                return if bytes
                    .split(|&b| b == b'\n')
                    .any(|line| line.trim_ascii() == name.as_bytes())
                    == permit
                {
                    Ok(())
                } else {
                    Err(denied())
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
        }
    }
    Ok(())
}
fn random(dir: &Path) -> io::Result<PathBuf> {
    let mut bytes = [0u8; 16];
    if bu_sys::random_bytes(&mut bytes)? != bytes.len() {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    Ok(dir.join(format!(".cron-{:032x}", u128::from_ne_bytes(bytes))))
}
fn publish(path: &Path, data: &[u8]) -> io::Result<()> {
    let dir = path.parent().ok_or_else(denied)?;
    let temp = random(dir)?;
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let result = f
        .write_all(data)
        .and_then(|_| f.sync_all())
        .and_then(|_| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}
fn edit(uid: u32, old: &[u8], saved: &mut Option<PathBuf>) -> io::Result<Vec<u8>> {
    // As the reference does, the editor gets its file under TMPDIR. This runs
    // with the caller's own identity, after any spool privilege is set aside.
    let tmp = std::env::var_os("TMPDIR").filter(|t| !t.is_empty());
    let dir = random(tmp.as_deref().map_or(Path::new("/tmp"), Path::new))?;
    fs::DirBuilder::new().mode(0o700).create(&dir)?;
    let path = dir.join("table");
    let result = (|| {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?
            .write_all(old)?;
        let editor = ["VISUAL", "EDITOR"]
            .iter()
            .filter_map(std::env::var_os)
            .find(|x| !x.is_empty())
            .unwrap_or_else(|| "vi".into());
        use bu_sys::signal::{sigaction, Sigaction, SIGINT, SIGQUIT};
        // A caught disposition resets on exec, so the editor handles its own terminal signals.
        for sig in [SIGINT, SIGQUIT] {
            sigaction(sig, Some(&Sigaction::counted()), None)?;
        }
        *saved = Some(path.clone());
        let mut line = editor;
        line.push(" \"$1\"");
        let status = Command::new("/bin/sh")
            .arg("-c")
            .arg(line)
            .arg("crontab")
            .arg(&path)
            .status()?;
        if !status.success() {
            return Err(bad("editor failed"));
        }
        spool::read(&path, uid)
    })();
    if saved.is_none() {
        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(dir);
    }
    result
}
fn run(p: Parsed<'_>) -> io::Result<u8> {
    let mut saved = None;
    let result = manage(p, &mut saved);
    if let Some(path) = saved {
        // Never access the caller's temporary tree with the spool identity.
        let (uid, euid) = bu_sys::user_ids();
        if uid != euid {
            bu_sys::process::setresuid(uid, uid, uid)?;
        }
        if result.is_ok() {
            let _ = fs::remove_file(&path);
            if let Some(dir) = path.parent() {
                let _ = fs::remove_dir(dir);
            }
        } else {
            let _ = writeln!(io::stderr(), "crontab: edits saved in {}", path.display());
        }
    }
    result
}
fn manage(p: Parsed<'_>, saved: &mut Option<PathBuf>) -> io::Result<u8> {
    use bu_sys::process::setresuid;
    let (uid, euid) = bu_sys::user_ids();
    let mut mode = "install";
    let mut scratch = None;
    let mut user = None;
    let operation = |name| matches!(name, "edit" | "list" | "remove");
    for o in p.options {
        match o.name {
            "user" if uid == 0 => user = o.value,
            "user" => return Err(Refusal::Plain("must be privileged to use -u").into()),
            "spool" => scratch = o.value,
            _ if mode == "install" => mode = o.name,
            name if operation(name) && operation(mode) => {
                return Err(Refusal::Usage("only one operation permitted").into())
            }
            _ => return Err(bad("conflicting actions")),
        }
    }
    if operation(mode) && !p.operands.is_empty() {
        return Err(Refusal::Usage("no arguments permitted after this option").into());
    }
    if mode == "dry-run" && p.operands.is_empty() {
        return Err(Refusal::Usage("file name must be specified for replace").into());
    }
    if p.operands.len() > 1 {
        return Err(bad("wrong number of files"));
    }
    bu_sys::replace_umask(0o077);
    let privileged = uid != euid;
    if privileged && euid != 0 {
        return Err(denied());
    }
    let (path, owner) = if let Some(dir) = scratch {
        if user.is_some() {
            return Err(denied());
        }
        if privileged {
            setresuid(uid, uid, uid)?
        }
        spool::directory(Path::new(dir), uid)?;
        (Path::new(dir).join("crontab"), uid)
    } else if mode == "dry-run" && user.is_none() {
        if privileged {
            setresuid(uid, uid, uid)?
        }
        (PathBuf::new(), uid)
    } else {
        let (path, _) = spool::account(user, uid)?;
        allowed(uid, path.file_name().ok_or_else(denied)?)?;
        spool::directory(Path::new(spool::ROOT), 0)?;
        (path, 0)
    };
    match mode {
        "remove" => {
            fs::remove_file(path)?;
            return Ok(0);
        }
        "list" => {
            io::stdout().write_all(&spool::read(&path, owner)?)?;
            return Ok(0);
        }
        _ => (),
    }
    let old = if mode == "edit" {
        match spool::read(&path, owner) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Vec::new(),
            r => r?,
        }
    } else {
        Vec::new()
    };
    // Only the fixed spool needs privilege. The editor exec inherits the
    // caller's effective UID, which replaces the saved UID on exec.
    let elevate = privileged && scratch.is_none() && mode != "dry-run";
    if privileged && bu_sys::user_ids().1 != uid {
        setresuid(uid, uid, if elevate { 0 } else { uid })?
    }
    if bu_sys::user_ids() != (uid, uid) {
        return Err(denied());
    }
    let data = if mode == "edit" {
        edit(uid, &old, saved)?
    } else if p.operands.is_empty() || p.operands[0] == "-" {
        spool::bounded(io::stdin().lock())?
    } else {
        spool::bounded(File::open(p.operands[0])?)?
    };
    if mode == "edit" && data == old {
        writeln!(io::stderr(), "No modification made")?;
        return Ok(0);
    }
    bu_cron::parse(&data)?;
    if mode == "dry-run" {
        writeln!(
            io::stderr(),
            "The syntax of the crontab file was successfully checked."
        )?;
        return Ok(0);
    }
    if elevate {
        setresuid(uid, 0, 0)?
    }
    publish(&path, &data)?;
    Ok(0)
}
