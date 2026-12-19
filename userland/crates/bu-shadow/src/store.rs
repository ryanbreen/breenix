//! Byte records described by passwd(5), shadow(5), group(5), and gshadow(5).
use super::*;
use std::{collections::BTreeSet, fs::File, io::Read, os::unix::fs::MetadataExt};

const LIMIT: usize = 1 << 20;
pub type Row = Vec<Vec<u8>>;
pub type Table = Vec<Row>;
/// A database, its mode, its new bytes, and its present bytes.
pub type Change = (&'static str, u32, Vec<u8>, Vec<u8>);
#[derive(Clone, PartialEq, Eq)]
pub struct Db {
    pub users: Table,
    pub passwords: Table,
    pub groups: Table,
    pub secrets: Option<Table>,
}
pub fn trusted(root: &Path) -> Result<()> {
    let uid = bu_sys::user_ids().1;
    if root.as_os_str().is_empty()
        || root
            .components()
            .any(|c| c == std::path::Component::ParentDir)
    {
        return Err("invalid root".into());
    }
    let mut path = if root.is_absolute() {
        PathBuf::from("/")
    } else {
        std::env::current_dir().map_err(ioerr)?
    };
    path.push(root);
    for part in path.ancestors() {
        let m = fs::symlink_metadata(part).map_err(ioerr)?;
        if !m.is_dir() || (uid == 0 && (m.uid() != 0 || m.mode() & 0o022 != 0)) {
            return Err("unsafe root directory".into());
        }
    }
    Ok(())
}
pub fn read(root: &Path, name: &str, mode: u32) -> Result<Option<Vec<u8>>> {
    let path = root.join("etc").join(name);
    let m = match fs::symlink_metadata(&path) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ioerr(e)),
    };
    let uid = bu_sys::user_ids().1;
    if !m.is_file()
        || m.uid() != uid
        || (uid == 0 && m.gid() != 0)
        || m.nlink() != 1
        || m.mode() & 0o7777 != mode
    {
        return Err(format!(
            "unsafe {name} ownership, type, link count, or mode"
        ));
    }
    let file = File::open(path).map_err(ioerr)?;
    let opened = file.metadata().map_err(ioerr)?;
    if (m.dev(), m.ino()) != (opened.dev(), opened.ino()) {
        return Err("account database changed".into());
    }
    let mut bytes = Vec::new();
    file.take(LIMIT as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(ioerr)?;
    if bytes.len() > LIMIT {
        return Err(format!("{name} exceeds 1 MiB"));
    }
    Ok(Some(bytes))
}
pub(super) fn decode(bytes: &[u8], name: &str) -> Result<Table> {
    let mut rows = Table::new();
    let mut names = BTreeSet::new();
    let mut ids = BTreeSet::new();
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        let mut fields = line.split(|b| *b == b':').take(10);
        let row: Row = fields.by_ref().map(<[u8]>::to_vec).collect();
        let valid = match name {
            "passwd" => {
                row.len() == 7
                    && row[1] == b"x"
                    && ids.insert(number(&row[2])?)
                    && parse::id(&row[3]).is_some()
                    && parse::absolute(&row[5])
                    && parse::absolute(&row[6])
            }
            "shadow" => parse::Shadow::record(line).is_some(),
            "group" => parse::Group::parse(line).is_some_and(|g| ids.insert(g.gid)),
            "gshadow" => {
                row.len() == 4
                    && row[2..]
                        .iter()
                        .all(|f| f.is_empty() || f.split(|b| *b == b',').all(parse::valid_name))
            }
            _ => false,
        };
        if !valid
            || line.iter().any(u8::is_ascii_control)
            || !parse::valid_name(&row[0])
            || !names.insert(row[0].clone())
        {
            return Err(format!(
                "invalid or duplicate {name} entry on line {}",
                rows.len() + 1
            ));
        }
        rows.push(row);
    }
    Ok(rows)
}
pub(super) fn encode(rows: &Table, name: &str) -> Result<Vec<u8>> {
    let mut data = Vec::new();
    for row in rows {
        if row
            .iter()
            .any(|s| s.contains(&b':') || s.iter().any(u8::is_ascii_control))
        {
            return Err("invalid field".into());
        }
        data.extend(row.join(&b':'));
        data.push(b'\n');
        if data.len() > LIMIT {
            return Err("database exceeds 1 MiB".into());
        }
    }
    decode(&data, name)?;
    Ok(data)
}
pub fn index(rows: &Table, name: &[u8]) -> Option<usize> {
    rows.iter().position(|r| r[0] == name)
}
pub fn lookup(rows: &Table, name: &[u8]) -> Result<usize> {
    index(rows, name).ok_or_else(|| "unknown account or group".into())
}
pub fn members(value: &[u8]) -> impl Iterator<Item = &[u8]> {
    value.split(|b| *b == b',').filter(|v| !v.is_empty())
}
impl Db {
    pub fn preflight(&self) -> Result<()> {
        self.validate_edit()?;
        encode(&self.users, "passwd")?;
        encode(&self.passwords, "shadow")?;
        encode(&self.groups, "group")?;
        if let Some(rows) = &self.secrets {
            encode(rows, "gshadow")?;
        }
        Ok(())
    }
    pub fn load(root: &Path) -> Result<Self> {
        let required = |name, mode| {
            decode(
                &read(root, name, mode)?.ok_or_else(|| format!("missing {name}"))?,
                name,
            )
        };
        Ok(Self {
            users: required("passwd", 0o644)?,
            passwords: required("shadow", 0o600)?,
            groups: required("group", 0o644)?,
            secrets: read(root, "gshadow", 0o600)?
                .map(|s| decode(&s, "gshadow"))
                .transpose()?,
        })
    }
    pub fn validate(&self) -> Result<()> {
        self.validate_edit()?;
        let users: BTreeSet<_> = self.users.iter().map(|u| u[0].as_slice()).collect();
        if self
            .groups
            .iter()
            .any(|g| members(&g[3]).any(|m| !users.contains(m)))
            || self
                .secrets
                .iter()
                .flatten()
                .any(|g| members(&g[2]).any(|m| !users.contains(m)))
        {
            return Err("unknown group member".into());
        }
        if self.passwords.len() != self.users.len() {
            return Err("unmatched shadow entry".into());
        }
        Ok(())
    }
    pub fn reserve_login(&self, name: &[u8]) -> Result<()> {
        if index(&self.passwords, name).is_some()
            || self
                .groups
                .iter()
                .any(|g| members(&g[3]).any(|m| m == name))
            || self
                .secrets
                .iter()
                .flatten()
                .any(|g| members(&g[2]).any(|m| m == name))
        {
            return Err("login already in use".into());
        }
        Ok(())
    }
    pub fn validate_edit(&self) -> Result<()> {
        let names = |rows: &Table| rows.iter().map(|r| r[0].clone()).collect::<BTreeSet<_>>();
        let users = names(&self.users);
        let gids: BTreeSet<_> = self.groups.iter().map(|r| r[2].as_slice()).collect();
        if !users.is_subset(&names(&self.passwords))
            || self.users.iter().any(|r| !gids.contains(r[3].as_slice()))
        {
            return Err("inconsistent password or primary group records".into());
        }
        if let Some(s) = &self.secrets {
            if names(s) != names(&self.groups) {
                return Err("inconsistent group names".into());
            }
            for g in s {
                if g[3] != self.groups[lookup(&self.groups, &g[0])?][3] {
                    return Err("inconsistent protected group".into());
                }
            }
        }
        Ok(())
    }
    /// The databases that differ from `old`, in the order of publication.
    pub fn writes(&self, root: &Path, old: &Db) -> Result<Vec<Change>> {
        self.validate_edit()?;
        let mut writes = Vec::new();
        let mut queue = |name, mode, before: &Table, after: &Table| -> Result<()> {
            if before != after {
                let original = read(root, name, mode)?.ok_or("missing original database")?;
                writes.push((name, mode, encode(after, name)?, original))
            }
            Ok(())
        };
        queue("shadow", 0o600, &old.passwords, &self.passwords)?;
        if let (Some(a), Some(b)) = (&old.secrets, &self.secrets) {
            queue("gshadow", 0o600, a, b)?
        }
        queue("group", 0o644, &old.groups, &self.groups)?;
        queue("passwd", 0o644, &old.users, &self.users)?;
        Ok(writes)
    }
}
