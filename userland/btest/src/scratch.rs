use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

pub(super) const SCRATCH_LIMIT: u64 = 64 * 1024 * 1024;

pub(super) struct Scratch<'a> {
    pub(super) dir: &'a Path,
    pub(super) allowance: u64,
    pub(super) remaining: std::cell::Cell<u64>,
}

impl Scratch<'_> {
    // Charge the largest observed footprint once, even if a temporary
    // file disappears before the final comparison.
    pub(super) fn check(&self) -> Result<(), String> {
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
pub(super) fn charge_scratch(root: &Path, remaining: &mut u64) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let mut seen = std::collections::BTreeSet::new();
    let mut pending = vec![root.to_owned()];
    while let Some(path) = pending.pop() {
        let meta = match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            result => result?,
        };
        if meta.is_dir() {
            let entries = match fs::read_dir(path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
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

pub(super) fn remove_scratch(path: &Path) -> io::Result<()> {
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
