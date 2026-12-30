use alloc::vec::Vec;

/// Directory entry file types (from d_file_type field, ext2 feature)
pub const EXT2_FT_UNKNOWN: u8 = 0;
pub const EXT2_FT_REG_FILE: u8 = 1;
pub const EXT2_FT_DIR: u8 = 2;
pub const EXT2_FT_CHRDEV: u8 = 3;
pub const EXT2_FT_BLKDEV: u8 = 4;
pub const EXT2_FT_FIFO: u8 = 5;
pub const EXT2_FT_SOCK: u8 = 6;
pub const EXT2_FT_SYMLINK: u8 = 7;

/// Remove a directory entry by setting its inode to 0 and merging with previous entry if possible
///
/// Returns the inode number of the removed entry on success.
///
/// # Arguments
/// * `data` - Mutable directory data buffer
/// * `name` - Name of the entry to remove
/// * `block_size` - The filesystem block size; no entry spans two blocks
///
/// # Returns
/// * `Ok(u32)` - Inode number of the removed entry
/// * `Err(&'static str)` - Error message
pub fn remove_entry(data: &mut [u8], name: impl AsRef<[u8]>, block_size: usize) -> Result<u32, &'static str> {
    let name = name.as_ref();
    // Cannot remove . or ..
    if name == b"." || name == b".." {
        return Err("Cannot remove . or ..");
    }

    // Find the entry location
    let location = raw_location(data, name).ok_or("Entry not found")?;
    let removed_inode = location.inode;

    // If there's a previous entry in the same block, extend its rec_len to
    // include this entry (effectively "absorbing" this entry's space). The
    // first entry of a block has its predecessor in another block, which a
    // record may not reach into.
    let same_block = |prev_off: usize| prev_off / block_size == location.offset / block_size;
    if let (Some(prev_off), Some(prev_rec)) = (
        location.prev_offset.filter(|prev_off| same_block(*prev_off)),
        location.prev_rec_len,
    ) {
        // Calculate new rec_len for previous entry
        let new_prev_rec_len = prev_rec + location.rec_len;

        // Update the previous entry's rec_len field
        data[prev_off + 4] = (new_prev_rec_len & 0xFF) as u8;
        data[prev_off + 5] = ((new_prev_rec_len >> 8) & 0xFF) as u8;
    } else {
        // This is the first entry - just set inode to 0
        data[location.offset] = 0;
        data[location.offset + 1] = 0;
        data[location.offset + 2] = 0;
        data[location.offset + 3] = 0;
    }

    Ok(removed_inode)
}

/// The bytes of a record before its name: the inode number (4, 0 for a deleted
/// entry), the record's whole length with its padding (2), the name's length
/// (1), and the file type (1).
const MIN_DIR_ENTRY_SIZE: usize = 8;

/// Calculate the required size for a directory entry with the given name
///
/// Directory entries must be 4-byte aligned.
pub(super) fn required_entry_size(name_len: usize) -> usize {
    // Header (8 bytes) + name + padding to 4-byte boundary
    let raw_size = MIN_DIR_ENTRY_SIZE + name_len;
    (raw_size + 3) & !3
}

/// Add a new directory entry to a directory's data
///
/// This function finds space in the existing directory data for a new entry,
/// either by using a deleted entry's space or by splitting an existing entry's
/// padding space.
///
/// # Arguments
/// * `dir_data` - Mutable directory data buffer
/// * `new_inode` - Inode number for the new entry
/// * `name` - Name for the new entry
/// * `file_type` - File type (EXT2_FT_* constant)
///
/// # Returns
/// * `Ok(offset)` - Byte offset of the added entry
/// * `Err(msg)` - No space available or other error
pub fn add_directory_entry(
    dir_data: &mut Vec<u8>,
    new_inode: u32,
    name: impl AsRef<[u8]>,
    file_type: u8,
) -> Result<usize, &'static str> {
    let name = name.as_ref();
    add_directory_entry_bytes(dir_data, new_inode, name, file_type)
}

pub fn add_directory_entry_bytes(dir_data: &mut Vec<u8>, new_inode: u32, name_bytes: &[u8], file_type: u8) -> Result<usize, &'static str> {
    if name_bytes.is_empty() || name_bytes.len() > 255 {
        return Err("Invalid name length");
    }
    match find_room(dir_data, name_bytes.len())? {
        Some(Room::Empty { offset, rec_len }) => {
            // An empty record big enough: reuse it whole.
            write_dir_entry(dir_data, offset, new_inode, rec_len as u16, name_bytes, file_type);
            Ok(offset)
        }
        Some(Room::Tail { offset, rec_len, used }) => {
            // A live record's unused tail: shrink the record and use the rest.
            dir_data[offset + 4..offset + 6].copy_from_slice(&(used as u16).to_le_bytes());
            let new_offset = offset + used;
            write_dir_entry(dir_data, new_offset, new_inode, (rec_len - used) as u16, name_bytes, file_type);
            Ok(new_offset)
        }
        None => Err("No space in directory"),
    }
}

/// Does some record of `dir_data` have room for an entry with a `name_len`-byte name?
/// When none does, the directory needs another block before the entry can be added.
pub fn has_room(dir_data: &[u8], name_len: usize) -> Result<bool, &'static str> {
    Ok(find_room(dir_data, name_len)?.is_some())
}

/// The room of the emptiest record, 0 when a record is damaged. No record is
/// longer than a block, whose size a record's length has to fit.
pub(super) fn most_room(dir_data: &[u8]) -> u16 {
    let mut most = 0;
    let mut rest = dir_data;
    while !rest.is_empty() {
        let &[i0, i1, i2, i3, len0, len1, name_len, ..] = rest else { return 0 };
        let len = u16::from_le_bytes([len0, len1]);
        if usize::from(len) < MIN_DIR_ENTRY_SIZE || usize::from(len) > rest.len() {
            return 0;
        }
        let used = if super::folders::is_tail(rest) { len } else if [i0, i1, i2, i3] == [0; 4] { 0 } else { required_entry_size(usize::from(name_len)) as u16 };
        most = most.max(len.saturating_sub(used));
        rest = &rest[usize::from(len)..];
    }
    most
}

enum Room {
    Empty { offset: usize, rec_len: usize },
    Tail { offset: usize, rec_len: usize, used: usize },
}

/// The first record with room for a `name_len`-byte name: an empty record at least that big,
/// or a live record whose unused tail is.
fn find_room(dir_data: &[u8], name_len: usize) -> Result<Option<Room>, &'static str> {
    let new_entry_size = required_entry_size(name_len);
    let mut offset = 0usize;
    while offset + MIN_DIR_ENTRY_SIZE <= dir_data.len() {
        let entry_inode = u32::from_le_bytes([
            dir_data[offset],
            dir_data[offset + 1],
            dir_data[offset + 2],
            dir_data[offset + 3],
        ]);
        let rec_len = u16::from_le_bytes([dir_data[offset + 4], dir_data[offset + 5]]) as usize;
        let entry_name_len = dir_data[offset + 6] as usize;

        if rec_len < MIN_DIR_ENTRY_SIZE || rec_len > dir_data.len() - offset {
            return Err("Corrupt directory entry");
        }
        if entry_inode == 0 {
            if rec_len >= new_entry_size && !super::folders::is_tail(&dir_data[offset..]) {
                return Ok(Some(Room::Empty { offset, rec_len }));
            }
        } else {
            let used = required_entry_size(entry_name_len);
            if rec_len.saturating_sub(used) >= new_entry_size {
                return Ok(Some(Room::Tail { offset, rec_len, used }));
            }
        }
        offset += rec_len;
    }
    Ok(None)
}

/// Write a directory entry at the given offset
pub(super) fn write_dir_entry(
    dir_data: &mut [u8],
    offset: usize,
    inode: u32,
    rec_len: u16,
    name: &[u8],
    file_type: u8,
) {
    // Write inode
    dir_data[offset..offset + 4].copy_from_slice(&inode.to_le_bytes());
    // Write rec_len
    dir_data[offset + 4..offset + 6].copy_from_slice(&rec_len.to_le_bytes());
    // Write name_len
    dir_data[offset + 6] = name.len() as u8;
    // Write file_type
    dir_data[offset + 7] = file_type;
    // Write name
    dir_data[offset + 8..offset + 8 + name.len()].copy_from_slice(name);
    // Zero-fill the rest of the record for cleanliness
    for i in (offset + 8 + name.len())..(offset + rec_len as usize) {
        if i < dir_data.len() {
            dir_data[i] = 0;
        }
    }
}

/// Check if a directory is empty (contains only "." and ".." entries)
///
/// # Arguments
/// * `dir_data` - Directory data buffer
///
/// # Returns
/// * `Ok(true)` - Directory is empty (only . and ..)
/// * `Ok(false)` - Directory has other entries
/// * `Err(msg)` - A damaged record hides whether it has
pub fn is_directory_empty(data: &[u8]) -> Result<bool, &'static str> {
    for entry in raw_entries(data) {
        let name = entry?.name;
        if name != b"." && name != b".." {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Point an existing directory entry at another inode
///
/// Finds the entry with the given name and rewrites its inode number and file
/// type in place: a rename that replaces a name, and `..` of a directory
/// moved to another parent.
///
/// # Arguments
/// * `dir_data` - Mutable directory data buffer
/// * `name` - Name of the entry to update
/// * `new_inode` - New inode number
/// * `file_type` - File type of the new inode (EXT2_FT_* constant)
///
/// # Returns
/// * `Ok(offset)` - Byte offset of the updated entry
/// * `Err(msg)` - Entry not found or other error
pub fn update_directory_entry(
    dir_data: &mut [u8],
    name: impl AsRef<[u8]>,
    new_inode: u32,
    file_type: u8,
) -> Result<usize, &'static str> {
    let name = name.as_ref();
    let mut offset = 0usize;

    while offset < dir_data.len() {
        // Ensure we have at least enough bytes for the header
        if offset + MIN_DIR_ENTRY_SIZE > dir_data.len() {
            break;
        }

        // Read existing entry header
        let entry_inode = u32::from_le_bytes([
            dir_data[offset],
            dir_data[offset + 1],
            dir_data[offset + 2],
            dir_data[offset + 3],
        ]);
        let rec_len = u16::from_le_bytes([dir_data[offset + 4], dir_data[offset + 5]]) as usize;
        let entry_name_len = dir_data[offset + 6] as usize;

        if rec_len == 0 || rec_len < MIN_DIR_ENTRY_SIZE {
            return Err("Corrupt directory entry");
        }

        // Check if this is the entry we're looking for
        if entry_inode != 0 && entry_name_len == name.len() {
            let entry_name_offset = offset + MIN_DIR_ENTRY_SIZE;
            if entry_name_offset + entry_name_len <= dir_data.len() {
                let entry_name = &dir_data[entry_name_offset..entry_name_offset + entry_name_len];
                if entry_name == name {
                    // Found it - update the inode number and type
                    dir_data[offset..offset + 4].copy_from_slice(&new_inode.to_le_bytes());
                    dir_data[offset + 7] = file_type;
                    return Ok(offset);
                }
            }
        }

        offset += rec_len;
    }

    Err("Entry not found")
}

/// A borrowed live directory record; iteration allocates no pathname strings.
pub struct RawEntry<'a> {
    pub inode: u32,
    pub file_type: u8,
    pub name: &'a [u8],
    pub offset: usize,
    pub next: usize,
}

/// The live records of a directory's data. Records fill the data to its end,
/// so one that does not fit is damage: the last item is then an error, and no
/// caller can take the records before it for the whole directory.
pub fn raw_entries(data: &[u8]) -> impl Iterator<Item = Result<RawEntry<'_>, &'static str>> {
    let mut offset = 0usize;
    core::iter::from_fn(move || loop {
        let rest = &data[offset..];
        if rest.is_empty() {
            return None;
        }
        let old = offset;
        // What follows a damaged record is unknown.
        offset = data.len();
        let &[i0, i1, i2, i3, len0, len1, name_len, file_type, ..] = rest else {
            return Some(Err("Corrupt directory entry"));
        };
        let inode = u32::from_le_bytes([i0, i1, i2, i3]);
        let len = u16::from_le_bytes([len0, len1]) as usize;
        if len < MIN_DIR_ENTRY_SIZE || len > rest.len() {
            return Some(Err("Corrupt directory entry"));
        }
        if inode != 0 {
            let Some(name) = rest[MIN_DIR_ENTRY_SIZE..len].get(..name_len as usize).filter(|name| !name.is_empty()) else {
                return Some(Err("Corrupt directory entry"));
            };
            offset = old + len;
            return Some(Ok(RawEntry { inode, file_type, name, offset: old, next: offset }));
        }
        offset = old + len;
    })
}

pub fn find_inode(data: &[u8], name: &str) -> Result<Option<u32>, &'static str> {
    find_inode_bytes(data, name.as_bytes())
}

#[cfg(test)]
mod raw_tests {
    use super::*;
    #[test]
    fn entry_mutations_preserve_non_utf8_names() {
        let mut data = alloc::vec![0u8; 1024];
        data[4..6].copy_from_slice(&1024u16.to_le_bytes());
        let raw = b"name\xff";
        let text = "name\u{fffd}";
        add_directory_entry(&mut data, 11, raw, EXT2_FT_REG_FILE).unwrap();
        add_directory_entry(&mut data, 12, text, EXT2_FT_REG_FILE).unwrap();
        assert_eq!(find_inode_bytes(&data, raw), Ok(Some(11)));
        assert_eq!(find_inode(&data, text), Ok(Some(12)));
        update_directory_entry(&mut data, raw, 13, EXT2_FT_SYMLINK).unwrap();
        assert_eq!(find_inode_bytes(&data, raw), Ok(Some(13)));
        assert_eq!(find_inode(&data, text), Ok(Some(12)));
        assert_eq!(remove_entry(&mut data, raw, 1024).unwrap(), 13);
        assert_eq!(find_inode_bytes(&data, raw), Ok(None));
        assert_eq!(find_inode(&data, text), Ok(Some(12)));
    }

    #[test]
    fn borrowed_records_keep_exact_names_and_byte_cookies() {
        let mut data = [0u8;40];
        data[..4].copy_from_slice(&2u32.to_le_bytes()); data[4..6].copy_from_slice(&12u16.to_le_bytes());
        data[6]=1; data[7]=EXT2_FT_DIR; data[8]=b'.';
        data[16..18].copy_from_slice(&12u16.to_le_bytes());
        data[24..28].copy_from_slice(&11u32.to_le_bytes()); data[28..30].copy_from_slice(&16u16.to_le_bytes());
        data[30]=4; data[31]=EXT2_FT_FIFO; data[32..36].copy_from_slice(b"fifo");
        let records: Vec<_> = raw_entries(&data).map(Result::unwrap).collect();
        assert_eq!(records.len(),2);
        assert_eq!((records[0].offset,records[0].next,records[0].name),(0,12,b".".as_slice()));
        assert_eq!((records[1].inode,records[1].file_type,records[1].offset,records[1].next),(11,EXT2_FT_FIFO,24,40));
        assert_eq!(find_inode(&data,"fifo"),Ok(Some(11)));
        data[32]=0xff; assert_eq!(find_inode(&data,"fifo"),Ok(None));
        assert_eq!(raw_entries(&data).nth(1).unwrap().unwrap().name,&[0xff,b'i',b'f',b'o']);
        data[4..6].fill(0);
        let mut damaged = raw_entries(&data);
        assert!(damaged.next().unwrap().is_err() && damaged.next().is_none());
    }
}

struct RawLocation { inode:u32,offset:usize,rec_len:u16,prev_offset:Option<usize>,prev_rec_len:Option<u16> }
fn raw_location(data:&[u8],name:&[u8])->Option<RawLocation>{
    let mut offset=0usize;let mut prev_offset=None;let mut prev_rec_len=None;
    while offset<data.len(){
        let header=data.get(offset..offset.checked_add(8)?)?;
        let inode=u32::from_le_bytes(header[..4].try_into().ok()?);let len=u16::from_le_bytes(header[4..6].try_into().ok()?);
        if len<8||offset.checked_add(len as usize)?>data.len(){return None;}
        let count=header[6] as usize;
        if inode!=0&&count+8<=len as usize&&data.get(offset+8..offset+8+count)?==name{
            return Some(RawLocation{inode,offset,rec_len:len,prev_offset,prev_rec_len});
        }
        prev_offset=Some(offset);prev_rec_len=Some(len);offset+=len as usize;
    }None
}

/// The inode that `name` names. Past a damaged record no name is known to be
/// absent, so there the answer is an error.
pub fn find_inode_bytes(data: &[u8], name: &[u8]) -> Result<Option<u32>, &'static str> {
    for entry in raw_entries(data) {
        let entry = entry?;
        if entry.name == name {
            return Ok(Some(entry.inode));
        }
    }
    Ok(None)
}
