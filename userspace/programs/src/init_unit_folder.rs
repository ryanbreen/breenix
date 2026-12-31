//! The folder in which init makes a socket, a FIFO, or a link of a socket unit, and removes it again.
//!
//! Such a folder can be a service's own, and a service that is broken into could put a link in its place while init is
//! at work. So init walks to it from the root by open folders, and what it does there goes by the open folder that it
//! found. A link on the way counts only when root owns it, in a folder where nobody else can put another in its place.
//! No folder of a share is opened: its server can be slow or gone, and init would wait for it.

use std::ffi::{CString, OsStr, OsString};
use std::io::{Error, ErrorKind, Result};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{FileTypeExt, MetadataExt};
use std::os::unix::io::{AsRawFd, FromRawFd};
use std::path::{Component, Path, PathBuf};

use libbreenix::fs::{O_NOFOLLOW, O_PATH};

use super::child::call;

const O_CLOEXEC: u64 = 0o2_000_000;
const NOFOLLOW: u64 = 0x100;
const EMPTY_PATH: u64 = 0x1000;
/// As many links as open(2) follows.
pub const LINKS: usize = 40;

/// A name in a folder that is open.
pub struct Place {
    folder: std::fs::File,
    name: CString,
    /// The path without links, as long as nobody but root can make it lead elsewhere.
    fixed: Option<PathBuf>,
}

fn held(around: u64, name: &OsStr) -> Result<std::fs::File> {
    let name = CString::new(name.as_bytes())?;
    let opened = call("openat", &[around, name.as_ptr() as u64, u64::from(O_PATH | O_NOFOLLOW) | O_CLOEXEC, 0])?;
    // SAFETY: the call has just made this descriptor.
    Ok(unsafe { std::fs::File::from_raw_fd(opened as i32) })
}

/// Nobody but root can put something else in the place of what root has in this folder.
fn is_roots(folder: &std::fs::File) -> Result<bool> {
    let there = folder.metadata()?;
    Ok(there.uid() == 0 && (there.mode() & 0o022 == 0 || there.mode() & 0o1000 != 0))
}

/// The parts of a path from the last to the first.
pub fn parts(path: &Path) -> impl Iterator<Item = OsString> + '_ {
    let part = |part: Component| match part { Component::Normal(name) => Some(name.to_os_string()), Component::ParentDir => Some("..".into()), _ => None };
    path.components().rev().filter_map(part)
}

fn joined(way: &[(std::fs::File, OsString)]) -> PathBuf {
    way.iter().skip(1).fold(PathBuf::from("/"), |all, (_, part)| all.join(part))
}

impl Place {
    /// Where an absolute path leads to. Folders that are missing are made with this mode, if there is one. `is_shared`
    /// says whether a path without links is on a share, where the way ends.
    pub fn find(path: &str, make: Option<u32>, is_shared: &dyn Fn(&Path) -> bool) -> Result<Self> {
        let open_to = |path: &Path| if is_shared(path) { Err(Error::other(format!("{} is on a share, where no socket can be", path.display()))) } else { Ok(()) };
        let path = Path::new(path);
        let (Some(around), Some(name)) = (path.parent(), path.file_name()) else { return Err(Error::from_raw_os_error(22)) };
        let mut way = vec![(held(-100i64 as u64, OsStr::new("/"))?, OsString::new())];
        let mut left: Vec<OsString> = parts(around).collect();
        let mut links = 0;
        while let Some(part) = left.pop() {
            if part == ".." {
                if way.len() > 1 { way.pop(); }
                continue;
            }
            let Some((folder, _)) = way.last() else { break };
            open_to(&joined(&way).join(&part))?;
            let at = folder.as_raw_fd() as u64;
            let title = CString::new(part.as_bytes())?;
            let next = match (held(at, &part), make) {
                (Err(why), Some(mode)) if why.kind() == ErrorKind::NotFound => {
                    match call("mkdirat", &[at, title.as_ptr() as u64, mode.into()]) {
                        Err(why) if why.kind() != ErrorKind::AlreadyExists => return Err(why),
                        _ => held(at, &part)?,
                    }
                }
                (next, _) => next?,
            };
            let there = next.metadata()?;
            if there.is_symlink() {
                links += 1;
                if links > LINKS { return Err(Error::from_raw_os_error(40)); }
                if there.uid() != 0 || !is_roots(folder)? {
                    return Err(Error::other(format!("{} is a link that somebody other than root could have made", joined(&way).join(&part).display())));
                }
                let mut target = vec![0u8; 4096];
                let length = call("readlinkat", &[at, title.as_ptr() as u64, target.as_mut_ptr() as u64, 4096])? as usize;
                target.truncate(length);
                let target = PathBuf::from(OsString::from_vec(target));
                if target.is_absolute() { way.truncate(1); }
                left.extend(parts(&target));
                continue;
            }
            if !there.is_dir() { return Err(Error::from_raw_os_error(20)); }
            way.push((next, part));
        }
        let mut fixed = true;
        for (folder, _) in &way { fixed &= is_roots(folder)?; }
        let whole = joined(&way).join(name);
        open_to(&whole)?;
        let Some((folder, _)) = way.pop() else { return Err(Error::from_raw_os_error(2)) };
        Ok(Self { folder, name: CString::new(name.as_bytes())?, fixed: fixed.then_some(whole) })
    }

    /// The open folder and the name, for the calls that take both.
    pub fn at(&self) -> [u64; 2] {
        [self.folder.as_raw_fd() as u64, self.name.as_ptr() as u64]
    }

    /// A path for the calls that take only one.
    pub fn path(&self) -> Vec<u8> {
        match &self.fixed {
            Some(path) => path.as_os_str().as_bytes().to_vec(),
            None => [format!("/proc/self/fd/{}/", self.folder.as_raw_fd()).as_bytes(), self.name.as_bytes()].concat(),
        }
    }

    fn is(&self, kind: &dyn Fn(std::fs::FileType) -> bool) -> bool {
        held(self.at()[0], OsStr::from_bytes(self.name.as_bytes())).and_then(|there| there.metadata()).is_ok_and(|there| kind(there.file_type()))
    }

    /// Remove the socket or the FIFO of this name, and nothing else.
    pub fn remove(&self) {
        if self.is(&|kind| kind.is_socket() || kind.is_fifo()) { let _ = self.unlink(); }
    }

    fn unlink(&self) -> Result<()> {
        let [folder, name] = self.at();
        call("unlinkat", &[folder, name, 0]).map(|_| ())
    }

    pub fn remove_link(&self) {
        if self.is(&|kind| kind.is_symlink()) { let _ = self.unlink(); }
    }

    pub fn link_to(&self, target: &str) -> Result<()> {
        self.remove_link();
        let target = CString::new(target)?;
        let [folder, name] = self.at();
        call("symlinkat", &[target.as_ptr() as u64, folder, name]).map(|_| ())
    }

    /// Give the socket of this name to an account: what has the name now, and only if it is a socket.
    pub fn give_socket(&self, uid: u32, gid: u32) -> Result<()> {
        let there = held(self.at()[0], OsStr::from_bytes(self.name.as_bytes()))?;
        if !there.metadata()?.file_type().is_socket() { return Err(Error::from_raw_os_error(17)); }
        call("fchownat", &[there.as_raw_fd() as u64, c"".as_ptr() as u64, uid.into(), gid.into(), EMPTY_PATH | NOFOLLOW]).map(|_| ())
    }
}
