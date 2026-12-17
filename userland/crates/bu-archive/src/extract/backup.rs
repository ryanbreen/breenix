//! GNU tar manual §4.5. Keep both operands of a backup rename under
//! the same open parent, even for a suffix supplied by the environment.
use super::*;
use std::os::unix::ffi::OsStringExt;

#[derive(Default, PartialEq)]
enum Method {
    #[default]
    Off,
    Simple,
    Existing,
    Numbered,
}

#[derive(Default)]
pub(crate) struct Backup {
    method: Method,
    suffix: Option<Vec<u8>>,
}

impl Backup {
    pub fn suffix(&mut self, value: Vec<u8>) -> Result<()> {
        if value.contains(&b'/') || value.is_empty() {
            return Err(bad("invalid backup suffix"));
        }
        self.suffix = Some(value);
        if self.method == Method::Off {
            self.method(None)?;
        }
        Ok(())
    }

    pub fn method(&mut self, arg: Option<&[u8]>) -> Result<()> {
        let env = std::env::var_os("VERSION_CONTROL");
        self.method = match arg.or_else(|| env.as_deref().map(OsStrExt::as_bytes)) {
            None | Some(b"" | b"existing" | b"nil") => Method::Existing,
            Some(b"numbered" | b"t") => Method::Numbered,
            Some(b"simple" | b"never") => Method::Simple,
            Some(b"none" | b"off") => Method::Off,
            Some(_) => return Err(bad("invalid backup method")),
        };
        Ok(())
    }

    pub fn archive(&self, name: &Path) -> Result<()> {
        if self.method == Method::Off {
            return Ok(());
        }
        match std::fs::symlink_metadata(name) {
            Ok(m) if m.is_file() || m.is_symlink() => {}
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        let parent = name
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let leaf = name
            .file_name()
            .ok_or_else(|| bad("missing archive name"))?;
        self.save(&File::open(parent)?, &CString::new(leaf.as_bytes())?)?;
        Ok(())
    }

    pub(super) fn save(&self, dir: &File, leaf: &CStr) -> Result<bool> {
        if self.method == Method::Off {
            return Ok(false);
        }
        let mut name = leaf.to_bytes().to_vec();
        let mut highest = 0u64;
        if self.method != Method::Simple {
            let mut budget = unpack::METADATA_LIMIT;
            for entry in incremental::children(&directory(dir, c".", false)?, &mut budget)? {
                if let Some(n) = entry
                    .to_bytes()
                    .strip_prefix(name.as_slice())
                    .and_then(|tail| tail.strip_prefix(b".~"))
                    .and_then(|tail| tail.strip_suffix(b"~"))
                    .filter(|s| {
                        !s.is_empty() && !s.starts_with(b"0") && s.iter().all(u8::is_ascii_digit)
                    })
                {
                    highest = highest.max(digits(n, 10)?);
                }
            }
        }
        if self.method == Method::Numbered || highest != 0 {
            let next = highest
                .checked_add(1)
                .ok_or_else(|| bad("backup number overflow"))?;
            name.extend_from_slice(format!(".~{next}~").as_bytes());
        } else {
            let env = std::env::var_os("SIMPLE_BACKUP_SUFFIX").map(OsStringExt::into_vec);
            let suffix = self.suffix.as_deref().or(env.as_deref()).unwrap_or(b"~");
            if suffix.is_empty() || suffix.contains(&b'/') {
                return Err(bad("invalid backup suffix"));
            }
            name.extend_from_slice(suffix);
        }
        incremental::rename(dir, leaf, dir, &CString::new(name)?)?;
        Ok(true)
    }
}
