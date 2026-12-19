//! A supervised UFS mount under the private case directory. Never select
//! mounts by type for cleanup, since another suite may also be using UFS.
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
};
pub struct ScratchMount {
    path: PathBuf,
    server: Child,
    held: Option<File>,
    expect_detached: bool,
}
impl ScratchMount {
    pub fn start(root: &Path, binary: &Path, id: &str, out: &mut Vec<u8>) -> io::Result<Self> {
        let path = root.join("mnt");
        fs::create_dir(&path)?;
        let server = Command::new("/usr/libexec/breenix/memfsd_test")
            .arg(&path)
            .stdout(Stdio::piped())
            .spawn()?;
        let mut mount = Self {
            path,
            server,
            held: None,
            expect_detached: binary.ends_with("umount") && id != "excluded",
        };
        let mut line = [0; 6];
        mount
            .server
            .stdout
            .as_mut()
            .unwrap()
            .read_exact(&mut line)?;
        if &line != b"READY\n" || !mount.present()? {
            return Err(io::Error::other("missing scratch mount"));
        }
        if matches!(id, "lazy" | "force") {
            mount.held = Some(File::create(mount.path.join("held"))?)
        }
        if out == b"{device}\n" {
            let dev = fs::metadata(&mount.path)?.dev();
            let major = ((dev >> 8) & 4095) | ((dev >> 32) & 0xfffff000);
            let minor = (dev & 255) | ((dev >> 12) & 0xffffff00);
            *out = format!("{major}:{minor}\n").into_bytes()
        }
        Ok(mount)
    }
    fn present(&self) -> io::Result<bool> {
        Ok(bu_sys::mounts()?
            .iter()
            .any(|row| row.target == self.path.as_os_str() && row.kind == "ufs"))
    }
    pub fn verify(&self) -> io::Result<()> {
        if self.present()? == self.expect_detached {
            return Err(io::Error::other("unexpected scratch mount state"));
        }
        Ok(())
    }
}
impl Drop for ScratchMount {
    fn drop(&mut self) {
        self.held.take();
        let _ = bu_sys::unmount(self.path.as_os_str(), 2);
        if !matches!(self.server.try_wait(), Ok(Some(_))) {
            let _ = self.server.kill();
        }
        let _ = self.server.wait();
    }
}
