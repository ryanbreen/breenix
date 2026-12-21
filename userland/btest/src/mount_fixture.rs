//! A supervised UFS mount under the private suite directory. Cleanup selects
//! by path because another suite may also be using UFS.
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
        // A budget walk in the case directory can hold a directory lease
        // across detach. Keep the server's mount beside the umount case.
        let detach = binary.ends_with("umount");
        let path = if detach {
            root.with_extension("ufs")
        } else {
            root.join("mnt")
        };
        fs::create_dir(&path)?;
        let server = Command::new("/usr/libexec/breenix/memfsd_test")
            .arg(&path)
            .stdout(Stdio::piped())
            .spawn()
            .inspect_err(|_| {
                let _ = fs::remove_dir(&path);
            })?;
        let mut mount = Self {
            path,
            server,
            held: None,
            expect_detached: detach && detaches(id),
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
        if detach {
            std::os::unix::fs::symlink(&mount.path, root.join("mnt"))?;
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
/// Whether an umount case detaches the scratch mount. excluded filters the
/// mount out; missing names no mount, and all selects a type the table lacks.
/// The two missing-then-real cases stop at their unresolved first operand.
/// claim-lint:ok: `all` is a case id, userland/umount/suite/manifest.json
fn detaches(id: &str) -> bool {
    !matches!(
        id,
        "excluded" | "missing" | "all" | "missing-then-real" | "quiet-missing-then-real"
    )
}
#[test]
fn umount_cases_that_stop_before_detaching_keep_the_mount() {
    for id in [
        "excluded",
        "missing",
        "all",
        "missing-then-real",
        "quiet-missing-then-real",
    ] {
        assert!(!detaches(id), "{id}");
    }
    for id in ["lazy", "force", "selected"] {
        assert!(detaches(id), "{id}");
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
        let _ = fs::remove_dir(&self.path);
    }
}
