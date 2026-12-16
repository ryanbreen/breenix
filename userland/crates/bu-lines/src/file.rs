//! POSIX open(O_EXCL), link, rename and fsync. Check write access on the
//! original inode before using the directory's rename permission.
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Seek, Write},
    os::unix::fs::{fchown, FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn same(a: &Metadata, b: &Metadata) -> bool {
    (a.dev(), a.ino()) == (b.dev(), b.ino())
}

pub(crate) fn save_recovery(dir: &Path, current: &Path, bytes: &[u8]) -> io::Result<()> {
    let target = dir.join("ed.hup");
    // POSIX ed, Asynchronous Events: never write the remembered file.
    // Replace only stale regular copies, without following a destination link.
    match fs::symlink_metadata(&target) {
        Ok(old) if old.is_file() && !fs::metadata(current).is_ok_and(|m| same(&m, &old)) => {}
        Ok(_) => return Err(io::Error::other("Recovery path in use")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    let tmp = dir.join(format!(".bu-lines-{}", std::process::id()));
    let mut copy = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let guard = Stage(tmp);
    copy.write_all(bytes)?;
    copy.sync_all()?;
    fs::rename(&guard.0, target)
}

pub(crate) fn replace(
    path: &Path,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    // Follow descriptor links by opening them directly. A pipe may have
    // no canonical pathname, and streams cannot be staged or renamed.
    let old = match fs::metadata(path) {
        Ok(m) if !m.is_dir() => {
            let mut f = OpenOptions::new().write(true).open(path)?;
            let opened = f.metadata()?;
            let kind = opened.file_type();
            if kind.is_fifo() || kind.is_char_device() || kind.is_block_device() {
                return write(&mut f);
            }
            if !m.is_file() || !same(&m, &opened) {
                return Err(io::Error::other("File changed"));
            }
            Some((m, f))
        }
        Ok(_) => return Err(io::Error::other("Not a regular file")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(e),
    };
    let target = if fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
        fs::canonicalize(path)?
    } else {
        path.to_owned()
    };
    let tmp = target.with_file_name(format!(".bu-lines-{}", std::process::id()));
    if tmp == target {
        return Err(io::Error::other("Temporary name conflict"));
    }
    // open(2): private while staging existing content, normal creation
    // permissions filtered by umask for a new document.
    let mut stage = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(if old.is_some() { 0o600 } else { 0o666 })
        .open(&tmp)
    {
        Ok(stage) => stage,
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let Some((_, original)) = old else {
                return Err(e);
            };
            return in_place(&target, original, write);
        }
        Err(e) => return Err(e),
    };
    let guard = Stage(tmp);
    write(&mut stage)?;
    stage.sync_all()?;
    let Some((meta, original)) = old else {
        // Publish only if nobody created this name during the write.
        return fs::hard_link(&guard.0, &target);
    };
    let current = fs::symlink_metadata(&target)?;
    if !same(&current, &meta) || current.nlink() != meta.nlink() {
        return Err(io::Error::other("File changed"));
    }
    let new = stage.metadata()?;
    let owner = (meta.uid(), meta.gid());
    if meta.nlink() == 1
        && (owner == (new.uid(), new.gid()) || fchown(&stage, Some(owner.0), Some(owner.1)).is_ok())
    {
        // chmod(2): do not restore set-ID bits on modified content.
        stage.set_permissions(fs::Permissions::from_mode(meta.mode() & 0o777))?;
        return fs::rename(&guard.0, &target);
    }
    // Renaming one of several links would split them. Keep the inode,
    // defer truncation and retain the original bytes for error recovery.
    stage.rewind()?;
    in_place(&target, original, |f| io::copy(&mut stage, f).map(|_| ()))
}

fn in_place(
    target: &Path,
    mut original: File,
    write: impl FnOnce(&mut File) -> io::Result<()>,
) -> io::Result<()> {
    let mut source = File::open(target)?;
    if !same(&source.metadata()?, &original.metadata()?) {
        return Err(io::Error::other("File changed"));
    }
    let mut backup = Vec::new();
    source.read_to_end(&mut backup)?;
    let update = write(&mut original)
        .and_then(|()| original.stream_position())
        .and_then(|len| original.set_len(len))
        .and_then(|()| original.sync_all());
    if let Err(err) = update {
        original.rewind()?;
        original.write_all(&backup)?;
        original.set_len(backup.len() as u64)?;
        original.sync_all()?;
        return Err(err);
    }
    Ok(())
}
