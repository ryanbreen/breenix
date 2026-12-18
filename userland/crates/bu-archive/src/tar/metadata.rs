//! GNU tar manual 4.3.1 (overrides) and 8 (atime).
use super::*;
use std::cell::RefCell;
use std::fs::{self, File, Metadata};
use std::os::unix::fs::MetadataExt;
use std::path::PathBuf;

#[derive(Default, PartialEq)]
pub(crate) enum Sort {
    #[default]
    None,
    Name,
    Inode,
}

#[derive(Default, PartialEq)]
enum Atime {
    #[default]
    Normal,
    Replace,
    System,
}

#[derive(Default)]
pub(crate) struct Settings {
    owners: idmap::Map,
    groups: idmap::Map,
    owner: Option<Vec<u8>>,
    group: Option<Vec<u8>>,
    mode: Option<String>,
    date: Option<Vec<u8>>,
    time: Option<(i64, i64)>,
    clamp: bool,
    pub sort: Sort,
    atime: Atime,
    pub(crate) remove: bool,
    pending: RefCell<Vec<Source>>,
    pub raw: bool,
    pub(super) version: sparse::Version,
    pub pax: keywords::Keywords,
}

const USAGE: &str = "\nTry 'tar --help' or '/usr/bin/tar --usage' for more information.";
pub(crate) fn usage(message: &str) -> io::Error {
    io::Error::other(format!("{message}{USAGE}"))
}

pub(crate) fn choice(value: &[u8], key: &str, values: &[&str]) -> Result<usize> {
    let mut found = values
        .iter()
        .enumerate()
        .filter(|(_, s)| s.as_bytes().starts_with(value));
    if let (Some((index, _)), None) = (found.next(), found.next()) {
        return Ok(index);
    }
    use bu_bytes::ByteSlice;
    let mut text = format!(
        "invalid argument ‘{}’ for ‘--{key}’\nValid arguments are:",
        value.diagnostic()
    );
    for item in values {
        text.push_str(&format!("\n  - ‘{item}’"));
    }
    Err(io::Error::other(text))
}

fn account(arg: &[u8], table: &str) -> Result<(Option<Vec<u8>>, Option<u32>)> {
    use bu_bytes::ByteSlice;
    let (name, id) = if let Some(pos) = arg.iter().position(|&c| c == b':') {
        (&arg[..pos], &arg[pos + 1..])
    } else if arg.iter().all(u8::is_ascii_digit) {
        (&[][..], arg)
    } else {
        (arg, &[][..])
    };
    let id = if !id.is_empty() {
        Some(digits(id, 10).and_then(number).map_err(|_| {
            io::Error::other(format!(
                "{}: Invalid owner or group ID\ntar: Error is not recoverable: exiting now",
                id.diagnostic()
            ))
        })?)
    } else {
        // Unknown names keep the source ID. Resolve a name only once per option.
        let n = extract::Accounts::default().resolve(table, name, u32::MAX);
        (n != u32::MAX).then_some(n)
    };
    Ok(((!name.is_empty()).then(|| name.to_vec()), id))
}

impl Options {
    pub(crate) fn metadata_option(&mut self, key: &[u8], arg: Vec<u8>) -> Result<()> {
        let m = &mut self.metadata;
        match key {
            b"owner-map" => m.owners = idmap::Map::read(&arg, "/etc/passwd")?,
            b"group-map" => m.groups = idmap::Map::read(&arg, "/etc/group")?,
            b"owner" => (m.owner, self.uid) = account(&arg, "/etc/passwd")?,
            b"group" => (m.group, self.gid) = account(&arg, "/etc/group")?,
            b"mode" => {
                m.mode = Some(String::from_utf8(arg).ok()
                    .filter(|s| chown::mode(s, 0, false, 0).is_some())
                    .ok_or_else(|| bad("Invalid mode given on option\ntar: Error is not recoverable: exiting now"))?);
            }
            b"mtime" => m.date = Some(arg),
            b"sort" => {
                m.sort = match choice(&arg, "sort", &["none", "name", "inode"])? {
                    0 => Sort::None,
                    1 => Sort::Name,
                    _ => Sort::Inode,
                }
            }
            b"pax-option" => m.pax.parse(&arg)?,
            b"hole-detection" => {
                m.raw = choice(&arg, "hole-detection", &["raw", "seek"])? == 0;
                self.sparse = true;
            }
            b"sparse-version" => {
                m.version = match arg.as_slice() {
                    b"0" | b"0.0" => sparse::Version::Zero,
                    b"0.1" => sparse::Version::Map,
                    b"1" | b"1.0" => sparse::Version::One,
                    _ => return Err(usage("Invalid sparse version value")),
                };
                self.sparse = true;
            }
            _ => unreachable!(),
        }
        Ok(())
    }

    pub(crate) fn finish_metadata(&mut self) -> Result<()> {
        let m = &mut self.metadata;
        if let Some(date) = m.date.take() {
            m.time = Some(
                selection::parse_date(&date, "mtime", self.verbose)?.unwrap_or((-i64::MAX, 0)),
            );
        } else if m.clamp {
            return Err(usage("--clamp-mtime needs a date specified using --mtime"));
        }
        if m.pax.active && *self.format.get_or_insert(Format::Pax) != Format::Pax {
            return Err(usage("--pax-option can be used only on POSIX archives"));
        }
        if self.op == b'c' && self.sparse && matches!(self.format, Some(Format::Ustar | Format::V7))
        {
            return Err(usage("GNU features wanted on incompatible archive format"));
        }
        Ok(())
    }
}

impl Settings {
    pub(crate) fn clamp(&mut self) {
        self.clamp = true;
    }
    pub(crate) fn remove_files(&mut self) {
        self.remove = true;
    }
    pub(crate) fn preserve(&mut self, value: Option<&[u8]>) -> Result<()> {
        self.atime = match choice(
            value.unwrap_or(b"replace"),
            "atime-preserve",
            &["replace", "system"],
        )? {
            0 => Atime::Replace,
            _ => Atime::System,
        };
        Ok(())
    }

    pub(crate) fn apply(&self, e: &mut Entry, numeric: bool, source: &Metadata) -> Result<()> {
        if let Some(mode) = &self.mode {
            e.mode = e.kind()
                | chown::mode(mode, e.mode & 0o7777, e.kind() == DIR, 0)
                    .ok_or_else(|| bad("invalid mode"))?;
        }
        if let Some(t) = self.time {
            if !self.clamp || e.mtime > t {
                e.mtime = t;
            }
        }
        let owner = self.owners.translate(source.uid(), &mut e.uid, &self.owner);
        let group = self.groups.translate(source.gid(), &mut e.gid, &self.group);
        if !numeric {
            e.user = owner.unwrap_or_else(|| {
                bu_sys::owner_name(e.uid)
                    .unwrap_or_default()
                    .as_bytes()
                    .to_vec()
            });
            e.group = group.unwrap_or_else(|| {
                bu_sys::group_name(e.gid)
                    .unwrap_or_default()
                    .as_bytes()
                    .to_vec()
            });
        }
        Ok(())
    }

    #[cfg(target_os = "macos")]
    pub(crate) fn prepare_reads(&self) -> Result<()> {
        if self.atime == Atime::System {
            bu_sys::disable_atime_updates()?;
        }
        Ok(())
    }

    pub(crate) fn open(&self, p: &Path) -> Result<File> {
        #[cfg(not(target_os = "macos"))]
        if self.atime == Atime::System {
            #[cfg(target_os = "linux")]
            {
                use std::os::unix::fs::OpenOptionsExt;
                return File::options()
                    .read(true)
                    .custom_flags(bu_sys::OpenFlags::NOATIME as i32)
                    .open(p);
            }
            #[cfg(target_os = "breenix")]
            {
                use std::os::unix::fs::OpenOptionsExt;
                // open(2), O_NOATIME, also libbreenix::fs::O_NOATIME.
                return File::options().read(true).custom_flags(0x40000).open(p);
            }
            #[cfg(not(any(target_os = "linux", target_os = "breenix")))]
            return Err(bad("system atime preservation is unavailable"));
        }
        File::open(p)
    }

    pub(crate) fn restore(&self, file: &File, m: &Metadata) -> Result<()> {
        if self.atime == Atime::Replace {
            // Use the open descriptor in case the path changed during the read.
            #[cfg(target_os = "breenix")]
            {
                use std::os::fd::AsRawFd;
                // utimensat(2), UTIME_OMIT, as in touch. Preserve concurrent writes.
                const OMIT: (i64, i64) = (0, 0x3fff_fffe);
                bu_sys::datetime::set_fd_times(
                    file.as_raw_fd(),
                    (m.atime(), m.atime_nsec()),
                    OMIT,
                )?;
            }
            #[cfg(not(target_os = "breenix"))]
            file.set_times(fs::FileTimes::new().set_accessed(m.accessed()?))?;
        }
        Ok(())
    }

    pub(crate) fn directory(
        &self,
        p: &Path,
        report_restore: impl FnOnce(io::Error) -> Result<()>,
    ) -> Result<Option<Vec<std::ffi::OsString>>> {
        if self.atime == Atime::Normal {
            return Ok(None);
        }
        let file = self.open(p)?;
        let m = file.metadata()?;
        let names = bu_sys::directory_names(&file);
        if let Err(err) = self.restore(&file, &m) {
            report_restore(err)?;
        }
        names.map(Some)
    }

    pub(crate) fn remember(&self, path: &Path, m: &Metadata) {
        if self.remove && path.file_name().is_some() {
            self.pending.borrow_mut().push(Source {
                path: path.to_owned(),
                id: (m.dev(), m.ino()),
                time: (m.mtime(), m.mtime_nsec()),
                size: m.len(),
            });
        }
    }

    // Wait for the final flush, compressor exit, and snapshot commit before
    // deleting sources. A member write can succeed before a later failure.
    pub(crate) fn remove_sources(&mut self) -> Result<()> {
        let mut failure = None;
        let pending = self.pending.get_mut();
        pending.sort_by_cached_key(|s| std::cmp::Reverse(s.path.components().count()));
        for source in pending.drain(..) {
            let m = match fs::symlink_metadata(&source.path) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                other => other?,
            };
            if (m.dev(), m.ino()) != source.id
                || (!m.is_dir()
                    && (m.len() != source.size || (m.mtime(), m.mtime_nsec()) != source.time))
            {
                return Err(bad("source changed before removal"));
            }
            if m.is_dir() {
                if let Err(err) = fs::remove_dir(&source.path) {
                    let name = source.path.strip_prefix(".").unwrap_or(&source.path);
                    let reason = if err.kind() == io::ErrorKind::DirectoryNotEmpty {
                        "Directory not empty".to_owned()
                    } else {
                        bu_diag::file_error(&err)
                    };
                    failure = Some(edit::operand_error(
                        name.as_os_str().as_bytes(),
                        format_args!("Cannot rmdir: {reason}"),
                    )?);
                }
            } else {
                fs::remove_file(&source.path)?;
            }
        }
        failure.map_or(Ok(()), Err)
    }
}

struct Source {
    path: PathBuf,
    id: Identity,
    time: (i64, i64),
    size: u64,
}
