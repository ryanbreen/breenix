//! /etc/resolv.conf(5) from what the network tells the kernel (/proc/net/pnp), as a DHCP client writes it on
//! Debian, until somebody changes the file. Its first line has a sum of the others, by which init knows its own.
//!
//! An image starts with a link to /proc/net/pnp. Nobody can write to that, so init puts a file in its place.

use std::fs::{self, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

const HEAD: &str = "# From the network, by init. Once this file is changed, init leaves it alone. ";

/// The file for what the network `told`, with its FNV-1a sum.
fn made(told: &str) -> String {
    let sum = told.bytes().fold(0x811c_9dc5u32, |sum, byte| (sum ^ u32::from(byte)).wrapping_mul(0x0100_0193));
    format!("{HEAD}{sum:08x}\n{told}")
}

/// Whether init wrote `text`, and nobody changed it since.
fn own(text: &str) -> bool {
    text.split_once('\n').is_some_and(|(_, told)| made(told) == text)
}

/// Bring `file` up to what `source` says, if it is init's. Whether that changed it.
pub fn keep(file: &Path, source: &Path) -> io::Result<bool> {
    let told = fs::read_to_string(source)?;
    // Before a lease, and without a network, the servers of the last one stay.
    if !told.lines().any(|line| line.starts_with("nameserver ")) {
        return Ok(false);
    }
    let text = made(&told);
    let replace = match fs::read_link(file) {
        Ok(target) => target == source,
        Err(_) => match fs::read(file) {
            Ok(old) => old != text.as_bytes() && std::str::from_utf8(&old).is_ok_and(own),
            Err(e) if e.kind() == ErrorKind::NotFound => true,
            Err(e) => return Err(e),
        },
    };
    if replace {
        let fresh = file.with_file_name(".resolv.conf.init");
        let _ = fs::remove_file(&fresh);
        let mut out = OpenOptions::new().write(true).create_new(true).mode(0o644).open(&fresh)?;
        out.write_all(text.as_bytes())?;
        out.sync_all()?;
        fs::rename(&fresh, file)?;
    }
    Ok(replace)
}

#[cfg(target_os = "breenix")]
pub use watch::Names;

#[cfg(target_os = "breenix")]
mod watch {
    use super::{fs, Path};
    use std::io::Read;
    use std::os::fd::{AsRawFd, FromRawFd};

    /// A lease can bring other servers and keep the address, of which there is no notice.
    const EVERY_MS: u64 = 60_000;
    /// The kernel tells of a new address a moment before the lease is in /proc.
    const AGAIN_MS: u64 = 1_000;

    extern "C" {
        fn socket(family: i32, kind: i32, protocol: i32) -> i32;
        fn bind(fd: i32, address: *const u32, length: u32) -> i32;
    }

    /// Looks after a notice of addresses and routes (rtnetlink(7)), and at a pass that comes a minute after the
    /// last look.
    pub struct Names {
        notices: Option<fs::File>,
        /// A look is due from this time on.
        due_ms: u64,
        /// One that needs a pass of its own.
        again: bool,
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
            Self { notices, due_ms: 0, again: false, failed: false }
        }

        pub fn descriptor(&self) -> Option<i32> {
            self.notices.as_ref().map(AsRawFd::as_raw_fd)
        }

        /// The time of a look that no event tells of.
        pub fn next_ms(&self) -> Option<u64> {
            self.again.then_some(self.due_ms)
        }

        /// Look if it is time, and give what there is to say.
        pub fn look(&mut self, now: u64) -> Option<String> {
            let noticed = self.noticed();
            if !noticed && now < self.due_ms { return None; }
            (self.due_ms, self.again) = if noticed { (now + AGAIN_MS, true) } else { (now + EVERY_MS, false) };
            let kept = super::keep(Path::new("/etc/resolv.conf"), Path::new("/proc/net/pnp"));
            let failed = std::mem::replace(&mut self.failed, kept.is_err());
            match kept {
                Ok(true) => Some("[init] /etc/resolv.conf has the network's name servers".into()),
                Err(e) if !failed => Some(format!("[init] /etc/resolv.conf: {e}")),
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
