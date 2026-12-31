//! Reconcile generation defaults with shared /etc, using content hashes rather
//! than timestamps. Written from the generation protocol and POSIX rename rules.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use crate::{accounts::policy, crypto::sha256::sha256};

const RECORD: &str = ".breenix-factory";
/// Names the folders of the layout table that [`correct`] has had its one look at, a line for each.
const FOLDERS: &str = "etc/.breenix-folders";
const SERVICES: &str = "breenix/services";
/// The zone of a machine without /etc/localtime (breengel::local_time).
const ZONE: &str = "desktop-zone";
/// The rules of pam.d(5). login(1), su(1), sudo(8), and cron(8) go by them once the folder is there, and then a file that
/// is missing in it keeps everybody out. The other file has the rules of a system without the folder.
/// The `rule` rows of layout.tsv name the files that an image has there.
const RULES: &str = "pam.d";
const LAYOUT: &str = include_str!("layout.tsv");
const RULES_FILE: &str = "pam.conf";
/// The settings of sshd, under the root, and what an image has there.
const SSHD: &str = "etc/ssh/sshd_config";
const SSHD_DEFAULT: &[u8] = include_bytes!("ssh/sshd_config");
/// Where a paired flash's trial keeps the /etc changes it would make until
/// its pair commits (docs/metal/paired-generations.md section 5). Init's boot
/// work empties /run (`clear_volatile`), so a rollback finds /etc as CURRENT
/// left it.
pub const STAGE: &str = "/run/breenix/etc";
/// Written by a trial whose kept configuration names a program its image
/// lacks; `persistent-install paired verify --booted` then refuses the trial.
pub const REFUSED: &str = "/run/breenix/etc-refused";

/// What a reconciliation changed that its caller reports.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Files kept as local edits, each with a `.factory` sibling beside it.
    pub conflicts: Vec<String>,
    /// Factory account rows added back to the live account files, as
    /// `FILE NAME` (for example `passwd greeter`).
    pub restored: Vec<String>,
    /// Stanzas of a kept service table whose program this image lacks, as
    /// `/etc/breenix/services [NAME] PROGRAM`. A trial with any does not commit.
    pub missing: Vec<String>,
    /// The system's folders that got the owner and mode of the layout table again ([`complete`]).
    pub corrected: Vec<String>,
    /// What the image's rules of logins lack, so that none of them were used ([`rules`]).
    pub rules: Option<String>,
    /// This boot is an uncommitted trial: the changes went to [`STAGE`].
    pub staged: bool,
}

impl Report {
    /// The console lines for kept files, staging and missing programs.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        if self.staged {
            lines.push(format!("[etc-reconcile] trial: /etc changes staged in {STAGE} until the pair commits"));
        }
        let sibling = if self.staged { "staged its .factory sibling" } else { "wrote .factory sibling" };
        lines.extend(self.conflicts.iter().map(|name| format!("[etc-reconcile] kept local /etc/{name}; {sibling}")));
        lines.extend(self.rules.iter().map(|why| format!("[etc-reconcile] /usr/share/factory/etc/{RULES} is not whole ({why}); /etc/{RULES} stays as it is")));
        let outcome = if self.staged { "; this trial will not commit" } else { "" };
        lines.extend(self.corrected.iter().map(|folder| format!("[etc-reconcile] {folder}")));
        lines.extend(self.missing.iter().map(|line| format!("[etc-reconcile] {line}: this image has no such program{outcome}")));
        lines
    }

    /// The one console line init and etc-reconcile print when account rows
    /// were restored. scripts/suite-verdict.py requires it from a
    /// password-groundwork boot, so a change here changes that check.
    pub fn restored_line(&self) -> Option<String> {
        (!self.restored.is_empty())
            .then(|| format!("[etc-reconcile] restored factory account rows: {}", self.restored.join(", ")))
    }
}
type Result<T> = std::result::Result<T, String>;

fn io<T>(result: std::io::Result<T>, path: &Path) -> Result<T> {
    result.map_err(|e| format!("{}: {}", path.display(), e))
}
fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{}: {}", path.display(), e)),
    }
}
fn digest(bytes: &[u8]) -> String {
    sha256(bytes).iter().map(|b| format!("{:02x}", b)).collect()
}
fn sync(path: &Path) -> Result<()> { io(File::open(path).and_then(|f| f.sync_all()), path) }
/// The largest default. A larger file in /etc is a local edit.
const MAX_DEFAULT: u64 = 1024 * 1024;
fn regular(path: &Path) -> Result<Vec<u8>> {
    let meta = io(fs::symlink_metadata(path), path)?;
    if !meta.is_file() || meta.len() > MAX_DEFAULT {
        return Err(format!("{}: expected a bounded regular factory file", path.display()));
    }
    io(fs::read(path), path)
}
/// The mode that marks a default as a symbolic link, whose bytes are where it leads.
/// The image's /etc/localtime is one.
const LINK: u32 = 0o120000;
/// A default or a file in /etc: its bytes and permissions, or a link's target and [`LINK`].
/// None for any other kind, and for a file larger than any default.
fn read_kind(path: &Path) -> Result<Option<(Vec<u8>, u32)>> {
    use std::os::unix::ffi::OsStringExt;
    let meta = io(fs::symlink_metadata(path), path)?;
    if meta.file_type().is_symlink() {
        return Ok(Some((io(fs::read_link(path), path)?.into_os_string().into_vec(), LINK)));
    }
    if !meta.is_file() || meta.len() > MAX_DEFAULT { return Ok(None); }
    Ok(Some((regular(path)?, meta.mode() & 0o7777)))
}
/// What the record holds for a default. A link and a file with its target as text differ.
fn fingerprint(bytes: &[u8], mode: u32) -> String {
    if mode == LINK { digest(&[b"link\0", bytes].concat()) } else { digest(bytes) }
}
// Exact v1 image defaults establish provenance before the first v2 record.
// Unknown or locally edited bytes still receive a .factory sibling.
fn legacy_default(name: &str) -> Option<&'static [u8]> {
    match name {
        "bshrc" => Some(include_bytes!("legacy_etc/bshrc")),
        "hotkeys.conf" => Some(include_bytes!("legacy_etc/hotkeys.conf")),
        _ => None,
    }
}
/// Whether an image installed exactly these bytes as `name` before the record
/// could say so: the v1 defaults above, or a row of legacy_etc/shipped.
fn shipped(name: &str, bytes: &[u8], hash: &str) -> bool {
    legacy_default(name) == Some(bytes)
        || include_str!("legacy_etc/shipped").lines().filter(|line| !line.starts_with('#'))
            .any(|line| line.split('\t').take(2).eq([hash, name]))
}
/// What tells a file in /etc from what may take its place there: its fingerprint, or, for what is no default, its inode.
fn looked_at(path: &Path) -> Result<String> {
    if let Some((bytes, mode)) = read_kind(path)? { return Ok(fingerprint(&bytes, mode)); }
    Ok(format!("inode {}", io(fs::symlink_metadata(path), path)?.ino()))
}
/// renameat2(2) with RENAME_EXCHANGE: each of two names takes the other's file, in one step.
#[cfg(target_os = "breenix")]
fn exchange(one: &Path, other: &Path) -> std::io::Result<()> {
    use crate::syscall::{nr, raw};
    use std::os::unix::ffi::OsStrExt;
    const AT_FDCWD: u64 = -100i64 as u64;
    const RENAME_EXCHANGE: u64 = 2;
    let one = std::ffi::CString::new(one.as_os_str().as_bytes())?;
    let other = std::ffi::CString::new(other.as_os_str().as_bytes())?;
    // SAFETY: both strings end in a null and outlive the call, which only reads them.
    let result = unsafe {
        raw::syscall5(nr::RENAMEAT2, AT_FDCWD, one.as_ptr() as u64, AT_FDCWD, other.as_ptr() as u64, RENAME_EXCHANGE)
    } as i64;
    if result < 0 { Err(std::io::Error::from_raw_os_error(-result as i32)) } else { Ok(()) }
}
/// The host tests' stand-in, in three steps; those tests save a file only between two operations.
#[cfg(not(target_os = "breenix"))]
fn exchange(one: &Path, other: &Path) -> std::io::Result<()> {
    let aside = one.with_extension("aside");
    fs::rename(other, &aside)?;
    fs::rename(one, other)?;
    fs::rename(aside, one)
}
fn machine_owned(name: &str) -> bool {
    matches!(name, "passwd" | "group" | "shadow" | "sudo.policy" | "sudoers" | "login.defs" | "subuid" | "subgid"
        | "hostname" | "fstab" | "localtime" | "resolv.conf" | "network/interfaces" | "nginx/nginx.conf")
        || name.starts_with("ssh/")
        || name.starts_with("sudoers.d/")
}

fn walk(path: &Path, prefix: &str, files: &mut BTreeMap<String, (Vec<u8>, u32)>) -> Result<()> {
    for entry in io(fs::read_dir(path), path)? {
        let entry = io(entry, path)?;
        let name = entry.file_name().into_string().map_err(|_| "non-text factory name")?;
        if name.contains(['\n', '\t', '\r']) || name == RECORD || name.ends_with(".factory") {
            return Err("reserved factory name".into());
        }
        let relative = if prefix.is_empty() { name } else { format!("{}/{}", prefix, name) };
        let child = entry.path();
        let meta = io(fs::symlink_metadata(&child), &child)?;
        if meta.is_dir() {
            let read = walk(&child, &relative, files);
            // Rules that cannot be read are missing ones ([`rules`]), and hold up nothing else.
            if relative == RULES && read.is_err() { files.retain(|name, _| !is_rule(name)); } else { read?; }
        }
        else {
            let default = read_kind(&child)?.ok_or_else(|| format!("{}: expected a bounded factory file or link", child.display()))?;
            files.insert(relative, default);
        }
    }
    Ok(())
}

fn is_rule(name: &str) -> bool { Path::new(name).starts_with(RULES) }

/// The files of pam.d(5) that one of them includes.
fn included(rules: &[u8]) -> Vec<String> {
    String::from_utf8_lossy(rules).lines().filter_map(|line| match line.split_whitespace().collect::<Vec<_>>()[..] {
        ["@include", name, ..] | [_, "include" | "substack", name, ..] => Some(name.to_string()),
        _ => None,
    }).collect()
}

/// The names of the default rules, each one after those that it includes, so that a machine that stops between two of
/// them has no file that includes a missing one. An update that stopped half-way leaves defaults that are not whole,
/// and rules made from those would keep everybody out. The error says what they lack.
fn rules(files: &BTreeMap<String, (Vec<u8>, u32)>) -> Result<Vec<String>> {
    let mut left: BTreeMap<_, _> = files.iter().filter(|(name, _)| is_rule(name))
        .map(|(name, (bytes, _))| (name.clone(), included(bytes))).collect();
    let row = |name: &str| format!("{RULES}/{name}");
    let shipped = LAYOUT.lines().filter_map(|line| line.strip_prefix("rule ")).map(str::to_string);
    for name in shipped.chain(left.values().flatten().cloned()) {
        if !files.get(&row(&name)).is_some_and(|(bytes, mode)| !bytes.is_empty() && *mode != LINK) { return Err(format!("no {name}")); }
    }
    let mut order = Vec::new();
    while !left.is_empty() {
        let ready: Vec<_> = left.iter().filter(|(_, names)| names.iter().all(|name| order.contains(&row(name))))
            .map(|(name, _)| name.clone()).collect();
        if ready.is_empty() { return Err("files that include each other".into()); }
        left.retain(|name, _| !ready.contains(name));
        order.extend(ready);
    }
    Ok(order)
}

/// Operation boundaries are exposed to the installer host fault tests. The
/// durable old record remains until the operations succeed. A retry also
/// recognizes new bytes already installed before an interruption.
struct Writer<'a>(&'a mut dyn FnMut() -> Result<()>);
impl Writer<'_> {
    fn change<T>(&mut self, operation: impl FnOnce() -> Result<T>) -> Result<T> {
        (self.0)()?;
        let result = operation()?;
        (self.0)()?;
        Ok(result)
    }
    /// `name` under `root`, refusing a parent that is not a real directory.
    /// Missing parents are made when `create`; otherwise the path is returned
    /// as it is, and no file exists there.
    fn parents(&mut self, root: &Path, name: &str, create: bool) -> Result<PathBuf> {
        let mut path = root.to_path_buf();
        let parts: Vec<_> = Path::new(name).components().collect();
        if parts.iter().any(|p| !matches!(p, Component::Normal(_))) { return Err("unsafe factory path".into()); }
        for part in &parts[..parts.len().saturating_sub(1)] {
            path.push(part.as_os_str());
            if !exists(&path)? {
                if !create { break; }
                self.change(|| io(fs::create_dir(&path), &path))?;
                self.change(|| io(fs::set_permissions(&path, fs::Permissions::from_mode(0o755)), &path))?;
                self.change(|| sync(path.parent().unwrap()))?;
            }
            if !io(fs::symlink_metadata(&path), &path)?.is_dir() { return Err("factory parent is not a directory".into()); }
        }
        Ok(root.join(name))
    }
    /// A complete, synced copy of `bytes` at a scratch name beside `path`
    /// that this call creates with O_EXCL, or the link that `mode` asks for. A name
    /// already taken is left alone.
    fn scratch(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<PathBuf> {
        let leaf = path.file_name().unwrap().to_string_lossy();
        for n in 0..64 {
            let scratch = path.with_file_name(if n == 0 { format!(".{leaf}.reconcile-new") } else { format!(".{leaf}.reconcile-new.{n}") });
            if mode == LINK {
                use std::os::unix::ffi::OsStrExt;
                let target = Path::new(std::ffi::OsStr::from_bytes(bytes));
                match self.change(|| Ok(std::os::unix::fs::symlink(target, &scratch)))? {
                    Ok(()) => return Ok(scratch),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return io(Err(e), &scratch),
                }
            }
            let mut file = match self.change(|| Ok(OpenOptions::new().write(true).create_new(true).mode(0o600).open(&scratch)))? {
                Ok(file) => file,
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return io(Err(e), &scratch),
            };
            let filled = self.change(|| io(file.write_all(bytes), &scratch))
                .and_then(|_| self.change(|| io(file.set_permissions(fs::Permissions::from_mode(mode)), &scratch)))
                .and_then(|_| self.change(|| io(file.sync_all(), &scratch)));
            // This call made the name, so an incomplete copy goes again.
            if filled.is_err() { let _ = fs::remove_file(&scratch); }
            return filled.map(|_| scratch);
        }
        Err(format!("{}: no free scratch name", path.display()))
    }
    /// Make the folder `name` of /etc with all of its defaults in one step, unless it is there.
    fn folder(&mut self, etc: &Path, name: &str, files: &BTreeMap<String, (Vec<u8>, u32)>) -> Result<()> {
        let path = etc.join(name);
        let defaults: Vec<_> = files.iter().filter_map(|(file, default)| Some((file.strip_prefix(name)?.strip_prefix('/')?, default))).collect();
        if defaults.is_empty() || exists(&path)? { return Ok(()); }
        // A run that was interrupted leaves this name, which is this code's alone.
        let scratch = etc.join(format!(".{name}.reconcile-new"));
        if exists(&scratch)? { self.change(|| io(fs::remove_dir_all(&scratch), &scratch))?; }
        self.change(|| io(fs::create_dir(&scratch), &scratch))?;
        self.change(|| io(fs::set_permissions(&scratch, fs::Permissions::from_mode(0o755)), &scratch))?;
        for (file, (bytes, mode)) in defaults {
            let file = self.parents(&scratch, file, true)?;
            self.write(&file, bytes, *mode)?;
        }
        self.change(|| io(fs::rename(&scratch, &path), &path))?;
        self.change(|| sync(etc))
    }
    /// Put `bytes` at `path`, replacing what is there.
    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
        let scratch = self.scratch(path, bytes, mode)?;
        let moved = self.change(|| io(fs::rename(&scratch, path), path));
        if moved.is_err() { let _ = fs::remove_file(&scratch); }
        moved?;
        self.change(|| sync(path.parent().unwrap()))
    }
    /// Put `bytes` at `path` in place of the file that [`looked_at`] knew as `known`. Whatever else
    /// somebody has saved there by then goes back, and the answer is false.
    fn replace(&mut self, path: &Path, bytes: &[u8], mode: u32, known: &str) -> Result<bool> {
        let scratch = self.scratch(path, bytes, mode)?;
        let ours = fingerprint(bytes, mode);
        // Each turn puts `put` at the path, and `known` is what should come out for it.
        let (mut put, mut known, mut replaced) = (ours.clone(), known.to_string(), true);
        let turned = loop {
            match self.change(|| Ok(exchange(&scratch, path))) {
                Ok(Ok(())) => {}
                // An editor can move the old file away before it writes the new one.
                Ok(Err(e)) if replaced && e.kind() == std::io::ErrorKind::NotFound => { replaced = false; break Ok(()); }
                Ok(Err(e)) => break io(Err(e), path),
                Err(why) => break Err(why),
            }
            let came = match looked_at(&scratch) { Ok(came) => came, Err(why) => break Err(why) };
            if came == known { break Ok(()); }
            // Newer than what is there now, so it goes back, and that should come out.
            replaced = false;
            known = std::mem::replace(&mut put, came);
        };
        // After an error this can be the one copy of what somebody saved.
        if turned.is_ok() || looked_at(&scratch).is_ok_and(|held| held == ours) {
            self.change(|| io(fs::remove_file(&scratch), &scratch))?;
        }
        turned.map_err(|why| if exists(&scratch).unwrap_or(true) { format!("{why}; see {}", scratch.display()) } else { why })?;
        self.change(|| sync(path.parent().unwrap()))?;
        Ok(replaced)
    }
    /// Put `bytes` at `path` only if the name is free: a hard link, which
    /// fails on an occupied name. Returns whether `path` now holds them.
    fn create(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<bool> {
        let scratch = self.scratch(path, bytes, mode)?;
        let linked = self.change(|| Ok(fs::hard_link(&scratch, path)));
        // The link, if made, keeps the bytes; the scratch name was this call's.
        let _ = fs::remove_file(&scratch);
        match linked? {
            Ok(()) => { self.change(|| sync(path.parent().unwrap()))?; Ok(true) }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => io(Err(e), path),
        }
    }
    /// Write the factory default for a kept file `name` beside it: at
    /// `name.factory`, or `name.factory.N` when that name holds something
    /// else. A sibling holding the previous recorded default is this code's
    /// output and takes the new one; any other occupant stays.
    fn sibling(&mut self, dir: &Path, name: &str, bytes: &[u8], mode: u32, recorded: Option<&String>) -> Result<()> {
        for n in 0..100 {
            let path = dir.join(if n == 0 { format!("{name}.factory") } else { format!("{name}.factory.{n}") });
            if !exists(&path)? {
                if self.create(&path, bytes, mode)? { return Ok(()); }
                continue;
            }
            let Some((occupant, kind)) = read_kind(&path)? else { continue };
            let occupant = fingerprint(&occupant, kind);
            if occupant == fingerprint(bytes, mode) { return Ok(()); }
            if recorded == Some(&occupant) && self.replace(&path, bytes, mode, &occupant)? { return Ok(()); }
        }
        Err(format!("{}: no free .factory name", dir.join(name).display()))
    }
}

fn parse_record(bytes: &[u8]) -> Result<(String, BTreeMap<String, String>)> {
    let text = std::str::from_utf8(bytes).map_err(|_| "factory record is not text")?;
    let mut lines = text.lines();
    if lines.next() != Some("BREENIX-ETC 1") { return Err("invalid factory record".into()); }
    let generation = lines.next().ok_or("factory record has no generation")?.to_string();
    let mut hashes = BTreeMap::new();
    for line in lines {
        let (hash, name) = line.split_once('\t').ok_or("invalid factory record row")?;
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) || name.is_empty()
            || Path::new(name).components().any(|p| !matches!(p, Component::Normal(_)))
            || hashes.insert(name.into(), hash.into()).is_some() {
            return Err("invalid factory record row".into());
        }
    }
    Ok((generation, hashes))
}

/// An old policy that cannot be read must not hold up the rest of `/etc`.
fn migrate_sudo_policy(root: &Path) -> Result<()> {
    if policy::unusable(root).is_some() { return Ok(()); }
    policy::migrate(root)
}

pub fn reconcile(root: &Path, generation: &str, checkpoint: &mut dyn FnMut() -> Result<()>) -> Result<Report> {
    reconcile_root(root, generation, true, None, checkpoint)
}

/// `accounts` restores missing factory account rows. A writable persistent
/// root's account databases are the machine's, so its boots pass false.
/// With a `stage`, /etc is only read: what this run would write goes under
/// the stage instead, and the record is not written.
///
/// Nothing is removed from /etc. A file whose default this image does not have stays, and so does its
/// row in the record, so that a default which comes back finds it unchanged.
fn reconcile_root(root: &Path, generation: &str, accounts: bool, stage: Option<&Path>,
                  checkpoint: &mut dyn FnMut() -> Result<()>) -> Result<Report> {
    let factory = root.join("usr/share/factory/etc");
    let etc = root.join("etc");
    let out = stage.unwrap_or(&etc);
    let record = etc.join(RECORD);
    // A record that cannot be read is no record: decide as on a first boot.
    let previous = if exists(&record)? { regular(&record).and_then(|bytes| parse_record(&bytes)).unwrap_or_default() }
        else { Default::default() };
    let mut files = BTreeMap::new();
    walk(&factory, "", &mut files)?;
    let (order, lacking) = match rules(&files) {
        Ok(order) => (order, None),
        Err(why) => (Vec::new(), exists(&factory.join(RULES))?.then_some(why)),
    };
    // As if this image had none. What the record says of them stays too, for the next run.
    if order.is_empty() { files.retain(|name, _| !is_rule(name)); }
    let restored = if accounts { crate::accounts::reconcile_system(root, checkpoint)? } else { Vec::new() };
    // Before the factory default could take the place of a local policy.
    migrate_sudo_policy(root)?;
    let mut writer = Writer(checkpoint);
    let mut conflicts = Vec::new();
    // Who has all rules in the one file would lose them to the folder.
    let has_rules_file = !exists(&etc.join(RULES))? && exists(&etc.join(RULES_FILE))?;
    // The rules come last, because they go by other files: without securetty(5) they let root in on every terminal.
    for name in files.keys().filter(|name| !is_rule(name)).chain(&order) {
        let (bytes, mode) = &files[name];
        if is_rule(name) {
            if has_rules_file { continue; }
            if stage.is_none() { writer.folder(&etc, RULES, &files)?; }
        }
        // This image's default was already decided on. A program update can
        // bring a new default into the same generation; that one was not.
        if previous.0 == generation && !machine_owned(name)
            && previous.1.get(name) == Some(&fingerprint(bytes, *mode)) { continue; }
        let path = writer.parents(&etc, name, stage.is_none())?;
        if matches!(name.as_str(), "passwd" | "group" | "shadow") { continue; }
        // The default could grant what the waiting policy does not.
        if name == "sudoers" && policy::unusable(root).is_some() { continue; }
        // Without /etc/localtime the zone is the one in /etc/desktop-zone, and a machine has another
        // there than the image because somebody chose it.
        if name == "localtime" && read_kind(&etc.join(ZONE))?.is_some_and(|zone| files.get(ZONE) != Some(&zone)) { continue; }
        let target = |writer: &mut Writer| writer.parents(out, name, true);
        if !exists(&path)? {
            // Who removes this list keeps everybody but root from at(1). Its return would let them in again.
            if name == "at.deny" && previous.1.contains_key(name) { continue; }
            let target = target(&mut writer)?;
            // One that somebody makes meanwhile is a local file as any other.
            if writer.create(&target, bytes, *mode)? { continue; }
        }
        if machine_owned(name) { continue; }
        // A symlink that was not a default, or another kind, is a local edit. Do not follow it.
        let existing = read_kind(&path)?;
        let hash = existing.as_ref().map(|(bytes, mode)| fingerprint(bytes, *mode));
        if hash.as_deref() == Some(fingerprint(bytes, *mode).as_str()) { continue; }
        // The record's row is the file's baseline. Shipped history speaks
        // only for a file the record does not list.
        let unchanged = match (existing.as_ref().zip(hash.as_deref()), previous.1.get(name)) {
            (Some((_, hash)), Some(recorded)) => hash == recorded,
            (Some(((existing, _), hash)), None) => shipped(name, existing, hash),
            (None, _) => false,
        };
        let target = target(&mut writer)?;
        if let Some(known) = hash.filter(|_| unchanged) {
            // A stage is new, and nobody else writes there.
            if stage.is_some() { writer.write(&target, bytes, *mode)?; continue; }
            if writer.replace(&target, bytes, *mode, &known)? { continue; }
        }
        let leaf = target.file_name().unwrap().to_string_lossy().into_owned();
        writer.sibling(target.parent().unwrap(), &leaf, bytes, *mode, previous.1.get(name))?;
        conflicts.push(name.clone());
    }
    let missing = if conflicts.iter().any(|name| name == SERVICES) { missing_programs(root, &path_text(&etc.join(SERVICES))) } else { Vec::new() };
    if stage.is_some() { return Ok(Report { conflicts, restored, missing, corrected: Vec::new(), rules: lacking, staged: true }); }
    let mut rows = previous.1;
    rows.retain(|name, _| !files.contains_key(name) && fs::symlink_metadata(etc.join(name)).is_ok());
    rows.extend(files.iter().map(|(name, (bytes, mode))| (name.clone(), fingerprint(bytes, *mode))));
    let mut text = format!("BREENIX-ETC 1\n{}\n", generation);
    for (name, hash) in &rows { text.push_str(&format!("{hash}\t{name}\n")); }
    if previous.0 != generation || !exists(&record)? || regular(&record).ok().as_deref() != Some(text.as_bytes()) {
        writer.write(&record, text.as_bytes(), 0o600)?;
    }
    Ok(Report { conflicts, restored, missing, corrected: Vec::new(), rules: lacking, staged: false })
}

fn path_text(path: &Path) -> String { fs::read_to_string(path).unwrap_or_default() }

/// The stanzas of a kept service `table` whose program is not in this image.
fn missing_programs(root: &Path, table: &str) -> Vec<String> {
    let (mut services, mut problems) = (Vec::new(), Vec::new());
    crate::services::parse_into(table, crate::services::TABLE, &mut services, &mut problems);
    services.iter()
        .filter(|service| !root.join(service.command[0].trim_start_matches('/')).is_file())
        .map(|service| format!("{} [{}] {}", crate::services::TABLE, service.name, service.command[0]))
        .collect()
}

/// Run before any service (also when a suite is PID 1). Only the selected
/// generation's factory tree is used; boot-host staging remains outside it.
fn clear_volatile(root: &Path) -> Result<()> {
    for name in ["tmp", "run"] {
        let path = root.join(name);
        if !io(fs::symlink_metadata(&path), &path)?.is_dir() { return Err("volatile path is not a directory".into()); }
        for entry in io(fs::read_dir(&path), &path)? {
            let entry = io(entry, &path)?;
            let path = entry.path();
            if io(fs::symlink_metadata(&path), &path)?.is_dir() { io(fs::remove_dir_all(&path), &path)?; }
            else { io(fs::remove_file(&path), &path)?; }
        }
        sync(&path)?;
    }
    Ok(())
}

/// Apply the layout table's `home` rows. A row whose account the image lacks is skipped.
fn link_home_commands(root: &Path, layout: &str) -> Result<()> {
    for line in layout.lines() {
        let row: Vec<_> = line.split_whitespace().collect();
        let ["home", source, directory, uid] = row[..] else { continue };
        let uid = uid.parse().map_err(|_| "invalid layout user")?;
        let Some(account) = crate::accounts::session::account_by_uid(root, uid) else { continue };
        let home = root.join(account.home.trim_start_matches('/'));
        link_commands(&root.join(source), &Path::new("/").join(source), &home, directory, (uid, account.gid))?;
    }
    Ok(())
}

/// Link each executable in `source`, under the name it has at `target`, into `directory`
/// in `home`. A name that is already there stays as it is. Root does this in a directory
/// that the user controls, so it goes only into real directories that the user owns.
fn link_commands(source: &Path, target: &Path, home: &Path, directory: &str, owner: (u32, u32)) -> Result<()> {
    let owned = |path: &Path| -> Result<bool> {
        Ok(exists(path)? && {
            let meta = io(fs::symlink_metadata(path), path)?;
            meta.is_dir() && meta.uid() == owner.0
        })
    };
    if !exists(source)? || !owned(home)? { return Ok(()); }
    let directory = home.join(directory);
    if !exists(&directory)? {
        io(fs::create_dir(&directory), &directory)?;
        io(fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)), &directory)?;
        io(std::os::unix::fs::lchown(&directory, Some(owner.0), Some(owner.1)), &directory)?;
    }
    if !owned(&directory)? { return Ok(()); }
    for entry in io(fs::read_dir(source), source)? {
        let entry = io(entry, source)?;
        let meta = io(entry.metadata(), &entry.path())?;
        let link = directory.join(entry.file_name());
        if !meta.is_file() || meta.mode() & 0o111 == 0 || exists(&link)? { continue; }
        io(std::os::unix::fs::symlink(target.join(entry.file_name()), &link), &link)?;
        io(std::os::unix::fs::lchown(&link, Some(owner.0), Some(owner.1)), &link)?;
    }
    Ok(())
}

/// The booted root's name when `/` is a writable persistent BreenFS root.
fn persistent_root(root: &Path) -> Option<String> {
    fs::read_to_string(root.join("proc/mounts")).ok()?.lines().find_map(|line| {
        let fields: Vec<_> = line.split_ascii_whitespace().collect();
        (fields.len() >= 4 && fields[0].starts_with("gen-") && fields[1..3] == ["/", "breenfs"]
            && fields[3].split(',').next() == Some("rw")).then(|| fields[0].to_string())
    })
}

/// Whether this boot is a paired flash's uncommitted trial: the flash
/// manifest in /root/.breenix-flash names the booted root, and the
/// `committed` receipt does not carry its token. The boot manager boots that
/// root after a durable receipt only as the promoted pair. A manifest that
/// cannot be read counts as a trial, so /etc does not change on a guess.
fn trial(root: &Path, booted: &str) -> bool {
    let flash = root.join("root/.breenix-flash");
    let manifest = match fs::read(flash.join("manifest")) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return false,
        Err(_) => return true,
    };
    let text = String::from_utf8_lossy(&manifest);
    let token = match text.lines().collect::<Vec<_>>()[..] {
        ["BREENIX-FLASH 2", token, _, _, _, _, generation] if generation == booted => token,
        _ => return false,
    };
    fs::read(flash.join("committed")).ok().as_deref() != Some(format!("{token}\n").as_bytes())
}

/// Give a machine without settings for sshd the image's: sshd allows passwords, and root with a key,
/// where no file says no. One that is there stays. A trial writes it to /etc too, because sshd reads no
/// stage, and with this file the sshd of CURRENT lets nobody in whom it kept out before.
pub fn sshd_settings(root: &Path) -> Result<()> {
    if exists(&root.join(SSHD))? { return Ok(()); }
    let mut checkpoint = || Ok(());
    let mut writer = Writer(&mut checkpoint);
    let path = writer.parents(root, SSHD, true)?;
    writer.create(&path, SSHD_DEFAULT, 0o644).map(drop)
}

/// Make each directory, log, and link of the layout table that the machine lacks: what is in /run,
/// which starts empty, and what an older image did not have. What is there stays as it is. The
/// reconciliation brings the files and links of /etc, and [`complete`] its directories.
fn add_missing(root: &Path, layout: &str) -> Result<()> {
    add(root, layout.lines().filter(|line| !of_etc(line)))
}

/// Give the machine the groups of the layout table that it lacks, and the directories of /etc and /var:
/// a program that a sync brings needs them before the next start. Correct, once, those that nobody gave
/// their rights ([`correct`]), and return a line for each. Not for a trial.
pub fn complete(root: &Path, layout: &str) -> Result<Vec<String>> {
    let folders = || layout.lines().filter(|line| of_administrator(line));
    add(root, folders())?;
    let corrected = correct_new(root, folders())?;
    let mut groups = Vec::new();
    for line in layout.lines().filter_map(|line| line.strip_prefix("group ")) {
        let (name, gid) = line.split_once(' ').ok_or("invalid layout group")?;
        groups.push((name, gid.parse().map_err(|_| "invalid layout group")?));
    }
    if !groups.is_empty() { crate::accounts::system_groups(root, &groups)?; }
    Ok(corrected)
}

/// Correct each folder once in the life of a machine. After that it is the administrator's, whatever its mode.
fn correct_new<'a>(root: &Path, folders: impl Iterator<Item = &'a str>) -> Result<Vec<String>> {
    let path = root.join(FOLDERS);
    let mut seen = if exists(&path)? { String::from_utf8(regular(&path)?).map_err(|_| format!("{}: not text", path.display()))? }
        else { String::new() };
    let mut new = Vec::new();
    for line in folders {
        let Some(name) = line.split_whitespace().nth(1) else { continue };
        if seen.lines().any(|known| known == name) { continue; }
        seen.push_str(&format!("{name}\n"));
        new.push(line);
    }
    if new.is_empty() { return Ok(Vec::new()); }
    // First, so that no start that ends in between has a second one look again.
    Writer(&mut || Ok(())).write(&path, seen.as_bytes(), 0o600)?;
    let mut corrected = Vec::new();
    for line in new { corrected.extend(correct(root, line)?); }
    Ok(corrected)
}

/// A folder for more than root has a group of its own, or a set-group-ID or sticky bit. If it is there as
/// mkdir(1) leaves one for root, with root's group and without those bits, then nobody has given it rights,
/// and it gets those of the table. Who makes one with a group of its own private with chmod(1) does not
/// change that group. One whose group is root's could be private on purpose, and stays if it is.
fn correct(root: &Path, line: &str) -> Result<Option<String>> {
    let row: Vec<_> = line.split_whitespace().collect();
    let [_, name, mode, uid, gid] = row[..] else { return Ok(None) };
    let mode = u32::from_str_radix(mode, 8).map_err(|_| "invalid layout mode")?;
    let id = |text: &str| text.parse::<u32>().map_err(|_| "invalid layout owner");
    let (uid, gid) = (id(uid)?, id(gid)?);
    let path = root.join(name);
    let (there, top) = (io(fs::symlink_metadata(&path), &path)?, io(fs::metadata(root), root)?);
    let plain = (there.uid(), there.gid()) == (top.uid(), top.gid()) && match there.mode() & 0o7777 {
        0o755 => gid != top.gid() || mode & 0o7000 != 0,
        0o700 | 0o750 => gid != top.gid(),
        _ => false,
    };
    // A link that somebody put in its place is no folder of the system's.
    if !there.is_dir() || !plain { return Ok(None); }
    // The mode comes last, because a change of the owner can clear a set-group-ID bit.
    io(std::os::unix::fs::chown(&path, Some(uid), Some(gid)), &path)?;
    io(fs::set_permissions(&path, fs::Permissions::from_mode(mode)), &path)?;
    Ok(Some(format!("/{name} had mode {:04o} and root's group, and has mode {mode:04o} and group {gid} now", there.mode() & 0o7777)))
}

/// Whether a row is a folder that is the administrator's once it is there ([`complete`]).
fn of_administrator(line: &str) -> bool {
    line.starts_with("dir etc/") || line.starts_with("dir var/")
}

fn of_etc(line: &str) -> bool {
    line.split_whitespace().nth(1).is_some_and(|name| name.starts_with("etc/"))
}

fn add<'a>(root: &Path, layout: impl Iterator<Item = &'a str>) -> Result<()> {
    for line in layout {
        let row: Vec<_> = line.split_whitespace().collect();
        let (kind, name) = match row[..] {
            [kind @ ("dir" | "file"), name, _, _, _] | [kind @ "link", name, _] => (kind, name),
            _ => continue,
        };
        let path = root.join(name);
        let brought = kind == "dir" || name.starts_with("var/") || name.starts_with("run/");
        if !brought || exists(&path)? { continue; }
        if kind == "link" {
            io(std::os::unix::fs::symlink(row[2], &path), &path)?;
            continue;
        }
        let mode = u32::from_str_radix(row[2], 8).map_err(|_| "invalid layout mode")?;
        let id = |column: usize| row[column].parse::<u32>().map(Some).map_err(|_| "invalid layout owner");
        if kind == "dir" { io(fs::create_dir(&path), &path)?; }
        else { io(OpenOptions::new().write(true).create_new(true).mode(mode).open(&path), &path)?; }
        io(std::os::unix::fs::chown(&path, id(3)?, id(4)?), &path)?;
        io(fs::set_permissions(&path, fs::Permissions::from_mode(mode)), &path)?;
    }
    Ok(())
}

/// /etc/resolv.conf was a link to a file of the kernel, which nobody can write to. One that is exactly that
/// leads to the plain file in /run now, which init writes. Everything else there is somebody's, and stays.
fn name_servers(root: &Path) -> Result<()> {
    let path = root.join("etc/resolv.conf");
    // By its text: a `Path` equals another way to write it, which is somebody's own.
    if !fs::read_link(&path).is_ok_and(|to| to.as_os_str() == "/proc/net/pnp") { return Ok(()); }
    Writer(&mut || Ok(())).write(&path, b"/run/resolv.conf", LINK)
}

/// Init's boot work on /etc, /run and /tmp. `layout` is the text of layout.tsv.
pub fn prepare(root: &Path, layout: &str) -> Result<Report> {
    // First, because init starts sshd even if something below fails.
    sshd_settings(root)?;
    // A writable persistent root keeps its own layout metadata and accounts,
    // and its /etc outlives each image. Its factory files follow the same
    // rule as any root: unchanged defaults take the new image's, and local
    // edits stay, reported with a .factory sibling. A trial stages them.
    if persistent_root(root).is_some() {
        clear_volatile(root)?;
        add_missing(root, layout)?;
        let mut report = selected(root, false)?;
        // A trial leaves /etc alone.
        if !report.staged {
            name_servers(root)?;
        }
        link_home_commands(root, layout)?;
        if !report.staged { report.corrected = complete(root, layout)?; }
        return Ok(report);
    }
    // Existing generations may predate new standard directories and log modes.
    // Account contents remain governed by the machine-owned reconciliation rule.
    for line in layout.lines() {
        let row: Vec<_> = line.split_whitespace().collect();
        // The kernel's own mounts are on dev, proc, and sys by now.
        if row.len() != 5 || !matches!(row[0], "dir" | "file") || matches!(row[1], "dev" | "proc" | "sys") { continue; }
        let path = root.join(row[1]);
        if of_administrator(line) && exists(&path)? { continue; }
        let mode = u32::from_str_radix(row[2], 8).map_err(|_| "invalid layout mode")?;
        let id = |column: usize| row[column].parse::<u32>().map(Some).map_err(|_| "invalid layout owner");
        let (uid, gid) = (id(3)?, id(4)?);
        if row[0] == "dir" {
            if !exists(&path)? { io(fs::create_dir(&path), &path)?; }
            if !io(fs::symlink_metadata(&path), &path)?.is_dir() { return Err("layout directory is not a directory".into()); }
            // The mode comes last, because a change of the owner can clear a set-group-ID bit.
            io(std::os::unix::fs::chown(&path, uid, gid), &path)?;
            io(fs::set_permissions(&path, fs::Permissions::from_mode(mode)), &path)?;
        } else if row[1].starts_with("var/") {
            if !exists(&path)? { io(OpenOptions::new().write(true).create_new(true).mode(mode).open(&path), &path)?; }
            if !io(fs::symlink_metadata(&path), &path)?.is_file() { return Err("layout log is not a regular file".into()); }
            io(fs::set_permissions(&path, fs::Permissions::from_mode(mode)), &path)?;
            io(std::os::unix::fs::chown(&path, uid, gid), &path)?;
        }
    }
    clear_volatile(root)?;
    add_missing(root, layout)?;
    let mut report = reconcile_selected(root)?;
    name_servers(root)?;
    link_home_commands(root, layout)?;
    report.corrected = complete(root, layout)?;
    Ok(report)
}

/// Reconcile configuration without clearing live runtime state. This is also
/// the public etc-reconcile command's entry point after an administrator edit
/// or an update. As at a start, accounts come back only where the root is the image's.
pub fn reconcile_selected(root: &Path) -> Result<Report> {
    sshd_settings(root)?;
    selected(root, persistent_root(root).is_none())
}

fn selected(root: &Path, accounts: bool) -> Result<Report> {
    if !exists(&root.join("usr/share/factory/etc"))? {
        migrate_sudo_policy(root)?;
        return Ok(Report::default());
    }
    let identity = root.join("usr/share/factory/generation");
    // The generation namespace hides .complete; the installer publishes the
    // selected identity beside its factory tree instead.
    let generation = if exists(&identity)? { String::from_utf8(regular(&identity)?).map_err(|_| "invalid generation text")? }
        else {
            let mut files = BTreeMap::new();
            walk(&root.join("usr/share/factory/etc"), "", &mut files)?;
            digest(format!("{:?}", files).as_bytes())
        };
    // A trial stages afresh on each run; once its pair commits, /etc holds
    // what it staged. Both paths are this code's alone.
    let (stage, refused) = (root.join(STAGE.trim_start_matches('/')), root.join(REFUSED.trim_start_matches('/')));
    if exists(&stage)? { io(fs::remove_dir_all(&stage), &stage)?; }
    if exists(&refused)? { io(fs::remove_file(&refused), &refused)?; }
    let staged = persistent_root(root).is_some_and(|booted| trial(root, &booted));
    if staged {
        io(fs::create_dir_all(&stage), &stage)?;
    }
    let report = reconcile_root(root, generation.trim(), accounts && !staged, staged.then_some(stage.as_path()), &mut || Ok(()))?;
    if staged && !report.missing.is_empty() {
        io(fs::write(&refused, report.missing.iter().map(|line| format!("{line}\n")).collect::<String>()), &refused)?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
    // Only root can give the directories and logs their owners, so a_missing_place_is_made has its own table.
    fn prepare(root: &Path) -> Result<Report> {
        let kept: Vec<_> = include_str!("layout.tsv").lines().filter(|row| row.starts_with("home ")).collect();
        super::prepare(root, &kept.join("\n"))
    }
    struct Tree(PathBuf);
    impl Tree {
        fn new() -> Self {
            let root = std::env::temp_dir().join(format!("etc-layout-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            for name in ["etc", "usr/share/factory/etc", "tmp", "run"] { fs::create_dir_all(root.join(name)).unwrap(); }
            Self(root)
        }
        fn put(&self, name: &str, bytes: &[u8]) { fs::write(self.0.join(name), bytes).unwrap(); }
        fn factory(&self, name: &str, bytes: &[u8]) { self.put(&format!("usr/share/factory/etc/{}", name), bytes); }
        fn read(&self, name: &str) -> Vec<u8> { fs::read(self.0.join(name)).unwrap() }
        fn apply(&self, id: &str) { reconcile(&self.0, id, &mut || Ok(())).unwrap(); }
    }
    impl Drop for Tree { fn drop(&mut self) { fs::remove_dir_all(&self.0).unwrap(); } }

    /// The rules that an image ships.
    fn shipped_rules() -> BTreeMap<String, Vec<u8>> {
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../userspace/programs/share/etc/pam.d");
        fs::read_dir(folder).unwrap().map(|file| file.unwrap())
            .map(|file| (file.file_name().into_string().unwrap(), fs::read(file.path()).unwrap())).collect()
    }
    fn rules_tree(rules: &BTreeMap<String, Vec<u8>>) -> Tree {
        let tree = Tree::new();
        fs::create_dir(tree.0.join("usr/share/factory/etc/pam.d")).unwrap();
        for (name, text) in rules { tree.factory(&format!("pam.d/{name}"), text); }
        tree.factory("securetty", b"tty1\n");
        tree
    }
    /// People can log in: there are no rules, or those of each program are there with all that they include.
    fn assert_sound(tree: &Tree, when: &str) {
        let folder = tree.0.join("etc/pam.d");
        if !folder.exists() { return; }
        assert_eq!(tree.read("etc/securetty"), b"tty1\n", "{when}");
        let mut names: Vec<String> = ["sudo", "su", "login", "sshd", "other"].map(String::from).to_vec();
        while let Some(name) = names.pop() {
            let text = fs::read(folder.join(&name)).unwrap_or_else(|_| panic!("{when}: no {name}"));
            assert!(!text.is_empty(), "{when}: {name} is empty");
            names.extend(included(&text));
        }
    }
    /// The run, but nothing after its first `steps` steps. Whether it came to its end.
    fn cut(tree: &Tree, mut steps: i32) -> bool {
        reconcile(&tree.0, "g", &mut || { steps -= 1; if steps < 0 { Err("cut".into()) } else { Ok(()) } }).is_ok()
    }
    /// The rules of the next image: a file that the first and the last of them include, and that sorts between them.
    fn next_rules() -> BTreeMap<String, Vec<u8>> {
        let mut rules = shipped_rules();
        rules.insert("common-new".into(), b"session    required    pam_limits.so\n".to_vec());
        for name in ["atd", "login", "sudo"] { rules.get_mut(name).unwrap().extend(b"@include common-new\n"); }
        rules
    }

    #[test]
    fn the_layout_table_names_the_rules_that_an_image_ships() {
        let rows: Vec<_> = LAYOUT.lines().filter_map(|line| line.strip_prefix("rule ")).collect();
        assert_eq!(rows, shipped_rules().keys().collect::<Vec<_>>());
    }

    #[test]
    fn the_rules_of_logins_come_all_at_once_or_not_at_all() {
        let all = shipped_rules();
        // A power cut, at another step of each file.
        for step in (0..).step_by(7) {
            let tree = rules_tree(&all);
            let done = cut(&tree, step);
            assert_sound(&tree, &format!("step {step}"));
            tree.apply("g");
            for (name, text) in &all { assert_eq!(&tree.read(&format!("etc/pam.d/{name}")), text); }
            assert!(!tree.0.join("etc/.pam.d.reconcile-new").exists());
            if done { break; }
        }
        // What the administrator changed stays, and one file of the administrator's gets the others beside it.
        let own = rules_tree(&all);
        fs::create_dir(own.0.join("etc/pam.d")).unwrap();
        own.put("etc/pam.d/login", b"mine");
        own.apply("new");
        assert_eq!((own.read("etc/pam.d/login"), own.read("etc/pam.d/login.factory")), (b"mine".to_vec(), all["login"].clone()));
        assert_eq!(own.read("etc/pam.d/other"), all["other"]);
        // The one file with all rules is not overruled.
        let file = rules_tree(&all);
        file.put("etc/pam.conf", b"mine");
        file.apply("new");
        assert!(!file.0.join("etc/pam.d").exists());
    }

    /// bdev puts the defaults on a machine one by one, and a restart can come after any of them.
    #[test]
    fn half_of_the_default_rules_changes_nothing() {
        let (none, old, new) = (BTreeMap::new(), shipped_rules(), next_rules());
        for (before, after) in [(&none, &old), (&old, &new)] {
            let tree = rules_tree(before);
            tree.apply("g");
            let folder = tree.0.join("etc/pam.d");
            assert_eq!(folder.exists(), !before.is_empty());
            for (name, text) in after {
                tree.factory(&format!("pam.d/{name}"), text);
                let report = reconcile(&tree.0, "g", &mut || Ok(())).unwrap();
                assert_sound(&tree, name);
                assert_eq!(report.lines().iter().any(|line| line.contains("pam.d is not whole (no ")), report.rules.is_some());
                if before.is_empty() { assert_eq!(folder.exists(), report.rules.is_none(), "{name}"); }
            }
            for (name, text) in after { assert_eq!(&tree.read(&format!("etc/pam.d/{name}")), text); }
        }
        // One that is missing, is empty, is another kind of file, or cannot be read. The other files come all the same.
        let bad: [fn(&Path); 4] = [|_| {}, |path| fs::write(path, b"").unwrap(), |path| std::os::unix::fs::symlink("other", path).unwrap(),
            |path| fs::write(path, vec![b'#'; MAX_DEFAULT as usize + 1]).unwrap()];
        for put in bad {
            let tree = rules_tree(&old);
            let path = tree.0.join("usr/share/factory/etc/pam.d/common-auth");
            fs::remove_file(&path).unwrap();
            put(&path);
            let report = reconcile(&tree.0, "g", &mut || Ok(())).unwrap();
            assert!(report.rules.is_some() && !tree.0.join("etc/pam.d").exists() && tree.read("etc/securetty") == b"tty1\n");
        }
    }

    #[test]
    fn an_update_of_the_rules_can_stop_at_each_step() {
        let (old, new) = (shipped_rules(), next_rules());
        let before = rules_tree(&old);
        before.apply("g");
        for step in 0.. {
            let tree = rules_tree(&new);
            fs::create_dir(tree.0.join("etc/pam.d")).unwrap();
            for name in old.keys().map(|name| format!("pam.d/{name}")).chain([RECORD, "securetty"].map(String::from)) {
                fs::copy(before.0.join("etc").join(&name), tree.0.join("etc").join(&name)).unwrap();
            }
            let done = cut(&tree, step);
            assert_sound(&tree, &format!("step {step}"));
            tree.apply("g");
            for (name, text) in &new { assert_eq!(&tree.read(&format!("etc/pam.d/{name}")), text); }
            if done { break; }
        }
    }

    fn upgrade_tree() -> Tree {
        let tree = Tree::new();
        for name in ["unchanged", "local", "gone"] { tree.factory(name, b"old"); }
        tree.factory("passwd", b"root:x:0:0::/root:/bin/sh\n");
        tree.apply("old");
        tree.put("etc/local", b"operator edit\0\xff");
        tree.put("etc/passwd", b"root:x:0:0:local:/root:/bin/sh\noperator:x:1000:1000::/home/operator:/bin/sh\n");
        tree.factory("unchanged", b"new"); tree.factory("local", b"new");
        fs::remove_file(tree.0.join("usr/share/factory/etc/gone")).unwrap();
        tree.factory("added", b"new");
        tree
    }

    fn assert_upgrade(tree: &Tree) {
        assert_eq!(tree.read("etc/unchanged"), b"new");
        assert_eq!(tree.read("etc/local"), b"operator edit\0\xff");
        assert_eq!(tree.read("etc/local.factory"), b"new");
        assert_eq!(tree.read("etc/added"), b"new");
        assert_eq!(tree.read("etc/gone"), b"old", "no default of this image, and no edit either");
        assert_eq!(tree.read("etc/passwd"), b"root:x:0:0:local:/root:/bin/sh\noperator:x:1000:1000::/home/operator:/bin/sh\n");
        assert_eq!(parse_record(&tree.read("etc/.breenix-factory")).unwrap().0, "new");
    }

    #[test]
    fn first_v2_boot_replaces_only_exact_legacy_defaults() {
        let tree = Tree::new();
        for name in ["bshrc", "hotkeys.conf"] {
            tree.put(&format!("etc/{}", name), legacy_default(name).unwrap());
            tree.factory(name, b"new locations");
        }
        tree.apply("v2");
        for name in ["bshrc", "hotkeys.conf"] {
            assert_eq!(tree.read(&format!("etc/{}", name)), b"new locations");
            tree.put(&format!("etc/{}", name), legacy_default(name).unwrap());
        }
        // Once a record lists a file, its row decides: v1 bytes that differ
        // from it are a local edit, even though an image once shipped them.
        tree.apply("v2-later");
        for name in ["bshrc", "hotkeys.conf"] {
            assert_eq!(tree.read(&format!("etc/{}", name)), legacy_default(name).unwrap());
            assert_eq!(tree.read(&format!("etc/{}.factory", name)), b"new locations");
        }
        let edited = Tree::new();
        edited.put("etc/bshrc", b"local PATH settings");
        edited.factory("bshrc", b"new locations");
        edited.apply("v2");
        assert_eq!(edited.read("etc/bshrc"), b"local PATH settings");
        assert_eq!(edited.read("etc/bshrc.factory"), b"new locations");
    }

    #[test]
    fn an_unusable_sudo_policy_waits_and_the_factory_default_does_not_replace_it() {
        // Only root's own file with mode 0440 is a policy, so this test's one
        // is unusable. The container test of sudo migrates a good one.
        let tree = Tree::new();
        fs::set_permissions(tree.0.join("etc"), fs::Permissions::from_mode(0o755)).unwrap();
        tree.factory("sudoers", b"%wheel ALL=(root) NOPASSWD: ALL\n");
        tree.put("etc/sudo.policy", b"permit %wheel as root\n");
        tree.apply("new");
        assert!(policy::unusable(&tree.0).is_some() && policy::migrate(&tree.0).is_err());
        assert!(!tree.0.join("etc/sudoers").exists() && !tree.0.join("etc/.sudo-policy-migrated").exists());
        // sudo gives no grants meanwhile.
        assert_eq!(policy::unmigrated(&tree.0), Some(policy::translate(&[])));
        // An administrator's policy ends the wait and stays.
        tree.put("etc/sudoers", b"local\n");
        assert_eq!(policy::unmigrated(&tree.0), None);
        tree.apply("later");
        assert_eq!(tree.read("etc/sudoers"), b"local\n");
    }

    #[test]
    fn a_machine_without_settings_for_sshd_gets_them_and_its_own_stay() {
        let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
        fs::remove_file(tree.0.join(SSHD)).unwrap();
        // A trial too, whose sshd runs on after the commit.
        arm(&tree, "gen-next", false);
        assert!(prepare(&tree.0).unwrap().staged);
        assert_eq!(tree.read(SSHD), SSHD_DEFAULT);
        assert_eq!(fs::metadata(tree.0.join(SSHD)).unwrap().mode() & 0o7777, 0o644);
        tree.put(SSHD, b"Port 2022\n");
        prepare(&tree.0).unwrap();
        assert_eq!(tree.read(SSHD), b"Port 2022\n");
        // Also where the rest of the work fails.
        fs::remove_file(tree.0.join(SSHD)).unwrap();
        fs::remove_dir(tree.0.join("tmp")).unwrap();
        tree.put("tmp", b"");
        assert!(prepare(&tree.0).is_err());
        assert_eq!(tree.read(SSHD), SSHD_DEFAULT);
    }

    #[test]
    fn a_local_file_larger_than_any_default_stays_and_holds_up_no_other() {
        let tree = Tree::new();
        for name in ["hosts", "later"] { tree.factory(name, b"old"); }
        tree.apply("old");
        let blocked = b"0.0.0.0 ads.example\n".repeat(60_000);
        tree.put("etc/hosts", &blocked);
        for name in ["hosts", "later"] { tree.factory(name, b"new"); }
        assert_eq!(reconcile(&tree.0, "new", &mut || Ok(())).unwrap().conflicts, ["hosts"]);
        assert_eq!(tree.read("etc/later"), b"new");
        assert_eq!(tree.read("etc/hosts.factory"), b"new");
        // An image without the default leaves it too.
        fs::remove_file(tree.0.join("usr/share/factory/etc/hosts")).unwrap();
        tree.apply("later");
        assert!(tree.read("etc/hosts") == blocked);
    }

    #[test]
    fn upgrade_and_rollback_preserve_edits_and_machine_accounts() {
        let tree = upgrade_tree(); tree.apply("new"); assert_upgrade(&tree);
        tree.factory("unchanged", b"old"); tree.factory("local", b"old");
        tree.apply("old");
        assert_eq!(tree.read("etc/unchanged"), b"old");
        assert_eq!(tree.read("etc/local"), b"operator edit\0\xff");
        assert_eq!(tree.read("etc/local.factory"), b"old");
        assert!(String::from_utf8(tree.read("etc/passwd")).unwrap().contains("operator:x:1000"));
    }

    #[test]
    fn a_default_that_changes_within_one_generation_reaches_etc_once() {
        let tree = Tree::new();
        for name in ["unchanged", "local", "removed", "gone"] { tree.factory(name, b"old"); }
        tree.apply("one");
        tree.put("etc/local", b"operator edit");
        fs::remove_file(tree.0.join("etc/removed")).unwrap();
        // What the operator did stays as it is while the defaults stay.
        assert_eq!(reconcile(&tree.0, "one", &mut || Ok(())).unwrap(), Report::default());
        assert!(!tree.0.join("etc/removed").exists());
        // A program update brings new defaults, with the same generation.
        tree.factory("unchanged", b"new"); tree.factory("local", b"new"); tree.factory("added", b"new");
        fs::remove_file(tree.0.join("usr/share/factory/etc/gone")).unwrap();
        assert_eq!(reconcile(&tree.0, "one", &mut || Ok(())).unwrap().conflicts, ["local"]);
        assert_eq!(tree.read("etc/unchanged"), b"new");
        assert_eq!(tree.read("etc/added"), b"new");
        assert_eq!(tree.read("etc/local"), b"operator edit");
        assert_eq!(tree.read("etc/local.factory"), b"new");
        assert_eq!(tree.read("etc/gone"), b"old");
        assert!(!tree.0.join("etc/removed").exists());
        assert_eq!(reconcile(&tree.0, "one", &mut || Ok(())).unwrap(), Report::default());
    }

    #[test]
    fn interruption_at_each_operation_recovers_without_losing_local_edits() {
        let probe = upgrade_tree();
        let mut count = 0;
        reconcile(&probe.0, "new", &mut || { count += 1; Ok(()) }).unwrap();
        for fault in 0..count {
            let tree = upgrade_tree();
            let mut left = fault;
            assert!(reconcile(&tree.0, "new", &mut || {
                if left == 0 { return Err("injected I/O failure".into()); }
                left -= 1; Ok(())
            }).is_err(), "fault={fault}");
            tree.apply("new"); assert_upgrade(&tree);
        }
    }

    #[test]
    fn restored_account_rows_are_reported_in_one_line() {
        let tree = Tree::new();
        for (name, live, factory) in [
            ("passwd", "root:x:0:0::/root:/bin/sh\n", "greeter:x:101:101:greeter:/nonexistent:/bin/nologin\n"),
            ("group", "root:x:0:\n", "greeter:x:101:\n"),
            ("shadow", "root:*:::::::\n", "greeter:*:::::::\n"),
        ] {
            tree.put(&format!("etc/{name}"), live.as_bytes());
            tree.factory(name, factory.as_bytes());
        }
        fs::set_permissions(tree.0.join("etc/shadow"), fs::Permissions::from_mode(0o600)).unwrap();
        let report = reconcile(&tree.0, "a", &mut || Ok(())).unwrap();
        assert_eq!(report.restored, ["shadow greeter", "group greeter", "passwd greeter"]);
        assert_eq!(
            report.restored_line().as_deref(),
            Some("[etc-reconcile] restored factory account rows: shadow greeter, group greeter, passwd greeter")
        );
        assert!(String::from_utf8(tree.read("etc/passwd")).unwrap().ends_with("greeter:x:101:101:greeter:/nonexistent:/bin/nologin\n"));
        // Rows already present are not restored again, so the next boot prints no line.
        let again = reconcile(&tree.0, "a", &mut || Ok(())).unwrap();
        assert_eq!(again, Report::default());
        assert_eq!(again.restored_line(), None);
    }

    #[test]
    fn local_symlink_is_kept_and_factory_parent_symlink_is_refused() {
        let tree = Tree::new();
        tree.factory("config", b"factory");
        tree.put("outside", b"untouched");
        std::os::unix::fs::symlink("../outside", tree.0.join("etc/config")).unwrap();
        tree.apply("a");
        assert!(fs::symlink_metadata(tree.0.join("etc/config")).unwrap().is_symlink());
        assert_eq!(tree.read("outside"), b"untouched");
        assert_eq!(tree.read("etc/config.factory"), b"factory");
        fs::create_dir(tree.0.join("usr/share/factory/etc/sub")).unwrap();
        tree.factory("sub/file", b"refuse");
        std::os::unix::fs::symlink("..", tree.0.join("etc/sub")).unwrap();
        assert!(reconcile(&tree.0, "b", &mut || Ok(())).is_err());
    }

    /// The link of an older image leads to init's file after a boot, whatever image that boot has. A file and
    /// a link that somebody put there stay, and nothing opens them.
    #[test]
    fn only_the_old_link_to_the_name_servers_changes() {
        use std::os::unix::fs::symlink;
        for factory in ["/proc/net/pnp", "/run/resolv.conf"] {
            let tree = Tree::new();
            let live = tree.0.join("etc/resolv.conf");
            symlink(factory, tree.0.join("usr/share/factory/etc/resolv.conf")).unwrap();
            let boots = |leads: &str| {
                assert_eq!(prepare(&tree.0).unwrap(), Report::default());
                assert_eq!(fs::read_link(&live).unwrap(), Path::new(leads));
                fs::remove_file(&live).unwrap();
            };
            symlink("/proc/net/pnp", &live).unwrap();
            boots("/run/resolv.conf");
            boots("/run/resolv.conf");
            for own in ["/proc/net/pnp2", "/proc/./net/pnp"] {
                symlink(own, &live).unwrap();
                boots(own);
            }
            tree.put("etc/resolv.conf", b"nameserver 10.0.0.2\n");
            assert_eq!(prepare(&tree.0).unwrap(), Report::default());
            assert_eq!(tree.read("etc/resolv.conf"), b"nameserver 10.0.0.2\n");
            assert!(!exists(&tree.0.join("etc/resolv.conf.factory")).unwrap());
            fs::remove_file(&live).unwrap();
            assert!(std::process::Command::new("mkfifo").arg(&live).status().unwrap().success());
            assert_eq!(prepare(&tree.0).unwrap(), Report::default());
            assert!(!fs::symlink_metadata(&live).unwrap().is_file());
        }
    }

    #[test]
    fn a_default_that_is_a_link_is_installed_replaced_and_removed_as_a_link() {
        use std::os::unix::fs::symlink;
        let tree = Tree::new();
        let (default, live) = (tree.0.join("usr/share/factory/etc/mtab"), tree.0.join("etc/mtab"));
        let leads = || fs::read_link(&live).unwrap().into_os_string().into_string().unwrap();
        fs::create_dir_all(default.parent().unwrap()).unwrap();
        symlink("/proc/mounts", &default).unwrap();
        tree.apply("a");
        assert_eq!(leads(), "/proc/mounts");
        assert_eq!(reconcile(&tree.0, "b", &mut || Ok(())).unwrap(), Report::default(), "the image's own link is no edit");
        // A new default follows, for a link as for a file, and a file takes a link's place.
        fs::remove_file(&default).unwrap();
        symlink("/run/mounts", &default).unwrap();
        tree.apply("c");
        assert_eq!(leads(), "/run/mounts");
        fs::remove_file(&default).unwrap();
        tree.factory("mtab", b"nameserver 10.0.0.1\n");
        tree.apply("d");
        assert_eq!(tree.read("etc/mtab"), b"nameserver 10.0.0.1\n");
        // A file that the user wrote stays, with the link beside it.
        fs::remove_file(&default).unwrap();
        symlink("/proc/mounts", &default).unwrap();
        fs::write(&live, b"nameserver 10.0.0.2\n").unwrap();
        assert_eq!(reconcile(&tree.0, "e", &mut || Ok(())).unwrap().conflicts, ["mtab"]);
        assert_eq!(tree.read("etc/mtab"), b"nameserver 10.0.0.2\n");
        assert_eq!(fs::read_link(tree.0.join("etc/mtab.factory")).unwrap(), Path::new("/proc/mounts"));
        fs::remove_file(&live).unwrap();
        symlink("/proc/mounts", &live).unwrap();
        fs::remove_file(&default).unwrap();
        tree.apply("f");
        assert_eq!(leads(), "/proc/mounts", "an image without the default leaves its link");
    }

    #[test]
    fn a_file_whose_default_went_stays_and_follows_one_that_comes_back() {
        let tree = Tree::new();
        for name in ["table", "edited", "removed"] { tree.factory(name, b"one"); }
        tree.apply("a");
        for name in ["table", "edited", "removed"] { fs::remove_file(tree.0.join("usr/share/factory/etc").join(name)).unwrap(); }
        fs::remove_file(tree.0.join("etc/removed")).unwrap();
        for id in ["b", "c"] { assert_eq!(reconcile(&tree.0, id, &mut || Ok(())).unwrap(), Report::default()); }
        assert_eq!(tree.read("etc/table"), b"one");
        // bdev names those that the record still lists.
        let listed = parse_record(&tree.read("etc/.breenix-factory")).unwrap().1;
        assert_eq!(listed.keys().collect::<Vec<_>>(), ["edited", "table"]);
        tree.put("etc/edited", b"mine");
        for name in ["table", "edited", "removed"] { tree.factory(name, b"two"); }
        assert_eq!(reconcile(&tree.0, "d", &mut || Ok(())).unwrap().conflicts, ["edited"]);
        assert_eq!([tree.read("etc/table"), tree.read("etc/edited"), tree.read("etc/removed")], [&b"two"[..], b"mine", b"two"]);
    }

    #[test]
    fn a_file_saved_at_any_moment_of_a_reconciliation_is_there_after_it() {
        // An editor writes in place, or renames a new file over the old one. Some save twice.
        let save = |tree: &Tree, in_place: bool, text: &[u8]| {
            for name in ["etc/unchanged", "etc/added"] {
                if in_place { tree.put(name, text); continue; }
                tree.put("tmp/draft", text);
                fs::rename(tree.0.join("tmp/draft"), tree.0.join(name)).unwrap();
            }
        };
        let probe = upgrade_tree();
        let mut count = 0;
        reconcile(&probe.0, "new", &mut || { count += 1; Ok(()) }).unwrap();
        let mut beside = 0;
        for (moment, in_place, twice) in (0..count).flat_map(|m| [(m, true, false), (m, false, false), (m, true, true), (m, false, true)]) {
            let tree = upgrade_tree();
            let (mut at, mut last) = (0, &b""[..]);
            let report = reconcile(&tree.0, "new", &mut || {
                if at == moment { last = b"mine"; save(&tree, in_place, last); }
                if twice && at == moment + 1 { last = b"mine, again"; save(&tree, in_place, last); }
                at += 1;
                Ok(())
            }).unwrap();
            for name in ["unchanged", "added"] {
                let why = format!("{name}, moment={moment}, in_place={in_place}, twice={twice}");
                assert_eq!(tree.read(&format!("etc/{name}")), last, "{why}");
                if report.conflicts.iter().any(|kept| kept == name) {
                    assert_eq!(tree.read(&format!("etc/{name}.factory")), b"new", "{why}");
                    beside += 1;
                }
            }
            let left: Vec<_> = snapshot(&tree.0.join("etc")).into_keys().filter(|path| path.to_string_lossy().contains("reconcile-new")).collect();
            assert!(left.is_empty(), "{left:?}");
        }
        assert!(beside > 0);
    }

    #[test]
    fn home_commands_are_linked_without_touching_what_the_user_has() {
        let tree = Tree::new();
        for name in ["demos", "home/bin"] { fs::create_dir_all(tree.0.join(name)).unwrap(); }
        let owner = fs::metadata(tree.0.join("home")).map(|m| (m.uid(), m.gid())).unwrap();
        for (name, mode) in [("new", 0o755), ("mine", 0o755), ("lib.sh", 0o644)] {
            tree.put(&format!("demos/{name}"), b"shipped");
            fs::set_permissions(tree.0.join("demos").join(name), fs::Permissions::from_mode(mode)).unwrap();
        }
        tree.put("home/bin/mine", b"edited");
        let target = Path::new("/usr/share/demos");
        let link = |home: &str, owner| link_commands(&tree.0.join("demos"), target, &tree.0.join(home), "bin", owner).unwrap();
        let listed = |path: &str| {
            let mut names: Vec<_> = fs::read_dir(tree.0.join(path)).unwrap().map(|e| e.unwrap().file_name()).collect();
            names.sort();
            names
        };
        // A home or a directory that belongs to someone else, or is a link, is left alone.
        link("home", (owner.0 + 1, owner.1));
        assert_eq!(listed("home/bin"), ["mine"]);
        fs::create_dir_all(tree.0.join("other/outside")).unwrap();
        std::os::unix::fs::symlink("outside", tree.0.join("other/bin")).unwrap();
        link("other", owner);
        assert!(listed("other/outside").is_empty());
        // Each boot repeats the work, and the first one may have to make the directory.
        fs::create_dir(tree.0.join("fresh")).unwrap();
        for _ in 0..2 { link("home", owner); link("fresh", owner); }
        assert_eq!(listed("home/bin"), ["mine", "new"]);
        assert_eq!(tree.read("home/bin/mine"), b"edited");
        assert_eq!(listed("fresh/bin"), ["mine", "new"]);
        assert_eq!(fs::read_link(tree.0.join("home/bin/new")).unwrap(), target.join("new"));
    }

    /// The R240's /etc/breenix/services when flash 10's trial booted: the
    /// x86_64 table main shipped at 3d670edc, which starts /usr/sbin/bsshd.
    const R240_SERVICES: &[u8] = include_bytes!("../../../tests/fixtures/etc-reconcile/r240-services");

    /// A writable persistent root as init sees it: BreenFS generation `/`,
    /// mounted read-write, with the image's factory tree and identity.
    fn persistent_tree(generation: &str, table: &[u8]) -> Tree {
        let tree = Tree::new();
        for name in ["proc", "etc/breenix", "etc/ssh", "usr/share/factory/etc/breenix"] { fs::create_dir_all(tree.0.join(name)).unwrap(); }
        tree.put("proc/mounts", format!("gen-{generation} / breenfs rw,relatime 0 0\n").as_bytes());
        tree.put("usr/share/factory/generation", format!("{generation}\n").as_bytes());
        tree.factory(SERVICES, table);
        tree.put(SSHD, b"Port 22\n");
        tree
    }
    fn service(tree: &Tree, name: &str) -> Option<crate::services::Service> {
        let (services, problems) = crate::services::load(&tree.0).unwrap();
        assert!(problems.is_empty(), "{problems:?}");
        services.into_iter().find(|s| s.name == name)
    }

    #[test]
    fn the_r240_service_table_becomes_the_new_factory_table_on_a_persistent_root() {
        let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
        tree.put(&format!("etc/{SERVICES}"), R240_SERVICES);
        assert_eq!(service(&tree, "bsshd").unwrap().command, ["/usr/sbin/bsshd"]);
        let report = prepare(&tree.0).unwrap();
        assert_eq!(report, Report::default());
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), include_bytes!("service-tables/x86_64"));
        assert_eq!(service(&tree, "sshd").unwrap().command, ["/usr/sbin/sshd", "-D"]);
        assert!(service(&tree, "bsshd").is_none());
        assert!(service(&tree, "bssh-oracle").is_none());
        assert!(!tree.0.join(format!("etc/{SERVICES}.factory")).exists());
    }

    #[test]
    fn an_operator_edit_on_a_persistent_root_is_kept_and_reported() {
        let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
        let mut edited = R240_SERVICES.to_vec();
        edited.extend_from_slice(b"\n[site-agent]\ncommand = /opt/site/agent\n");
        tree.put(&format!("etc/{SERVICES}"), &edited);
        let report = prepare(&tree.0).unwrap();
        assert_eq!(report.conflicts, [SERVICES]);
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), edited);
        assert_eq!(tree.read(&format!("etc/{SERVICES}.factory")), include_bytes!("service-tables/x86_64"));
        // The next generation's table does not replace the edit either.
        tree.factory(SERVICES, b"[sshd]\ncommand = /usr/sbin/sshd -D\n");
        tree.put("usr/share/factory/generation", b"later\n");
        assert_eq!(prepare(&tree.0).unwrap().conflicts, [SERVICES]);
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), edited);
    }

    #[test]
    fn a_first_persistent_boot_without_a_record_decides_from_shipped_history() {
        let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
        tree.put(&format!("etc/{SERVICES}"), R240_SERVICES);
        // A file no image shipped is the operator's, whatever its name.
        tree.factory("bshrc", b"factory shell settings\n");
        tree.put("etc/bshrc", b"operator shell settings\n");
        assert!(!tree.0.join("etc/.breenix-factory").exists());
        assert_eq!(prepare(&tree.0).unwrap().conflicts, ["bshrc"]);
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), include_bytes!("service-tables/x86_64"));
        assert_eq!(tree.read("etc/bshrc"), b"operator shell settings\n");
        assert_eq!(parse_record(&tree.read("etc/.breenix-factory")).unwrap().0, "next");
    }

    /// An image whose /etc/resolv.conf was a link left no record. Its bshrc set HOSTNAME, and
    /// an earlier one greeted too.
    #[test]
    fn the_shell_settings_of_an_image_that_left_no_record_go_with_an_upgrade() {
        const NEW: &str = "// Breenix Shell Configuration\n// This file is evaluated as ECMAScript by bsh on startup.\n
// Global PATH - all standard binary directories
if (!env(\"PATH\")) { env(\"PATH\", \"/usr/sbin:/usr/bin:/sbin:/bin:/usr/local/bin\"); }\n
// Home directory\nif (!env(\"HOME\")) { env(\"HOME\", \"/root\"); }\n
// Shell identification\nenv(\"SHELL\", \"/bin/bsh\");\n";
        let quiet = format!("{NEW}\n// Hostname\nenv(\"HOSTNAME\", \"breenix\");\n");
        let greeting = format!("{quiet}\n// Greeting\nconsole.log(\"Welcome to Breenix OS\");\n");
        let edit = "alias(\"ll\", \"ls -l\");\n";
        for (old, edit, conflicts) in [(&greeting, "", vec![]), (&quiet, "", vec![]), (&quiet, edit, vec!["bshrc"])] {
            let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
            let factory = tree.0.join("usr/share/factory/etc/resolv.conf");
            std::os::unix::fs::symlink("/proc/net/pnp", &factory).unwrap();
            tree.factory("bshrc", NEW.as_bytes());
            let installed = old.clone() + edit;
            tree.put("etc/bshrc", installed.as_bytes());
            assert_eq!(prepare(&tree.0).unwrap().conflicts, conflicts);
            assert_eq!(tree.read("etc/bshrc"), if edit.is_empty() { NEW.as_bytes() } else { installed.as_bytes() });
        }
    }

    #[test]
    fn a_second_upgrade_replaces_a_default_only_the_record_knows() {
        // The first persistent boot installs a table no history lists.
        let mut intermediate = include_bytes!("service-tables/x86_64").to_vec();
        intermediate.extend_from_slice(b"\n# An intermediate default that no image in legacy_etc/shipped installed.\n");
        assert!(!shipped(SERVICES, &intermediate, &digest(&intermediate)));
        let tree = persistent_tree("next", &intermediate);
        tree.put(&format!("etc/{SERVICES}"), R240_SERVICES);
        assert!(prepare(&tree.0).unwrap().conflicts.is_empty());
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), intermediate);
        // The record is the one place that says the operator left it as installed.
        tree.factory(SERVICES, b"[sshd]\ncommand = /usr/sbin/sshd -D\n");
        tree.put("usr/share/factory/generation", b"later\n");
        assert!(prepare(&tree.0).unwrap().conflicts.is_empty());
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), b"[sshd]\ncommand = /usr/sbin/sshd -D\n");
    }

    /// The files, directories and links under `dir`, with file bytes and link targets.
    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
        let mut found = BTreeMap::new();
        let mut pending = vec![dir.to_path_buf()];
        while let Some(path) = pending.pop() {
            for entry in fs::read_dir(&path).unwrap() {
                let path = entry.unwrap().path();
                let meta = fs::symlink_metadata(&path).unwrap();
                let bytes = if meta.is_dir() { pending.push(path.clone()); b"dir".to_vec() }
                    else if meta.is_symlink() { fs::read_link(&path).unwrap().into_os_string().into_encoded_bytes() }
                    else { fs::read(&path).unwrap() };
                found.insert(path.strip_prefix(dir).unwrap().to_path_buf(), bytes);
            }
        }
        found
    }
    /// The paired flash's records in /root/.breenix-flash: the manifest that
    /// names the trial's root, and the receipt the host writes at commit.
    fn arm(tree: &Tree, root: &str, committed: bool) {
        let token = "d".repeat(32);
        fs::create_dir_all(tree.0.join("root/.breenix-flash")).unwrap();
        tree.put("root/.breenix-flash/manifest", format!(
            "BREENIX-FLASH 2\n{token}\n{}\n10000000\n{}\n{}\n{root}\n", "b".repeat(40), "e".repeat(64), "f".repeat(64)).as_bytes());
        tree.put("root/.breenix-flash/committed", format!("{}\n", if committed { token } else { "a".repeat(32) }).as_bytes());
    }
    /// The boot of another root on the same volume and shared /etc.
    fn boot_root(tree: &Tree, root: &str) {
        tree.put("proc/mounts", format!("{root} / breenfs rw,relatime 0 0\n").as_bytes());
    }

    #[test]
    fn a_trial_keeps_its_etc_changes_private_until_its_pair_commits() {
        let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
        tree.put(&format!("etc/{SERVICES}"), R240_SERVICES);
        tree.factory("bshrc", b"new shell settings\n");
        let current = snapshot(&tree.0.join("etc"));
        arm(&tree, "gen-next", false);
        // The trial runs the new table, from its stage.
        let report = prepare(&tree.0).unwrap();
        assert!(report.conflicts.is_empty());
        assert_eq!(service(&tree, "sshd").unwrap().command, ["/usr/sbin/sshd", "-D"]);
        assert_eq!(tree.read(&format!("run/breenix/etc/{SERVICES}")), include_bytes!("service-tables/x86_64"));
        // The table is staged and the trial is done with /etc, record
        // included: a rollback now boots CURRENT on /etc as CURRENT left it.
        assert_eq!(snapshot(&tree.0.join("etc")), current);
        boot_root(&tree, "gen-current");
        clear_volatile(&tree.0).unwrap();
        assert_eq!(service(&tree, "bsshd").unwrap().command, ["/usr/sbin/bsshd"]);
        // A committed receipt that the boot manager has not promoted boots
        // CURRENT too, on the same /etc.
        arm(&tree, "gen-next", true);
        assert_eq!(snapshot(&tree.0.join("etc")), current);
        // Promotion: the committed pair's boot writes what the trial staged.
        boot_root(&tree, "gen-next");
        assert!(prepare(&tree.0).unwrap().conflicts.is_empty());
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), include_bytes!("service-tables/x86_64"));
        assert_eq!(tree.read("etc/bshrc"), b"new shell settings\n");
        assert_eq!(parse_record(&tree.read("etc/.breenix-factory")).unwrap().0, "next");
        assert!(!tree.0.join("run/breenix/etc").exists());
        assert_eq!(service(&tree, "sshd").unwrap().command, ["/usr/sbin/sshd", "-D"]);
        // After promotion each boot of that pair leaves /etc as it is.
        let promoted = snapshot(&tree.0.join("etc"));
        assert_eq!(prepare(&tree.0).unwrap(), Report::default());
        assert_eq!(snapshot(&tree.0.join("etc")), promoted);
    }

    #[test]
    fn an_unreadable_record_is_no_record() {
        for record in [&b"BREENIX-ETC 1\n"[..], b"BREENIX-ETC 1\nold\nnot a row\n", b"\xff\xfe"] {
            let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
            tree.put(&format!("etc/{SERVICES}"), R240_SERVICES);
            tree.put("etc/.breenix-factory", record);
            assert_eq!(prepare(&tree.0).unwrap(), Report::default());
            assert_eq!(tree.read(&format!("etc/{SERVICES}")), include_bytes!("service-tables/x86_64"));
            assert_eq!(parse_record(&tree.read("etc/.breenix-factory")).unwrap().0, "next");
        }
    }

    #[test]
    fn a_trial_whose_kept_table_names_a_program_its_image_lacks_does_not_commit() {
        let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
        for program in ["usr/bin/bwm", "usr/sbin/sshd", "sbin/init", "usr/sbin/blogd", "usr/sbin/ntp_client",
                        "sbin/mount", "bin/getty", "opt/site/agent"] {
            fs::create_dir_all(tree.0.join(program).parent().unwrap()).unwrap();
            tree.put(program, b"program");
        }
        let mut edited = R240_SERVICES.to_vec();
        edited.extend_from_slice(b"\n[site-agent]\ncommand = /opt/site/agent\n");
        tree.put(&format!("etc/{SERVICES}"), &edited);
        let current = snapshot(&tree.0.join("etc"));
        arm(&tree, "gen-next", false);
        assert_eq!(prepare(&tree.0).unwrap().conflicts, [SERVICES]);
        assert_eq!(fs::read_to_string(tree.0.join("run/breenix/etc-refused")).unwrap(),
                   "/etc/breenix/services [bsshd] /usr/sbin/bsshd\n");
        // The rollback that follows finds CURRENT's working table.
        assert_eq!(snapshot(&tree.0.join("etc")), current);
        // A kept table naming only programs the image has does not stop the trial.
        let merged = String::from_utf8(edited).unwrap().replace("bsshd", "sshd");
        tree.put(&format!("etc/{SERVICES}"), merged.as_bytes());
        assert_eq!(prepare(&tree.0).unwrap().conflicts, [SERVICES]);
        assert!(!tree.0.join("run/breenix/etc-refused").exists());
    }

    #[test]
    fn the_record_outranks_shipped_history_and_factory_outputs_never_replace_occupied_paths() {
        // The record names the R240's table. Removing its shares block makes
        // aed2a0da's table, which shipped history lists, but it is an edit.
        let tree = persistent_tree("next", include_bytes!("service-tables/x86_64"));
        let text = String::from_utf8(R240_SERVICES.to_vec()).unwrap();
        let edited = text.replace("# claim-lint:ok: restart is a setting parsed by libs/libbreenix/src/services.rs.\n[shares]\ncommand = /sbin/mount -a\nrestart = never\nneeds = network-up\n\n", "");
        assert!(shipped(SERVICES, edited.as_bytes(), &digest(edited.as_bytes())));
        tree.put(&format!("etc/{SERVICES}"), edited.as_bytes());
        tree.put("etc/.breenix-factory", format!("BREENIX-ETC 1\ncurrent\n{}\t{SERVICES}\n", digest(R240_SERVICES)).as_bytes());
        // The operator's merge copy from an earlier conflict, and files at the
        // names this code writes its scratch copies under.
        tree.put(&format!("etc/{SERVICES}.factory"), b"operator merge notes\n");
        for scratch in ["etc/breenix/.services.factory.reconcile-new", "etc/..breenix-factory.reconcile-new"] {
            tree.put(scratch, b"not this code's\n");
        }
        assert_eq!(prepare(&tree.0).unwrap().conflicts, [SERVICES]);
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), edited.as_bytes());
        assert_eq!(tree.read(&format!("etc/{SERVICES}.factory")), b"operator merge notes\n");
        assert_eq!(tree.read(&format!("etc/{SERVICES}.factory.1")), include_bytes!("service-tables/x86_64"));
        for scratch in ["etc/breenix/.services.factory.reconcile-new", "etc/..breenix-factory.reconcile-new"] {
            assert_eq!(tree.read(scratch), b"not this code's\n");
        }
        assert_eq!(parse_record(&tree.read("etc/.breenix-factory")).unwrap().0, "next");
    }

    #[test]
    fn a_missing_place_is_made_and_one_that_is_there_stays() {
        let tree = Tree::new();
        let (uid, gid) = fs::metadata(&tree.0).map(|meta| (meta.uid(), meta.gid())).unwrap();
        fs::create_dir_all(tree.0.join("var/run")).unwrap();
        fs::create_dir(tree.0.join("mnt")).unwrap();
        fs::set_permissions(tree.0.join("mnt"), fs::Permissions::from_mode(0o700)).unwrap();
        let table = format!("dir mnt 0755 {uid} {gid}\ndir run/lock 1777 {uid} {gid}\ndir var/log 0755 {uid} {gid}\n\
            file var/log/btmp 0600 {uid} {gid}\nfile etc/fstab 0644 {uid} {gid}\nlink var/lock /run/lock\nlink var/run /run\n\
            link run/resolv.conf /proc/net/pnp\nlink bin/x y\n");
        for _ in 0..2 { add_missing(&tree.0, &table).unwrap(); }
        let mode = |name: &str| fs::symlink_metadata(tree.0.join(name)).unwrap().mode() & 0o7777;
        assert_eq!([mode("mnt"), mode("run/lock"), mode("var/log/btmp")], [0o700, 0o1777, 0o600]);
        assert_eq!(fs::read_link(tree.0.join("var/lock")).unwrap(), Path::new("/run/lock"));
        assert_eq!(fs::read_link(tree.0.join("run/resolv.conf")).unwrap(), Path::new("/proc/net/pnp"));
        assert!(fs::symlink_metadata(tree.0.join("var/run")).unwrap().is_dir());
        assert!(!tree.0.join("etc/fstab").exists(), "the reconciliation brings it with its text");
        // Those of /etc are made after the reconciliation, which a trial only stages.
        let table = format!("dir etc 0755 {uid} {gid}\ndir etc/sudoers.d 0750 {uid} {gid}\nfile etc/fstab 0644 {uid} {gid}\n");
        add_missing(&tree.0, &table).unwrap();
        assert!(!tree.0.join("etc/sudoers.d").exists());
        for _ in 0..2 { complete(&tree.0, &table).unwrap(); }
        assert_eq!(mode("etc/sudoers.d"), 0o750);
        assert!(!tree.0.join("etc/fstab").exists());
    }

    #[test]
    fn a_machine_gets_the_groups_and_folders_of_new_programs() {
        let tree = Tree::new();
        let (uid, gid) = fs::metadata(&tree.0).map(|meta| (meta.uid(), meta.gid())).unwrap();
        for (name, text) in [("passwd", "root:x:0:0::/root:/bin/sh\n"), ("shadow", "root:*:::::::\n"), ("group", "root:x:0:\nmine:x:4:me\nmail:x:12:")] {
            tree.put(&format!("etc/{name}"), text.as_bytes());
        }
        fs::set_permissions(tree.0.join("etc/shadow"), fs::Permissions::from_mode(0o600)).unwrap();
        let table = format!("group daemon 1\ngroup adm 4\ngroup mail 8\ndir var 0755 {uid} {gid}\ndir var/spool 0755 {uid} {gid}\ndir var/spool/jobs 2770 {uid} {gid}\n");
        fs::create_dir(tree.0.join("var")).unwrap();
        for _ in 0..2 { complete(&tree.0, &table).unwrap(); }
        assert_eq!(fs::metadata(tree.0.join("var/spool/jobs")).unwrap().mode() & 0o7777, 0o2770);
        assert_eq!(tree.read("etc/group"), b"root:x:0:\nmine:x:4:me\nmail:x:12:\ndaemon:x:1:\n");
        // A name for display need not be UTF-8, which only a change of the accounts asks for.
        tree.put("etc/passwd", b"root:x:0:0:Ren\xe9:/root:/bin/sh\n");
        complete(&tree.0, &table).unwrap();
        assert!(complete(&tree.0, &format!("{table}group tty 5\n")).is_err());
    }

    /// Defect: /var/mail that somebody had made with mkdir stayed 0700 root:root, and at could not write a letter.
    /// A correction at each start then opened what an administrator had made private.
    #[test]
    fn a_folder_is_corrected_once_and_then_it_is_the_administrators() {
        let tree = Tree::new();
        let (uid, gid) = fs::metadata(&tree.0).map(|meta| (meta.uid(), meta.gid())).unwrap();
        // The folders' own group is one that the tests' user is in, too. A user in one group alone, as in the
        // tests' container, cannot give a folder another, and /var/mail stays as it is there.
        let groups = std::process::Command::new("id").arg("-G").output().unwrap().stdout;
        let groups = String::from_utf8(groups).unwrap();
        let own: u32 = groups.split_whitespace().map(|group| group.parse().unwrap()).find(|group| *group != gid).unwrap_or(gid);
        let table = format!("dir var 0755 {uid} {gid}\ndir var/mail 1777 {uid} {own}\ndir var/tmp 1777 {uid} {gid}\n\
            dir var/lock 1777 {uid} {gid}\ndir var/log 0755 {uid} {gid}\ndir var/jobs 2770 {uid} {own}\n");
        let set = |name: &str, mode| fs::set_permissions(tree.0.join("var").join(name), fs::Permissions::from_mode(mode)).unwrap();
        for (name, mode) in [("mail", 0o700), ("tmp", 0o700), ("lock", 0o755), ("log", 0o700), ("elsewhere", 0o700)] {
            fs::create_dir_all(tree.0.join("var").join(name)).unwrap();
            set(name, mode);
        }
        std::os::unix::fs::symlink("elsewhere", tree.0.join("var/jobs")).unwrap();
        let said = complete(&tree.0, &table).unwrap();
        let mail = format!("/var/mail had mode 0700 and root's group, and has mode 1777 and group {own} now");
        let lock = format!("/var/lock had mode 0755 and root's group, and has mode 1777 and group {gid} now");
        assert_eq!(said, if own == gid { vec![lock] } else { vec![mail, lock] });
        let rights = |name: &str| fs::symlink_metadata(tree.0.join("var").join(name)).map(|meta| (meta.mode() & 0o7777, meta.gid())).unwrap();
        // With root's group in the table, nothing tells a folder of mkdir from one that somebody made private.
        assert_eq!(["mail", "tmp", "lock", "log", "elsewhere"].map(rights),
                   [(if own == gid { 0o700 } else { 0o1777 }, own), (0o700, gid), (0o1777, gid), (0o700, gid), (0o700, gid)]);

        // Now they are the administrator's, even as mkdir would leave them.
        std::os::unix::fs::chown(tree.0.join("var/mail"), None, Some(gid)).unwrap();
        for (name, mode) in [("mail", 0o700), ("lock", 0o755)] { set(name, mode); }
        // A folder that a later table brings has its turn.
        fs::create_dir(tree.0.join("var/new")).unwrap();
        set("new", 0o755);
        let table = format!("{table}dir var/new 1777 {uid} {gid}\n");
        assert_eq!(complete(&tree.0, &table).unwrap().len(), 1);
        assert!(complete(&tree.0, &table).unwrap().is_empty());
        // Nor does init's work at a start open them.
        super::prepare(&tree.0, &table).unwrap();
        assert_eq!(["mail", "lock", "new"].map(rights), [(0o700, gid), (0o755, gid), (0o1777, gid)]);
        // Without its notes it opens nothing.
        tree.put("etc/.breenix-folders", b"\xff");
        assert!(complete(&tree.0, &table).is_err());
        assert_eq!(rights("mail"), (0o700, gid));
    }

    #[test]
    fn a_removed_at_deny_does_not_come_back() {
        let tree = Tree::new();
        tree.factory("at.deny", b"");
        tree.apply("old");
        assert_eq!(tree.read("etc/at.deny"), b"");
        fs::remove_file(tree.0.join("etc/at.deny")).unwrap();
        for generation in ["new", "newer"] {
            tree.apply(generation);
            assert!(!tree.0.join("etc/at.deny").exists());
        }
    }

    #[test]
    fn the_command_brings_new_defaults_to_a_persistent_root_and_no_accounts() {
        let tree = persistent_tree("one", include_bytes!("service-tables/x86_64"));
        tree.factory("profile", b"new");
        tree.factory("passwd", b"root:x:0:0::/root:/bin/sh\nfixture:x:1:1::/:/bin/sh\n");
        tree.put("etc/passwd", b"root:x:0:0::/root:/bin/sh\n");
        assert_eq!(reconcile_selected(&tree.0).unwrap(), Report::default());
        assert_eq!(tree.read("etc/profile"), b"new");
        assert_eq!(tree.read("etc/passwd"), b"root:x:0:0::/root:/bin/sh\n");
    }

    #[test]
    fn a_chosen_zone_outlasts_the_image_that_brings_localtime() {
        for (zone, linked) in [(&b"EST5EDT\n"[..], true), (b"UTC0\n", false)] {
            let tree = Tree::new();
            tree.factory(ZONE, b"EST5EDT\n");
            tree.apply("old");
            tree.put("etc/desktop-zone", zone);
            std::os::unix::fs::symlink("/zones/New_York", tree.0.join("usr/share/factory/etc/localtime")).unwrap();
            tree.apply("new");
            assert_eq!(fs::read_link(tree.0.join("etc/localtime")).is_ok(), linked);
        }
    }

    #[test]
    fn startup_clears_run_and_tmp_but_keeps_var() {
        let tree = Tree::new();
        fs::create_dir_all(tree.0.join("var/tmp")).unwrap();
        for path in ["tmp/stale", "run/stale", "var/tmp/keep"] { tree.put(path, b"sentinel"); }
        clear_volatile(&tree.0).unwrap();
        assert!(!tree.0.join("run/stale").exists() && !tree.0.join("tmp/stale").exists());
        assert_eq!(tree.read("var/tmp/keep"), b"sentinel");
    }
}
