//! A small file's bytes as its ext2 disk has them, read past the mount. So
//! they are there only once something put them there: write(2) alone may not.
//! The layout is ext2's published one (Poirier, "The Second Extended File
//! System", revision 1).
use std::fs::{self, File};
use std::os::unix::fs::{FileExt, MetadataExt};

/// The disk or partition of the ext2 mount that has `path`, if one has it.
pub fn device_of(path: &str) -> Result<Option<String>, String> {
    let text = fs::read_to_string("/proc/mounts").map_err(|e| format!("/proc/mounts: {e}"))?;
    let holds = |point: &str| {
        let below = path.strip_prefix(point.trim_end_matches('/'));
        below.is_some_and(|below| below.starts_with('/'))
    };
    // The last of equal mount points is the one on top.
    let mount = text.lines().map(|line| line.split_whitespace().collect::<Vec<_>>())
        .filter(|row| row.len() == 6 && holds(row[1])).max_by_key(|row| row[1].len());
    Ok(mount.filter(|row| row[2] == "ext2").map(|row| row[0].to_owned()))
}

/// What the disk `device` has of the file at `path`, of at most twelve blocks. A
/// part without a block is zeros, as the filesystem would read it.
pub fn read(device: &str, path: &str) -> Result<Vec<u8>, String> {
    let number = fs::metadata(path).map_err(|e| format!("{path}: {e}"))?.ino() as u32;
    let disk = File::open(device).map_err(|e| format!("{device}: {e}"))?;
    let bytes = |at: u64, len: usize| {
        let mut bytes = vec![0; len];
        disk.read_exact_at(&mut bytes, at).map_err(|e| format!("{device} at {at}: {e}"))?;
        Ok::<_, String>(bytes)
    };
    let word = |bytes: &[u8], at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);
    let superblock = bytes(1024, 1024)?;
    if superblock[56..58] != [0x53, 0xef] {
        return Err(format!("{device} has no ext2 superblock"));
    }
    let block = 1024 << word(&superblock, 24);
    let inode_bytes = if word(&superblock, 76) == 0 { 128 } else { u64::from(word(&superblock, 88) & 0xffff) };
    let per_group = word(&superblock, 40);
    let (group, index) = ((number - 1) / per_group, (number - 1) % per_group);
    let descriptor = bytes((u64::from(word(&superblock, 20)) + 1) * block + u64::from(group) * 32, 32)?;
    let inode = bytes(u64::from(word(&descriptor, 8)) * block + u64::from(index) * inode_bytes, 128)?;
    if word(&inode, 32) & 0x8_0000 != 0 {
        return Err(format!("inode {number} of {device} has extents"));
    }
    let size = word(&inode, 4) as usize;
    if size > 12 * block as usize {
        return Err(format!("inode {number} of {device} has {size} bytes"));
    }
    let mut content = Vec::new();
    for pointer in inode[40..88].chunks_exact(4).take(size.div_ceil(block as usize)) {
        match word(pointer, 0) {
            0 => content.resize(content.len() + block as usize, 0),
            pointer => content.extend(bytes(u64::from(pointer) * block, block as usize)?),
        }
    }
    content.truncate(size);
    Ok(content)
}
