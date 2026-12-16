use std::{
    env,
    ffi::{OsStr, OsString},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Path, PathBuf},
};

#[derive(Default, Clone, Debug)]
pub enum Backup {
    #[default]
    None,
    Simple(OsString),
    Existing(OsString),
    Numbered,
}

impl Backup {
    /// Call only when backups were requested. Explicit arguments win over the environment.
    pub fn from_env(method: Option<&OsStr>, suffix: Option<&OsStr>) -> io::Result<Self> {
        let explicit = method.is_some();
        let control = env::var_os("VERSION_CONTROL");
        let suffix = suffix
            .map(OsStr::to_owned)
            .or_else(|| env::var_os("SIMPLE_BACKUP_SUFFIX"))
            .filter(|s| !s.is_empty() && !s.as_bytes().contains(&b'/'))
            .unwrap_or_else(|| "~".into());
        let method = method
            .or(control.as_deref())
            .unwrap_or(OsStr::new("existing"));
        Ok(match method.as_bytes() {
            b"off" | b"none" => Self::None,
            b"t" | b"numbered" => Self::Numbered,
            b"nil" | b"existing" | b"" => Self::Existing(suffix),
            b"never" | b"simple" => Self::Simple(suffix),
            _ => {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, {
                    let q = |name: &str| bu_quote::locale(name);
                    let kind = if !explicit {
                        "$VERSION_CONTROL"
                    } else {
                        "backup type"
                    };
                    format!("invalid argument {} for {}\nValid arguments are:\n  - {}, {}\n  - {}, {}\n  - {}, {}\n  - {}, {}",bu_quote::locale(method),q(kind),q("none"),q("off"),q("simple"),q("never"),q("existing"),q("nil"),q("numbered"),q("t"))
                }))
            }
        })
    }

    pub fn name(&self, path: &Path) -> io::Result<Option<PathBuf>> {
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
                let mut highest = String::new();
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
                            && (number.len(), number) > (highest.len(), highest.as_str())
                        {
                            highest = number.to_owned();
                        }
                    }
                }
                match self {
                    Self::Existing(s) if highest.is_empty() => s.clone(),
                    _ => {
                        let mut digits = highest.into_bytes();
                        let mut carry = true;
                        for digit in digits.iter_mut().rev() {
                            if *digit != b'9' {
                                *digit += 1;
                                carry = false;
                                break;
                            }
                            *digit = b'0';
                        }
                        if carry {
                            digits.insert(0, b'1')
                        }
                        format!(".~{}~", String::from_utf8(digits).expect("decimal digits")).into()
                    }
                }
            }
        };
        if suffix.is_empty() || suffix.as_bytes().contains(&b'/') {
            return Err(io::ErrorKind::InvalidInput.into());
        }
        let mut backup = name.to_owned();
        backup.push(suffix);
        Ok(Some(path.with_file_name(backup)))
    }
}

#[test]
fn native_backup_suffix() {
    let suffix = std::ffi::OsStr::from_bytes(b".\xff");
    let policy = Backup::from_env(Some("simple".as_ref()), Some(suffix)).unwrap();
    let path = Path::new(std::ffi::OsStr::from_bytes(b"x\xfe"));
    assert_eq!(
        policy.name(path).unwrap().unwrap().as_os_str().as_bytes(),
        b"x\xfe.\xff"
    );
}
