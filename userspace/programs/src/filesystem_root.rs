//! The filesystem of the root: the host's choice, which is independent of the
//! mount and statfs calls under test, and the mount table where no host made one.
use std::fs;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RootFs {
    Ext2,
    Breenfs,
}

impl RootFs {
    pub fn name(self) -> &'static str {
        match self {
            Self::Ext2 => "ext2",
            Self::Breenfs => "breenfs",
        }
    }

    pub fn magic(self) -> u64 {
        match self {
            Self::Ext2 => 0xef53,
            Self::Breenfs => u64::from_le_bytes(*b"BREENFSS"),
        }
    }
}

pub fn parse(text: &str) -> Result<RootFs, String> {
    match text.split_whitespace().collect::<Vec<_>>().as_slice() {
        ["root-fs", "ext2"] => Ok(RootFs::Ext2),
        ["root-fs", "breenfs"] => Ok(RootFs::Breenfs),
        _ => Err(format!("invalid host root filesystem declaration: {text:?}")),
    }
}

/// What proc_mounts(5) says is mounted at / last.
pub fn mounted(mounts: &str) -> Result<RootFs, String> {
    let root = mounts.lines().rev().map(|line| line.split_whitespace().collect::<Vec<_>>())
        .find(|fields| fields.get(1) == Some(&"/"));
    match root.as_ref().and_then(|fields| fields.get(2)) {
        Some(&"ext2") => Ok(RootFs::Ext2),
        Some(&"breenfs") => Ok(RootFs::Breenfs),
        other => Err(format!("the mount table names no known root filesystem: {other:?}")),
    }
}

pub fn declared() -> Result<RootFs, String> {
    match fs::read_to_string("/etc/breenix/root-fs") {
        Ok(text) => parse(&text),
        // Only a suite boot writes one. An installed system runs suites too.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound =>
            // A mount's source has any bytes that mount(2) was given.
            mounted(&String::from_utf8_lossy(&fs::read("/proc/mounts").map_err(|e| format!("/proc/mounts: {e}"))?)),
        Err(error) => Err(format!("read host root filesystem declaration: {error}")),
    }
}
