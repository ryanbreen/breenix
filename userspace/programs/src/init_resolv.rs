//! /run/resolv.conf: what the network tells the kernel (/proc/net/pnp), as a plain file. /etc/resolv.conf is a
//! link to it (etc_reconcile.rs). Init writes it when the network's answer changes, so what a person writes there
//! holds until then, as on Debian where a DHCP client owns the file. Init does nothing in /etc for this.

use std::fs::{self, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

const HEAD: &str = "# Init writes /run/resolv.conf again whenever the network's answer changes; \
    for servers of your own, put a file in place of the link /etc/resolv.conf.\n";

/// Write `file` whole if what `source` says is not what `last` has, which is what was written before.
/// Whether it did.
pub fn keep(file: &Path, source: &Path, last: &mut Option<String>) -> io::Result<bool> {
    let told = fs::read_to_string(source)?;
    if last.as_ref() == Some(&told) { return Ok(false); }
    let fresh = file.with_file_name(".resolv.conf.new");
    let _ = fs::remove_file(&fresh);
    let mut out = OpenOptions::new().write(true).create_new(true).mode(0o644).open(&fresh)?;
    out.set_permissions(Permissions::from_mode(0o644))?;
    out.write_all([HEAD, &told].concat().as_bytes())?;
    fs::rename(&fresh, file)?;
    *last = Some(told);
    Ok(true)
}

#[cfg(target_os = "breenix")]
pub use watch::Names;

#[cfg(target_os = "breenix")]
mod watch {
    use super::{fs, Path};
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};

    /// A lease or a router can name other servers while the addresses stay, and of that there is no notice.
    const EVERY_MS: u64 = 60_000;
    /// The kernel tells of a new address a moment before the lease is in /proc.
    const AGAIN_MS: u64 = 1_000;

    extern "C" {
        fn socket(family: i32, kind: i32, protocol: i32) -> i32;
        fn bind(fd: i32, address: *const u32, length: u32) -> i32;
    }

    /// Looks at a notice of addresses and routes (rtnetlink(7)), a moment after it, and once a minute.
    pub struct Names {
        notices: Option<fs::File>,
        due_ms: u64,
        last: Option<String>,
        failed: bool,
    }

    impl Names {
        pub fn new() -> Self {
            const AF_NETLINK: i32 = 16;
            const RAW_NONBLOCK_CLOEXEC: i32 = 3 | 0o4000 | 0o2000000;
            /// The addresses and the routes of IPv4 and of IPv6.
            const GROUPS: u32 = 0x10 | 0x40 | 0x100 | 0x400;
            // SAFETY: the calls read the 12 bytes of the address, and the descriptor is this function's own.
            let notices = unsafe {
                let fd = socket(AF_NETLINK, RAW_NONBLOCK_CLOEXEC, 0);
                (fd >= 0).then(|| fs::File::from_raw_fd(fd))
                    .filter(|_| bind(fd, [AF_NETLINK as u32, 0, GROUPS].as_ptr(), 12) == 0)
            };
            Self { notices, due_ms: 0, last: None, failed: false }
        }

        pub fn descriptor(&self) -> Option<i32> {
            self.notices.as_ref().map(AsRawFd::as_raw_fd)
        }

        /// The time of the next look that no notice tells of.
        pub fn next_ms(&self) -> u64 {
            self.due_ms
        }

        /// Look if it is time, and give what there is to say.
        pub fn look(&mut self, now: u64) -> Option<String> {
            let noticed = self.noticed();
            if !noticed && now < self.due_ms { return None; }
            self.due_ms = now + if noticed { AGAIN_MS } else { EVERY_MS };
            let kept = super::keep(Path::new("/run/resolv.conf"), Path::new("/proc/net/pnp"), &mut self.last);
            let failed = std::mem::replace(&mut self.failed, kept.is_err());
            match kept {
                Ok(true) => Some("[init] /run/resolv.conf has the network's answer".into()),
                Err(e) if !failed => Some(format!("[init] /run/resolv.conf: {e}")),
                _ => None,
            }
        }

        fn noticed(&mut self) -> bool {
            let Some(notices) = &mut self.notices else { return false };
            let mut bytes = [0u8; 4096];
            let mut any = false;
            // An error other than "nothing there" says that some were lost.
            for _ in 0..64 {
                if notices.read(&mut bytes).is_err_and(|e| e.kind() == std::io::ErrorKind::WouldBlock) { break; }
                any = true;
            }
            any
        }
    }
}
