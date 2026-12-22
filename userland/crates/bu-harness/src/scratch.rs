use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub const SCRATCH_LIMIT: u64 = 64 * 1024 * 1024;

pub struct Scratch<'a> {
    pub dir: &'a Path,
    pub allowance: u64,
    pub remaining: std::cell::Cell<u64>,
}

impl Scratch<'_> {
    // Charge the largest observed footprint once, even if a temporary
    // file disappears before the final comparison.
    pub fn check(&self) -> Result<(), String> {
        let mut left = self.allowance;
        if let Err(e) = charge_scratch(self.dir, &mut left) {
            self.remaining.set(0);
            return Err(format!("scratch: {e}"));
        }
        self.remaining.set(self.remaining.get().min(left));
        Ok(())
    }
}

// stat(2) reports allocated space in 512-byte blocks, excluding sparse
// holes. Charge each hard-linked file once.
pub fn charge_scratch(root: &Path, remaining: &mut u64) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mut seen = std::collections::BTreeSet::new();
    let mut pending = vec![root.to_owned()];
    // The walk polls while the case runs, so a directory can be renamed away
    // or exchanged with a file (exch) after it is listed: its queued entries
    // then name no file, or pass through a file. The next poll, or the check
    // after exit, sees the tree as it settled.
    let moved = |e: &io::Error| {
        matches!(e.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory)
    };
    while let Some(path) = pending.pop() {
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if moved(&e) => continue,
            result => result?,
        };
        if meta.is_dir() {
            let entries = match fs::read_dir(path) {
                Err(e) if moved(&e) => continue,
                result => result?,
            };
            for entry in entries {
                pending.push(entry?.path());
            }
        } else if meta.is_file() && (meta.nlink() == 1 || seen.insert((meta.dev(), meta.ino()))) {
            *remaining = remaining
                .checked_sub(meta.blocks().saturating_mul(512))
                .ok_or_else(|| io::Error::other("suite scratch exceeds 64 MiB"))?;
        }
    }
    Ok(())
}

pub fn remove_scratch(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            // A case can make its directories read-only or remove traversal.
            fs::set_permissions(path, Permissions::from_mode(0o700))?;
            for child in fs::read_dir(path)? {
                remove_scratch(&child?.path())?;
            }
            fs::remove_dir(path)
        }
        Ok(_) => fs::remove_file(path),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

#[test]
fn suite_budget_counts_allocated_blocks_and_never_follows_links() {
    use std::fs::File;
    use std::io::Write;
    use std::os::unix::fs::{symlink, MetadataExt};
    let dir = std::env::temp_dir().join(format!("budget-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let file = dir.join("sparse");
    let mut stream = File::create(&file).unwrap();
    stream.set_len(1 << 33).unwrap();
    stream.write_all(b"x").unwrap();
    fs::hard_link(&file, dir.join("alias")).unwrap();
    symlink("..", dir.join("up")).unwrap();
    let mut remaining = stream.metadata().unwrap().blocks() * 512;
    assert!(remaining > 0 && remaining < 64 * 1024 * 1024);
    charge_scratch(&dir, &mut remaining).unwrap();
    assert_eq!(remaining, 0);
    assert!(charge_scratch(&dir, &mut remaining).is_err());
    remove_scratch(&dir).unwrap();
}
