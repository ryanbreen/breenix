//! Allocation-safe metadata for the devfs directory stream.
use alloc::vec::Vec;

pub const SHM_DIRECTORY_INO: u64 = 0x1000;
pub const MQUEUE_DIRECTORY_INO: u64 = 0x1001;
pub const SHM_DIRECTORY_MODE: u32 = 0o041777;

/// A directory of /dev that holds one device.
#[derive(Debug, PartialEq, Eq)]
pub struct Folder {
    /// Its own name in /dev, and its path.
    pub name: &'static str,
    pub path: &'static str,
    pub ino: u64,
    /// Its device's name in /dev, and there.
    pub device: &'static str,
    pub entry: &'static str,
}

pub const FOLDERS: [Folder; 2] = [
    Folder { name: "input", path: "/dev/input", ino: 43, device: "input/events", entry: "events" },
    Folder { name: "net", path: "/dev/net", ino: 58, device: "net/tun", entry: "tun" },
];
pub const FOLDER_MODE: u32 = 0o040555;

/// The directory at `path`.
pub fn folder(path: &str) -> Option<&'static Folder> {
    FOLDERS.iter().find(|folder| folder.path == path)
}

/// The directory that holds the device `name`.
pub fn folder_of(name: &str) -> Option<&'static Folder> {
    FOLDERS.iter().find(|folder| folder.device == name)
}

/// A node's name without `/dev/`. A disk's or a partition's is built from its
/// numbers, so it is held here rather than in a static table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NodeName {
    Static(&'static str),
    Built([u8; Self::BUILT], u8),
}

impl NodeName {
    /// The longest built name, `disk255p255`.
    const BUILT: usize = 11;

    pub fn disk(disk: u8) -> Self {
        Self::build(format_args!("disk{disk}"))
    }

    /// `p` sets the partition's number apart from the disk's, which ends the
    /// disk's name in a digit.
    pub fn partition(disk: u8, part: u8) -> Self {
        Self::build(format_args!("disk{disk}p{part}"))
    }

    pub fn loop_device(number: u8) -> Self {
        Self::build(format_args!("loop{number}"))
    }

    pub fn loop_partition(number: u8, part: u8) -> Self {
        Self::build(format_args!("loop{number}p{part}"))
    }

    pub fn hidraw(number: u8) -> Self {
        Self::build(format_args!("hidraw{number}"))
    }

    fn build(name: core::fmt::Arguments<'_>) -> Self {
        struct Out([u8; NodeName::BUILT], usize);
        impl core::fmt::Write for Out {
            fn write_str(&mut self, part: &str) -> core::fmt::Result {
                let end = self.1 + part.len();
                self.0.get_mut(self.1..end).ok_or(core::fmt::Error)?.copy_from_slice(part.as_bytes());
                self.1 = end;
                Ok(())
            }
        }
        let mut out = Out([0; Self::BUILT], 0);
        core::fmt::Write::write_fmt(&mut out, name).expect("a name within BUILT bytes");
        Self::Built(out.0, out.1 as u8)
    }
}

impl From<&'static str> for NodeName {
    fn from(name: &'static str) -> Self {
        Self::Static(name)
    }
}

impl core::ops::Deref for NodeName {
    type Target = str;

    fn deref(&self) -> &str {
        match self {
            Self::Static(name) => name,
            Self::Built(bytes, len) => core::str::from_utf8(&bytes[..usize::from(*len)]).unwrap_or(""),
        }
    }
}

impl PartialEq<str> for NodeName {
    fn eq(&self, other: &str) -> bool {
        **self == *other
    }
}

impl PartialEq<&str> for NodeName {
    fn eq(&self, other: &&str) -> bool {
        **self == **other
    }
}

impl core::fmt::Display for NodeName {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str(self)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct DirectoryEntry {
    pub name: NodeName,
    pub ino: u64,
    pub kind: u8,
}

pub fn entries<N: Into<NodeName>>(devices: impl ExactSizeIterator<Item = (N, u64)>) -> Result<Vec<DirectoryEntry>, u64> {
    let mut entries = Vec::new();
    entries.try_reserve_exact(devices.len() + 2).map_err(|_| 12u64)?;
    for (name, ino) in devices {
        let name = name.into();
        entries.push(match folder_of(&name) {
            Some(folder) => DirectoryEntry { name: folder.name.into(), ino: folder.ino, kind: 4 },
            None => DirectoryEntry { name, ino, kind: 2 },
        });
    }
    entries.push(DirectoryEntry { name: "shm".into(), ino: SHM_DIRECTORY_INO, kind: 4 });
    entries.push(DirectoryEntry { name: "mqueue".into(), ino: MQUEUE_DIRECTORY_INO, kind: 4 });
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shm_is_listed_once_as_a_distinct_directory() {
        let entries = entries([("null", 1), ("zero", 2), ("console", 3), ("tty", 4), ("rtc0", 5)].into_iter()).unwrap();
        let shm = entries.iter().filter(|entry| entry.name == "shm").collect::<Vec<_>>();
        assert_eq!(shm.len(), 1);
        assert_eq!(shm[0].kind, 4);
        let mq = entries.iter().find(|entry| entry.name == "mqueue").unwrap();
        assert_eq!((mq.ino,mq.kind),(MQUEUE_DIRECTORY_INO,4));
        assert_ne!(mq.ino,shm[0].ino);
        assert_eq!(SHM_DIRECTORY_MODE & 0o170000, 0o040000);
        assert_eq!(SHM_DIRECTORY_MODE & 0o7777, 0o1777);
        assert!(entries.iter().filter(|entry| entry.name != "shm" && entry.name != "mqueue").all(|entry| entry.ino != shm[0].ino && entry.kind == 2));
    }
}
