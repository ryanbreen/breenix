//! GNU tar 1.35 §4.4.2, Overwrite Control, and Writing to an External
//! Program. The suite's command and stdout captures fix the byte streams.
use super::*;
use std::ffi::OsStr;
use std::os::unix::process::ExitStatusExt;
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Default)]
pub(crate) struct Policy {
    pub(super) choice: Option<&'static str>,
    pub(super) recursive: bool,
    pub same_owner: bool,
    pub top: Option<Vec<u8>>,
    pub(crate) keep_link: bool,
    ignore_error: bool,
    pub mask: bool,
    pub(super) delay: bool,
    pub touch: bool,
    pub stdout: bool,
    pub command: Option<Vec<u8>>,
}

impl Policy {
    pub fn existing(&mut self, name: &'static str) -> Result<()> {
        if let Some(old) = self.choice {
            if name != old {
                return Err(io::Error::other(format!(
                    "'--{name}' cannot be used with '--{old}'\nTry 'tar --help' or 'tar --usage' for more information."
                )));
            }
        }
        self.choice = Some(name);
        Ok(())
    }

    pub fn flag(&mut self, key: &[u8]) -> Result<bool> {
        match key {
            b"keep-old-files" => self.existing("keep-old-files")?,
            b"skip-old-files" => self.existing("skip-old-files")?,
            b"keep-newer-files" => self.existing("keep-newer-files")?,
            b"overwrite" => self.existing("overwrite")?,
            b"no-overwrite-dir" => self.existing("no-overwrite-dir")?,
            b"unlink-first" => self.existing("unlink-first")?,
            b"recursive-unlink" => self.recursive = true,
            b"overwrite-dir" => self.existing("overwrite-dir")?,
            b"keep-directory-symlink" => self.keep_link = true,
            b"no-delay-directory-restore" => self.delay = false,
            b"ignore-command-error" => self.ignore_error = true,
            b"no-ignore-command-error" => self.ignore_error = false,
            b"delay-directory-restore" => self.delay = true,
            b"touch" => self.touch = true,
            b"to-stdout" => self.stdout = true,
            _ => return Ok(false),
        }
        Ok(true)
    }

    // GNU tar manual, --one-top-level. Strip a recognized compression
    // suffix first, then the archive extension, keeping the basename in bytes.
    pub fn resolve_top(&mut self, archive: &[u8], absolute: bool) -> Result<()> {
        let Some(top) = &mut self.top else {
            return Ok(());
        };
        if absolute {
            return Err(io::Error::other(format!(
                "'--one-top-level' cannot be used with '--absolute-names'\n{}",
                tar::blocking::USAGE
            )));
        }
        if top.is_empty() {
            let base = archive.rsplit(|&b| b == b'/').next().unwrap_or_default();
            let plain = if filter::suffix(base).is_some() {
                let dot = base.iter().rposition(|&b| b == b'.').unwrap();
                &base[..dot]
            } else {
                base
            };
            let name = plain.strip_suffix(b".tar").unwrap_or(plain);
            if matches!(name, b"" | b"." | b"..") || name == base {
                return Err(io::Error::other(format!(
                    "Cannot deduce top-level directory name; please set it explicitly with --one-top-level=DIR\n{}", tar::blocking::USAGE
                )));
            }
            *top = name.to_vec();
        }
        // Normalize separators and dots for prefix matching. Leave the
        // root and parent components to filesystem lookup, including links.
        let normalized: std::path::PathBuf = path(top)
            .components()
            .filter(|c| *c != std::path::Component::CurDir)
            .collect();
        *top = normalized.as_os_str().as_bytes().to_vec();
        if top.is_empty() {
            top.push(b'.');
        }
        Ok(())
    }

    pub fn relative(&self, name: &mut Vec<u8>) {
        if let Some(top) = &self.top {
            if name == top {
                name.clear();
            } else if name
                .strip_prefix(top.as_slice())
                .is_some_and(|s| s.starts_with(b"/"))
            {
                name.drain(..=top.len());
            }
        }
    }

    pub fn streaming(&self) -> bool {
        self.stdout || self.command.is_some()
    }

    pub fn stream(&self, o: &Options, e: &Entry, r: &mut impl Read) -> Result<()> {
        if e.kind() != FILE || e.hard {
            return Ok(());
        }
        let Some(script) = self.command.as_ref().filter(|_| !self.stdout) else {
            return payload(e, r, &mut io::stdout().lock());
        };
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(io::Error::other)?;
        let fallback = (now.as_secs() as i64, i64::from(now.subsec_nanos()));
        // Only the operator's command is shell text. The GNU tar 1.35
        // command capture gives both name slots the transformed name.
        let mut cmd = Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(OsStr::from_bytes(script))
            .current_dir(o.dir.as_path())
            .env("TAR_FILETYPE", "f")
            .env("TAR_MODE", format!("0{:o}", e.mode & 0o7777))
            .env("TAR_FILENAME", OsStr::from_bytes(&e.name))
            .env("TAR_REALNAME", OsStr::from_bytes(&e.name))
            .env("TAR_UID", e.uid.to_string())
            .env("TAR_GID", e.gid.to_string())
            .env("TAR_SIZE", e.size.to_string())
            .env("TAR_MTIME", stamp(e.mtime))
            .env("TAR_ATIME", stamp(e.atime.unwrap_or(fallback)))
            .env("TAR_CTIME", stamp(e.ctime.unwrap_or(fallback)))
            .env("TAR_ARCHIVE", OsStr::from_bytes(&o.archive))
            .env("TAR_FORMAT", e.tar_format)
            .env("TAR_BLOCKING_FACTOR", (o.blocking.size / 512).to_string())
            .env("TAR_VOLUME", "1")
            .env("TAR_VERSION", env!("CARGO_PKG_VERSION"));
        for (key, bytes) in [("TAR_UNAME", &e.user), ("TAR_GNAME", &e.group)] {
            if bytes.is_empty() {
                cmd.env_remove(key);
            } else {
                cmd.env(key, OsStr::from_bytes(bytes));
            }
        }
        io::stdout().flush()?;
        let mut child = cmd.stdin(Stdio::piped()).spawn()?;
        let written = payload(e, r, &mut child.stdin.take().expect("piped input"));
        let status = child.wait()?;
        if !status.success() && !self.ignore_error {
            let id = child.id();
            if let Some(sig) = status.signal() {
                eprintln!("tar: {id}: Child terminated by signal {sig}");
            } else {
                eprintln!(
                    "tar: {id}: Child returned status {}",
                    status.code().unwrap_or_default()
                );
            }
            return Err(failed());
        }
        // An intentionally short reader is allowed. The caller drains the body.
        match written {
            Err(err) if err.kind() == io::ErrorKind::BrokenPipe => Ok(()),
            other => other,
        }
    }
}

fn stamp((sec, nanos): (i64, i64)) -> String {
    if nanos == 0 {
        return sec.to_string();
    }
    // POSIX timespec stores the fraction as a nonnegative offset.
    if sec < 0 {
        format!("-{}.{:09}", -(sec + 1), 1_000_000_000 - nanos)
    } else {
        format!("{sec}.{nanos:09}")
    }
}

fn payload(e: &Entry, r: &mut impl Read, w: &mut impl Write) -> Result<()> {
    let Some(spans) = &e.spans else {
        return exact(r, w, e.stored);
    };
    // Entry::validate has checked disjoint extents against the logical size.
    let mut pos = 0;
    for &(off, len) in spans {
        zeros(w, off - pos)?;
        exact(r, w, len)?;
        pos = off + len;
    }
    zeros(w, e.size - pos)
}

pub(super) fn failed() -> io::Error {
    bad("Exiting with failure status due to previous errors")
}
