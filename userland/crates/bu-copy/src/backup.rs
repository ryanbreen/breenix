use std::{
    env, fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

#[derive(Default, Clone, Debug)]
pub enum Backup {
    #[default]
    None,
    Simple(String),
    Existing(String),
    Numbered,
}

impl Backup {
    /// Call only when backups were requested. Explicit arguments win over the environment.
    pub fn from_env(method: Option<&str>, suffix: Option<&str>) -> io::Result<Self> {
        let control = env::var("VERSION_CONTROL").ok();
        let suffix = suffix
            .map(str::to_owned)
            .or_else(|| env::var("SIMPLE_BACKUP_SUFFIX").ok())
            .filter(|s| !s.is_empty() && !s.contains('/'))
            .unwrap_or_else(|| "~".into());
        Ok(match method.or(control.as_deref()).unwrap_or("existing") {
            "off" | "none" => Self::None,
            "t" | "numbered" => Self::Numbered,
            "nil" | "existing" | "" => Self::Existing(suffix),
            "never" | "simple" => Self::Simple(suffix),
            _ => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "unknown backup method",
                ))
            }
        })
    }

    pub(crate) fn name(&self, path: &Path) -> io::Result<Option<PathBuf>> {
        let Some(name) = path.file_name() else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let suffix = match self {
            Self::None => return Ok(None),
            Self::Simple(s) => s.clone(),
            Self::Existing(_) | Self::Numbered => {
                let dir = path
                    .parent()
                    .filter(|p| !p.as_os_str().is_empty())
                    .unwrap_or(Path::new("."));
                let mut highest = 0u64;
                for entry in fs::read_dir(dir)? {
                    let entry = entry?.file_name();
                    if let Some(number) = entry
                        .as_bytes()
                        .strip_prefix(name.as_bytes())
                        .and_then(|s| s.strip_prefix(b".~"))
                        .and_then(|s| std::str::from_utf8(s).ok())
                        .and_then(|s| s.strip_suffix('~'))
                    {
                        if !number.starts_with('0')
                            && !number.is_empty()
                            && number.bytes().all(|b| b.is_ascii_digit())
                        {
                            highest = highest
                                .max(number.parse().map_err(|_| io::ErrorKind::InvalidData)?);
                        }
                    }
                }
                match self {
                    Self::Existing(s) if highest == 0 => s.clone(),
                    _ => format!(
                        ".~{}~",
                        highest.checked_add(1).ok_or(io::ErrorKind::InvalidData)?
                    ),
                }
            }
        };
        if suffix.is_empty() || suffix.contains('/') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut backup = name.to_owned();
        backup.push(suffix);
        Ok(Some(path.with_file_name(backup)))
    }
}
