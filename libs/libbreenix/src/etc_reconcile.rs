//! Reconcile generation defaults with shared /etc, using content hashes rather
//! than timestamps. Written from the generation protocol and POSIX rename rules.
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use crate::{accounts::policy, crypto::sha256::sha256};

const RECORD: &str = ".breenix-factory";

/// What a reconciliation changed that its caller reports.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// Files kept as local edits, each with a `.factory` sibling beside it.
    pub conflicts: Vec<String>,
    /// Factory account rows added back to the live account files, as
    /// `FILE NAME` (for example `passwd greeter`).
    pub restored: Vec<String>,
}

impl Report {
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
fn regular(path: &Path) -> Result<Vec<u8>> {
    let meta = io(fs::symlink_metadata(path), path)?;
    if !meta.is_file() || meta.len() > 1024 * 1024 {
        return Err(format!("{}: expected a bounded regular factory file", path.display()));
    }
    io(fs::read(path), path)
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
fn machine_owned(name: &str) -> bool {
    matches!(name, "passwd" | "group" | "shadow" | "sudo.policy" | "sudoers" | "login.defs")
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
        if meta.is_dir() { walk(&child, &relative, files)?; }
        else { files.insert(relative, (regular(&child)?, meta.mode() & 0o7777)); }
    }
    Ok(())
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
    fn parents(&mut self, root: &Path, name: &str) -> Result<PathBuf> {
        let mut path = root.to_path_buf();
        let parts: Vec<_> = Path::new(name).components().collect();
        if parts.iter().any(|p| !matches!(p, Component::Normal(_))) { return Err("unsafe factory path".into()); }
        for part in &parts[..parts.len().saturating_sub(1)] {
            path.push(part.as_os_str());
            if !exists(&path)? {
                self.change(|| io(fs::create_dir(&path), &path))?;
                self.change(|| io(fs::set_permissions(&path, fs::Permissions::from_mode(0o755)), &path))?;
                self.change(|| sync(path.parent().unwrap()))?;
            }
            if !io(fs::symlink_metadata(&path), &path)?.is_dir() { return Err("factory parent is not a directory".into()); }
        }
        Ok(root.join(name))
    }
    fn write(&mut self, path: &Path, bytes: &[u8], mode: u32) -> Result<()> {
        let scratch = path.with_file_name(format!(".{}.reconcile-new", path.file_name().unwrap().to_string_lossy()));
        if exists(&scratch)? { self.change(|| io(fs::remove_file(&scratch), &scratch))?; }
        let mut file = self.change(|| io(OpenOptions::new().write(true).create_new(true).mode(0o600).open(&scratch), &scratch))?;
        self.change(|| io(file.write_all(bytes), &scratch))?;
        self.change(|| io(file.set_permissions(fs::Permissions::from_mode(mode)), &scratch))?;
        self.change(|| io(file.sync_all(), &scratch))?;
        drop(file);
        self.change(|| io(fs::rename(&scratch, path), path))?;
        self.change(|| sync(path.parent().unwrap()))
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
    reconcile_root(root, generation, true, checkpoint)
}

/// `accounts` restores missing factory account rows. A writable persistent
/// root's account databases are the machine's, so its boots pass false.
fn reconcile_root(root: &Path, generation: &str, accounts: bool, checkpoint: &mut dyn FnMut() -> Result<()>) -> Result<Report> {
    let factory = root.join("usr/share/factory/etc");
    let etc = root.join("etc");
    let record = etc.join(RECORD);
    let previous = if exists(&record)? { parse_record(&regular(&record)?)? } else { (String::new(), BTreeMap::new()) };
    let mut files = BTreeMap::new();
    walk(&factory, "", &mut files)?;
    let restored = if accounts { crate::accounts::reconcile_system(root, checkpoint)? } else { Vec::new() };
    // Before the factory default could take the place of a local policy.
    migrate_sudo_policy(root)?;
    let mut writer = Writer(checkpoint);
    let mut conflicts = Vec::new();
    for (name, (bytes, mode)) in &files {
        if previous.0 == generation && !machine_owned(name) { continue; }
        let path = writer.parents(&etc, name)?;
        if matches!(name.as_str(), "passwd" | "group" | "shadow") { continue; }
        // The default could grant what the waiting policy does not.
        if name == "sudoers" && policy::unusable(root).is_some() { continue; }
        if !exists(&path)? { writer.write(&path, bytes, *mode)?; continue; }
        if machine_owned(name) { continue; }
        // A symlink or another kind is a local edit. Do not follow it.
        let existing = if io(fs::symlink_metadata(&path), &path)?.is_file() { Some(regular(&path)?) } else { None };
        let hash = existing.as_deref().map(digest);
        if hash.as_deref() == Some(digest(bytes).as_str()) { continue; }
        if hash.as_ref().is_some_and(|h| previous.1.get(name) == Some(h))
            || existing.as_deref().zip(hash.as_deref()).is_some_and(|(b, h)| shipped(name, b, h)) {
            writer.write(&path, bytes, *mode)?;
        } else {
            let sibling = path.with_file_name(format!("{}.factory", path.file_name().unwrap().to_string_lossy()));
            writer.write(&sibling, bytes, *mode)?;
            conflicts.push(name.clone());
        }
    }
    for (name, hash) in &previous.1 {
        if previous.0 == generation { break; }
        if files.contains_key(name) || machine_owned(name) { continue; }
        let path = writer.parents(&etc, name)?;
        if exists(&path)? && io(fs::symlink_metadata(&path), &path)?.is_file() && digest(&regular(&path)?) == *hash {
            writer.change(|| io(fs::remove_file(&path), &path))?;
            writer.change(|| sync(path.parent().unwrap()))?;
        }
    }
    let mut text = format!("BREENIX-ETC 1\n{}\n", generation);
    for (name, (bytes, _)) in &files { text.push_str(&format!("{}\t{}\n", digest(bytes), name)); }
    if previous.0 != generation || !exists(&record)? || regular(&record)? != text.as_bytes() {
        writer.write(&record, text.as_bytes(), 0o600)?;
    }
    Ok(Report { conflicts, restored })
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

/// Apply the table's `home` rows. A row whose account the image lacks is skipped.
fn link_home_commands(root: &Path) -> Result<()> {
    for line in crate::layout::TABLE.lines() {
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

pub fn prepare(root: &Path) -> Result<Report> {
    // A writable persistent root keeps its own layout metadata and accounts,
    // and its /etc outlives each image. Its factory files follow the same
    // rule as any root: unchanged defaults take the new image's, and local
    // edits stay, reported with a .factory sibling.
    if fs::read_to_string(root.join("proc/mounts")).is_ok_and(|mounts| mounts.lines().any(|line| {
        let mut fields = line.split_ascii_whitespace();
        fields.next().is_some_and(|source| source.starts_with("gen-"))
            && fields.next() == Some("/") && fields.next() == Some("breenfs")
            && fields.next().is_some_and(|options| options.split(',').next() == Some("rw"))
    })) {
        clear_volatile(root)?;
        let report = selected(root, false)?;
        link_home_commands(root)?;
        return Ok(report);
    }
    // Existing generations may predate new standard directories and log modes.
    // Account contents remain governed by the machine-owned reconciliation rule.
    for line in crate::layout::TABLE.lines() {
        let row: Vec<_> = line.split_whitespace().collect();
        if row.len() != 5 || !matches!(row[0], "dir" | "file") { continue; }
        let path = root.join(row[1]);
        let mode = u32::from_str_radix(row[2], 8).map_err(|_| "invalid layout mode")?;
        if row[0] == "dir" {
            if !exists(&path)? { io(fs::create_dir(&path), &path)?; }
            if !io(fs::symlink_metadata(&path), &path)?.is_dir() { return Err("layout directory is not a directory".into()); }
            io(fs::set_permissions(&path, fs::Permissions::from_mode(mode)), &path)?;
            io(std::os::unix::fs::chown(&path, Some(0), Some(0)), &path)?;
        } else if row[1].starts_with("var/") {
            if !exists(&path)? { io(OpenOptions::new().write(true).create_new(true).mode(mode).open(&path), &path)?; }
            if !io(fs::symlink_metadata(&path), &path)?.is_file() { return Err("layout log is not a regular file".into()); }
            io(fs::set_permissions(&path, fs::Permissions::from_mode(mode)), &path)?;
            io(std::os::unix::fs::chown(&path, Some(0), Some(4)), &path)?;
        }
    }
    clear_volatile(root)?;
    let report = reconcile_selected(root)?;
    link_home_commands(root)?;
    Ok(report)
}

/// Reconcile configuration without clearing live runtime state. This is also
/// the public etc-reconcile command's entry point after an administrator edit.
pub fn reconcile_selected(root: &Path) -> Result<Report> {
    selected(root, true)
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
    reconcile_root(root, generation.trim(), accounts, &mut || Ok(()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    static NEXT: AtomicUsize = AtomicUsize::new(0);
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
        assert!(!tree.0.join("etc/gone").exists());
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
            // An earlier v2 boot may have recorded new defaults but kept v1 bytes.
            tree.put(&format!("etc/{}", name), legacy_default(name).unwrap());
        }
        tree.apply("v2-repair");
        for name in ["bshrc", "hotkeys.conf"] {
            assert_eq!(tree.read(&format!("etc/{}", name)), b"new locations");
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
    const SERVICES: &str = "breenix/services";

    /// A writable persistent root as init sees it: BreenFS generation `/`,
    /// mounted read-write, with the image's factory tree and identity.
    fn persistent_tree(generation: &str, table: &[u8]) -> Tree {
        let tree = Tree::new();
        for name in ["proc", "etc/breenix", "usr/share/factory/etc/breenix"] { fs::create_dir_all(tree.0.join(name)).unwrap(); }
        tree.put("proc/mounts", format!("gen-{generation} / breenfs rw,relatime 0 0\n").as_bytes());
        tree.put("usr/share/factory/generation", format!("{generation}\n").as_bytes());
        tree.factory(SERVICES, table);
        tree
    }
    fn service(tree: &Tree, name: &str) -> Option<crate::services::Service> {
        let (services, problems) = crate::services::load(&tree.0);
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
        assert!(service(&tree, "bssh-oracle").unwrap().needs.iter().any(|need| need.name() == "sshd"));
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
        // That boot recorded what it installed, so a later table that no
        // history lists replaces it on the next upgrade.
        assert_eq!(parse_record(&tree.read("etc/.breenix-factory")).unwrap().0, "next");
        tree.factory(SERVICES, b"[sshd]\ncommand = /usr/sbin/sshd -D\n");
        tree.put("usr/share/factory/generation", b"later\n");
        assert_eq!(prepare(&tree.0).unwrap().conflicts, ["bshrc"]);
        assert_eq!(tree.read(&format!("etc/{SERVICES}")), b"[sshd]\ncommand = /usr/sbin/sshd -D\n");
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
