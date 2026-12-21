//! The live `/etc` is the v2 shared binding of `/.breenix-shared/etc`.
//! Keep account updates in that binding rather than a second copy or a generation factory tree.
use crate::parse;
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard};
use std::time::{SystemTime, UNIX_EPOCH};

pub type Result<T> = std::result::Result<T, String>;
pub(crate) const MAX_DATABASE: u64 = 1024 * 1024;
static WRITER: Mutex<()> = Mutex::new(());
fn io<T>(r: std::io::Result<T>) -> Result<T> {
    r.map_err(|e| e.to_string())
}
fn owner() -> u32 {
    // Scratch-root host tests use their own identity; installed Breenix files
    // belong to root, regardless of the invoking real identity.
    #[cfg(target_os = "breenix")]
    {
        0
    }
    #[cfg(not(target_os = "breenix"))]
    {
        bu_sys::user_ids().1
    }
}
fn group_owner() -> u32 {
    #[cfg(target_os = "breenix")]
    {
        0
    }
    #[cfg(not(target_os = "breenix"))]
    {
        bu_sys::effective_gid()
    }
}

pub fn require_root() -> Result<()> {
    if bu_sys::user_ids().1 != 0 {
        return Err("root required".into());
    }
    Ok(())
}
pub fn today() -> u32 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        .saturating_div(86400)
        .min(u32::MAX as u64) as u32
}
fn checked(path: &Path, directory: bool, mode: u32) -> Result<fs::Metadata> {
    checked_as(path, directory, mode, (owner(), group_owner()))
}
fn checked_as(path: &Path, directory: bool, mode: u32, ids: (u32, u32)) -> Result<fs::Metadata> {
    let m = io(fs::symlink_metadata(path))?;
    if (m.uid(), m.gid()) != ids
        || m.mode() & 0o7777 != mode
        || (if directory {
            !m.is_dir()
        } else {
            !m.is_file() || m.nlink() != 1
        })
    {
        return Err(format!(
            "{}: unsafe kind, owner, link count or mode",
            path.display()
        ));
    }
    Ok(m)
}
fn owned_mode(file: &File, mode: u32) -> Result<()> {
    io(std::os::unix::fs::fchown(file, Some(owner()), Some(group_owner())))?;
    io(file.set_permissions(fs::Permissions::from_mode(mode)))
}
fn sync_dir(path: &Path) -> Result<()> {
    io(io(File::open(path))?.sync_all())
}

/// Held across the initial read, database publication and home operations.
/// The holder finds no lost edit: acquisition restores the files from before it, or fails.
/// POSIX locks are released by close or process exit; a crash leaves no stale lock.
pub struct Lock {
    file: File,
    _thread: MutexGuard<'static, ()>,
}
impl Lock {
    pub fn acquire(root: &Path) -> Result<Self> {
        Self::acquire_as(root, (owner(), group_owner()))
    }
    /// A non-set-ID tool can edit an offline prefix owned by its caller.
    pub fn acquire_prefix(root: &Path) -> Result<Self> {
        let uid = bu_sys::user_ids().1;
        if uid == 0 {
            return Self::acquire(root);
        }
        Self::acquire_as(root, (uid, bu_sys::effective_gid()))
    }
    fn acquire_as(root: &Path, ids: (u32, u32)) -> Result<Self> {
        let thread = WRITER.lock().map_err(|_| "account writer poisoned")?;
        checked_as(&root.join("etc"), true, 0o755, ids)?;
        let path = root.join("etc/.pwd.lock");
        let file = io(OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&path))?;
        let before = checked_as(&path, false, 0o600, ids)?;
        let opened = io(file.metadata())?;
        if (before.dev(), before.ino()) != (opened.dev(), opened.ino()) {
            return Err("password lock changed during open".into());
        }
        io(bu_sys::accounts::lock_whole_file(file.as_fd(), true))?;
        let lock = Self {
            file,
            _thread: thread,
        };
        crate::journal::reclaim(root, &mut crate::journal::no_hook)?;
        Ok(lock)
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        let _ = bu_sys::accounts::lock_whole_file(self.file.as_fd(), false);
    }
}
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub gecos: String,
    pub home: String,
    pub shell: String,
    pub groups: Vec<u32>,
}
fn text(b: &[u8]) -> String {
    std::str::from_utf8(b)
        .expect("parser validated UTF-8")
        .to_owned()
}

/// Raw lines are retained so unrelated malformed entries and local fields are
/// not discarded by an administrator changing a different account.
pub struct Database {
    pub passwd: String,
    pub group: String,
    pub shadow: String,
}
/// Login-only view. Convert display text only, not paths or identity
/// fields. Keep malformed names in the duplicate check. Writers use read().
pub fn login_passwd(bytes: &[u8]) -> String {
    let mut out = String::new();
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if let Ok(text) = std::str::from_utf8(line) {
            out.push_str(text);
            continue;
        }
        let fields: Vec<_> = line.splitn(7, |b| *b == b':').collect();
        if fields.len() == 7 && fields.iter().enumerate()
            .all(|(i, field)| i == 4 || std::str::from_utf8(field).is_ok())
        {
            out.push_str(&String::from_utf8_lossy(line));
        } else {
            out.push_str(std::str::from_utf8(fields[0]).unwrap_or(""));
            out.push_str(":\n");
        }
    }
    out
}

impl Database {
    pub fn read_for_login(root: &Path) -> Result<Self> {
        Ok(Self {
            passwd: login_passwd(&read_bytes(root, "passwd", 0o644)?),
            group: read_file(root, "group", 0o644)?,
            shadow: read_file(root, "shadow", 0o600)?,
        })
    }
    pub fn read(root: &Path) -> Result<Self> {
        Ok(Self {
            passwd: read_file(root, "passwd", 0o644)?,
            group: read_file(root, "group", 0o644)?,
            shadow: read_file(root, "shadow", 0o600)?,
        })
    }
    pub fn account(&self, name: &str) -> Option<Account> {
        lookup(&self.passwd, &self.group, name)
    }
    pub fn shadow(&self, name: &str) -> Option<parse::Shadow<'_>> {
        let line = unique_line(&self.shadow, name)?;
        parse::Shadow::parse(line.as_bytes())
    }
    /// Publish only changed files, shadow first. Checkpoints surround each
    /// filesystem operation for interrupted-write tests, not a production hook.
    pub fn publish(
        &self,
        root: &Path,
        original: &Self,
        checkpoint: &mut dyn FnMut() -> Result<()>,
    ) -> Result<()> {
        for (name, mode, data, old) in [
            ("shadow", 0o600, &self.shadow, &original.shadow),
            ("group", 0o644, &self.group, &original.group),
            ("passwd", 0o644, &self.passwd, &original.passwd),
        ] {
            if data != old {
                replace(root, name, data.as_bytes(), mode, checkpoint)?;
            }
        }
        Ok(())
    }
}
fn line_name(line: &str) -> &str {
    line.split(':').next().unwrap_or("")
}
fn unique_line<'a>(text: &'a str, name: &str) -> Option<&'a str> {
    let mut lines = text.lines().filter(|l| line_name(l) == name);
    let line = lines.next()?;
    if lines.next().is_some() {
        None
    } else {
        Some(line)
    }
}
pub fn lookup(passwd: &str, group: &str, name: &str) -> Option<Account> {
    if !parse::valid_name(name.as_bytes()) {
        return None;
    }
    let p = parse::Passwd::parse(unique_line(passwd, name)?.as_bytes())?;
    let mut groups = vec![p.gid];
    for g in group
        .lines()
        .filter_map(|l| parse::Group::parse(l.as_bytes()))
    {
        if g.fields[3]
            .split(|b| *b == b',')
            .any(|m| m == name.as_bytes())
            && !groups.contains(&g.gid)
        {
            groups.push(g.gid);
        }
    }
    Some(Account {
        name: name.into(),
        uid: p.uid,
        gid: p.gid,
        gecos: text(p.fields[4]),
        home: text(p.fields[5]),
        shell: text(p.fields[6]),
        groups,
    })
}
fn read_file(root: &Path, name: &str, mode: u32) -> Result<String> {
    String::from_utf8(read_bytes(root, name, mode)?).map_err(|e| e.to_string())
}

/// Whether a password file may be read as it stands. Distributions give
/// shadow(5) and gshadow(5) to a `shadow` group with mode 0640, so for these
/// two a read accepts any group that can only read, beside the 0600 that
/// Breenix writes. The owner, the type, the single link, and the absence of
/// any write, execute, or other-user bit stay required. Writers and every
/// other file keep the exact check.
pub(crate) fn readable_secret(name: &str, mode: u32, m: &fs::Metadata, owner: u32) -> bool {
    matches!(name, "shadow" | "gshadow")
        && mode == 0o600
        && m.is_file()
        && m.nlink() == 1
        && m.uid() == owner
        && m.mode() & 0o7777 & !0o640 == 0
        && m.mode() & 0o400 != 0
}

fn read_bytes(root: &Path, name: &str, mode: u32) -> Result<Vec<u8>> {
    let path = root.join("etc").join(name);
    let m = match io(fs::symlink_metadata(&path)) {
        Ok(m) if readable_secret(name, mode, &m, owner()) => m,
        _ => checked(&path, false, mode)?,
    };
    if m.len() > MAX_DATABASE {
        return Err("account database too large".into());
    }
    let file = io(File::open(&path))?;
    let opened = io(file.metadata())?;
    if (m.dev(), m.ino()) != (opened.dev(), opened.ino()) {
        return Err("account database changed during open".into());
    }
    let mut out = Vec::new();
    io(file.take(MAX_DATABASE + 1).read_to_end(&mut out))?;
    if out.len() as u64 > MAX_DATABASE {
        return Err("account database too large".into());
    }
    Ok(out)
}
/// Write an account or policy file with final metadata, fsync, rename, then fsync `/etc`.
/// The caller must hold Lock until this and its other publications finish.
pub fn replace(
    root: &Path,
    name: &str,
    bytes: &[u8],
    mode: u32,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let scratch = stage(root, name, bytes, mode, checkpoint)?;
    let etc = root.join("etc");
    checkpoint()?;
    io(fs::rename(&scratch.0, etc.join(name)))?;
    checkpoint()?; // after rename
    checkpoint()?; // before directory sync
    sync_dir(&etc)?;
    checkpoint()
}

struct Scratch(PathBuf);
impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Hold the writer lock throughout. Stage each file before publishing,
/// and restore the original bytes on a reported rename or sync failure.
pub fn replace_set(
    root: &Path,
    writes: &[(&str, u32, Vec<u8>, Vec<u8>)],
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<()> {
    let etc = root.join("etc");
    let mut staged = Vec::new();
    for (name, mode, bytes, original) in writes {
        let scratch = stage(root, name, bytes, *mode, checkpoint)?;
        staged.push((scratch, original));
    }
    for (i, (scratch, _)) in staged.iter().enumerate() {
        let mut count = i;
        let mut publish = || {
            checkpoint()?;
            io(fs::rename(&scratch.0, etc.join(writes[i].0)))?;
            count += 1;
            checkpoint()?;
            sync_dir(&etc)?;
            checkpoint()
        };
        if let Err(error) = publish() {
            let mut failures = vec![error];
            for j in (0..count).rev() {
                let (name, mode, ..) = writes[j];
                if let Err(e) = replace(root, name, staged[j].1, mode, &mut || Ok(())) {
                    failures.push(format!("failed to restore {name}: {e}"));
                }
            }
            return Err(failures.join(", "));
        }
    }
    Ok(())
}

fn stage(
    root: &Path,
    name: &str,
    bytes: &[u8],
    mode: u32,
    checkpoint: &mut dyn FnMut() -> Result<()>,
) -> Result<Scratch> {
    if !matches!(
        (name, mode),
        ("passwd" | "group", 0o644) | ("shadow" | "gshadow", 0o600) | ("sudoers", 0o440)
    ) {
        return Err("invalid account file".into());
    }
    let etc = root.join("etc");
    let scratch = etc.join(format!("{name}+"));
    let step = |op: &mut dyn FnMut() -> Result<()>,
                action: &mut dyn FnMut() -> Result<()>|
     -> Result<()> {
        op()?;
        action()?;
        op()
    };
    if io(scratch.try_exists())? || fs::symlink_metadata(&scratch).is_ok() {
        // Stale scratch belongs to the previous lock holder. Unlink it rather than
        // following a link or truncating a possibly aliased inode.
        step(checkpoint, &mut || io(fs::remove_file(&scratch)))?;
    }
    checkpoint()?;
    let mut f = io(OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&scratch))?;
    let cleanup = Scratch(scratch);
    checkpoint()?;
    step(checkpoint, &mut || {
        if bu_sys::user_ids().1 == 0 {
            owned_mode(&f, mode)
        } else {
            io(f.set_permissions(fs::Permissions::from_mode(mode)))
        }
    })?;
    step(checkpoint, &mut || io(f.write_all(bytes)))?;
    step(checkpoint, &mut || io(f.sync_all()))?;
    drop(f);
    Ok(cleanup)
}
pub fn user_has_process(root: &Path, uid: u32) -> Result<bool> {
    for e in io(fs::read_dir(root.join("proc")))? {
        let e = io(e)?;
        if !e
            .file_name()
            .as_encoded_bytes()
            .iter()
            .all(u8::is_ascii_digit)
        {
            continue;
        }
        let mut status = Vec::new();
        match File::open(e.path().join("status")) {
            Ok(f) => {
                io(f.take(65537).read_to_end(&mut status))?;
                if status.len() > 65536 {
                    return Err("oversized process status".into());
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => return Err(format!("cannot check processes: {e}")),
        };
        let ids = status
            .split(|&b| b == b'\n')
            .find_map(|l| l.strip_prefix(b"Uid:"))
            .ok_or("process status has no user IDs")?;
        if ids
            .split(u8::is_ascii_whitespace)
            .filter_map(parse::id)
            .any(|id| id == uid)
        {
            return Ok(true);
        }
    }
    Ok(false)
}
pub fn home_path(root: &Path, home: &Path) -> Result<PathBuf> {
    if home == Path::new("/") || !parse::absolute(home.as_os_str().as_encoded_bytes()) {
        return Err("invalid home".into());
    }
    let path = root.join(home.strip_prefix("/").map_err(|_| "invalid home")?);
    // Parents must belong to the writer (root on the live system, or
    // the unprivileged owner of an offline prefix). Reject links and
    // directories another identity can rename entries in.
    let writer = bu_sys::user_ids().1;
    let parent = path.parent().ok_or("home has no parent")?;
    let mut current = root.to_path_buf();
    for part in parent
        .strip_prefix(root)
        .map_err(|_| "home outside root")?
        .components()
    {
        current.push(part);
        let m = io(fs::symlink_metadata(&current))?;
        if !m.is_dir() || m.uid() != writer || m.mode() & 0o022 != 0 {
            return Err("unsafe home parent".into());
        }
    }
    Ok(path)
}
pub fn create_home(root: &Path, home: &Path, uid: u32, gid: u32) -> Result<()> {
    let path = home_path(root, home)?;
    let skel = root.join("etc/skel");
    io(fs::create_dir(&path))?;
    let result = (|| {
        io(fs::set_permissions(&path, fs::Permissions::from_mode(0o700)))?;
        // Keep the top directory private until the last file has been copied.
        if io(skel.try_exists())? {
            copy_skel(&skel, &path, uid, gid, 0)?;
        }
        io(std::os::unix::fs::chown(&path, Some(uid), Some(gid)))?;
        sync_dir(&path)?;
        sync_dir(path.parent().ok_or("home has no parent")?)
    })();
    if result.is_err() {
        let _ = fs::remove_dir_all(&path);
    }
    result
}
fn copy_skel(from: &Path, to: &Path, uid: u32, gid: u32, depth: u32) -> Result<()> {
    if depth > 64 {
        return Err("skeleton nesting exceeds 64 directories".into());
    }
    let m = io(fs::symlink_metadata(from))?;
    if !m.is_dir() || m.uid() != owner() || m.mode() & 0o022 != 0 {
        return Err("unsafe skeleton directory".into());
    }
    for e in io(fs::read_dir(from))? {
        let e = io(e)?;
        let src = e.path();
        let dest = to.join(e.file_name());
        let m = io(fs::symlink_metadata(&src))?;
        if m.uid() != owner() || m.mode() & 0o022 != 0 {
            return Err("unsafe skeleton entry".into());
        }
        if m.is_dir() {
            io(fs::create_dir(&dest))?;
            copy_skel(&src, &dest, uid, gid, depth + 1)?;
        } else if m.is_file() {
            let mut source = io(File::open(&src))?;
            let mut f = io(OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&dest))?;
            io(std::io::copy(&mut source, &mut f))?;
            io(f.sync_all())?;
        } else {
            return Err("skeleton links and special files are refused".into());
        }
        io(std::os::unix::fs::chown(&dest, Some(uid), Some(gid)))?;
        io(fs::set_permissions(
            &dest,
            fs::Permissions::from_mode(m.mode() & 0o777),
        ))?;
        if m.is_dir() {
            sync_dir(&dest)?;
        } else {
            io(io(File::open(&dest))?.sync_all())?;
        }
    }
    Ok(())
}
pub fn remove_home(root: &Path, home: &Path, uid: u32) -> Result<()> {
    let path = home_path(root, home)?;
    let m = io(fs::symlink_metadata(&path))?;
    if !m.is_dir() || m.uid() != uid {
        return Err("home is not a directory owned by the account".into());
    }
    // Freeze the directory against the deleted user before traversing it.
    io(std::os::unix::fs::chown(
        &path,
        Some(owner()),
        Some(group_owner()),
    ))?;
    io(fs::set_permissions(
        &path,
        fs::Permissions::from_mode(0o700),
    ))?;
    io(fs::remove_dir_all(&path))?;
    sync_dir(path.parent().ok_or("home has no parent")?)
}

/// Append a bounded audit record, omitting passwords and hashes. Site-specific
/// target names are runtime data only. The file is created by layout at 0640.
pub fn audit(root: &Path, program: &str, target: &str, success: bool) -> Result<()> {
    let user = bu_sys::user_ids().0.to_string();
    log(
        root,
        &crate::session::Record {
            program,
            user: &user,
            target,
            tty: "-",
            refused: (!success).then_some("operation"),
            cmd: "",
        },
    )
}

/// Append `record` to `/var/log/auth.log` (fsynced) and send it to the
/// root-only `/dev/kmsg` audit sink. Each field keeps only printable ASCII
/// without `=`, so a record stays one line that cannot forge another field.
pub fn log(root: &Path, record: &crate::session::Record<'_>) -> Result<()> {
    let path = root.join("var/log/auth.log");
    let m = io(fs::symlink_metadata(&path))?;
    if !m.is_file() || m.uid() != owner() || m.mode() & 0o7777 != 0o640 {
        return Err("unsafe auth log".into());
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let days = now / 86400;
    // Gregorian civil date from elapsed days, using 400-year eras.
    let z = days as i64 + 719468;
    let era = z / 146097;
    let doe = z % 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let mut y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let month = mp + if mp < 10 { 3 } else { -9 };
    y += i64::from(month <= 2);
    let word = |s: &str, n: usize| -> String {
        let w: String = s
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || "_-/.:".contains(*c))
            .take(n)
            .collect();
        if w.is_empty() { "-".into() } else { w }
    };
    let cmd: String = record
        .cmd
        .chars()
        .map(|c| if c.is_ascii_graphic() && c != '=' { c } else { ' ' })
        .take(256)
        .collect();
    let result = match record.refused {
        None => "ok".to_string(),
        Some(reason) => format!("refused:{}", word(reason, 48)),
    };
    let line = format!(
        "{y:04}-{month:02}-{d:02}T{:02}:{:02}:{:02}Z {}[{}] user={} target={} tty={} result={} cmd={}\n",
        now % 86400 / 3600,
        now % 3600 / 60,
        now % 60,
        word(record.program, 32),
        std::process::id(),
        word(record.user, 64),
        word(record.target, 64),
        word(record.tty, 16),
        result,
        cmd.trim_end()
    );
    let mut f = io(OpenOptions::new().append(true).open(&path))?;
    io(f.write_all(line.as_bytes()))?;
    io(f.sync_all())?;
    let mut kmsg = io(OpenOptions::new().write(true).open(root.join("dev/kmsg")))?;
    io(kmsg.write_all(line.as_bytes()))
}

/// Add required factory system entries through the same lock and publication
/// protocol as the tools. Existing lines, including disabled ones, win.
pub fn reconcile_system(root: &Path, checkpoint: &mut dyn FnMut() -> Result<()>) -> Result<()> {
    let _lock = Lock::acquire(root)?;
    // Shadow first for new entries, just as useradd; this also seeds an absent
    // database before the general factory reconciler handles ordinary defaults.
    for (name, mode) in [("shadow", 0o600), ("group", 0o644), ("passwd", 0o644)] {
        let factory = root.join("usr/share/factory/etc").join(name);
        if !factory.exists() {
            continue;
        }
        let incoming = io(fs::read_to_string(&factory))?;
        let path = root.join("etc").join(name);
        let present = match fs::symlink_metadata(&path) {
            Ok(_) if name == "passwd" => Some(read_bytes(root, name, mode)?),
            Ok(_) => Some(read_file(root, name, mode)?.into_bytes()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.to_string()),
        };
        let mut merged = present.clone().unwrap_or_default();
        for line in incoming.lines() {
            let valid = match name {
                "passwd" => parse::Passwd::parse(line.as_bytes()).is_some(),
                "group" => parse::Group::parse(line.as_bytes()).is_some(),
                _ => parse::Shadow::parse(line.as_bytes()).is_some(),
            };
            if !valid {
                return Err(format!("invalid factory {name} entry"));
            }
            // Existing display names may contain arbitrary non-UTF-8 bytes.
            let key = line_name(line).as_bytes();
            if !merged
                .split(|&b| b == b'\n')
                .any(|old| old.split(|&b| b == b':').next() == Some(key))
            {
                if !merged.is_empty() && !merged.ends_with(b"\n") {
                    merged.push(b'\n');
                }
                merged.extend_from_slice(line.as_bytes());
                merged.push(b'\n');
            }
        }
        if present.as_ref() != Some(&merged) {
            replace(root, name, &merged, mode, checkpoint)?;
        }
    }
    Ok(())
}
