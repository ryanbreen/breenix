//! The partitions a disk's own table describes: a GUID partition table (UEFI
//! 2.10 section 5.3), or the four primary records of a legacy master boot
//! record (section 5.2.1). The logical partitions inside an extended one are
//! not read.

use super::{gpt, BlockDevice, BlockError};
use crate::sync::SpinLock;
use alloc::sync::Arc;
use alloc::vec::Vec;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The entry's place in the table, from 1.
    pub number: u8,
    pub first: u64,
    pub sectors: u64,
    /// The persistent install's system or home, by type GUID.
    pub persistent: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unreadable,
    NoMemory,
}

/// Read the table. A disk with no table, or a damaged one, has no partitions.
pub fn read(disk: &dyn BlockDevice) -> Result<Vec<Entry>, Error> {
    let size = disk.block_size();
    let mut entries = Vec::new();
    if !matches!(size, gpt::SECTOR | gpt::MAX_SECTOR) || disk.num_blocks() < 2 {
        return Ok(entries);
    }
    let mut sector = Vec::new();
    sector.try_reserve_exact(size).map_err(|_| Error::NoMemory)?;
    sector.resize(size, 0);
    disk.read_block(1, &mut sector).map_err(unreadable)?;
    if let Ok(header) = gpt::header(&sector, disk.num_blocks()) {
        let mut failure = None;
        let whole = gpt::entries(
            &header,
            |lba, out| {
                disk.read_block(lba, out).map_err(|error| {
                    failure = Some(unreadable(error));
                    "a partition table sector is unreadable"
                })
            },
            |index, found| {
                // Device numbers hold partitions 1 to 255.
                let Some(number) = u8::try_from(index + 1).ok().filter(|_| header.holds(&found)) else {
                    return Ok(());
                };
                entries.try_reserve(1).map_err(|_| "no memory for the partitions")?;
                entries.push(Entry {
                    number,
                    first: found.first,
                    sectors: found.sectors(),
                    persistent: gpt::PERSISTENT_TYPES.contains(&found.type_guid),
                });
                Ok(())
            },
        );
        return match (whole, failure) {
            (Ok(()), _) => Ok(entries),
            (Err(_), Some(error)) => Err(error),
            (Err("no memory for the partitions"), None) => Err(Error::NoMemory),
            (Err(_), None) => Ok(Vec::new()),
        };
    }
    disk.read_block(0, &mut sector).map_err(unreadable)?;
    for (number, first, sectors) in legacy(&sector, disk.num_blocks()).into_iter().flatten() {
        entries.try_reserve(1).map_err(|_| Error::NoMemory)?;
        entries.push(Entry { number, first, sectors, persistent: false });
    }
    Ok(entries)
}

fn unreadable(error: BlockError) -> Error {
    if error == BlockError::OutOfMemory { Error::NoMemory } else { Error::Unreadable }
}

/// The used records of a master boot record. A boot sector's code can sit where
/// the records would, so one record that is not valid refuses the four.
fn legacy(sector: &[u8], blocks: u64) -> [Option<(u8, u64, u64)>; 4] {
    const RECORDS: usize = 446;
    const PROTECTIVE: u8 = 0xee;
    let mut found = [None; 4];
    if sector[510..512] != [0x55, 0xaa] {
        return found;
    }
    for (index, record) in sector[RECORDS..510].chunks_exact(16).enumerate() {
        let word = |at: usize| u64::from(u32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]]));
        let (kind, first, sectors) = (record[4], word(8), word(12));
        if kind == 0 || sectors == 0 {
            if record.iter().any(|&byte| byte != 0) { return [None; 4]; }
            continue;
        }
        // A protective record stands for a GPT, and this one did not check out.
        if !matches!(record[0], 0 | 0x80) || kind == PROTECTIVE || first == 0 || first + sectors > blocks {
            return [None; 4];
        }
        found[index] = Some((index as u8 + 1, first, sectors));
    }
    found
}

type Table = Arc<Vec<Entry>>;
static TABLES: SpinLock<Vec<(usize, Table)>> = SpinLock::new(Vec::new());

/// The partitions the nodes name: the table as the disk held it when it was
/// first looked at, or when BLKRRPART last read it again.
pub fn known(disk: &dyn BlockDevice) -> Result<Table, Error> {
    let identity = disk.identity();
    if let Some((_, table)) = TABLES.lock().iter().find(|(known, _)| *known == identity) {
        return Ok(table.clone());
    }
    let table = Arc::try_new(read(disk)?).map_err(|_| Error::NoMemory)?;
    let mut tables = TABLES.lock();
    // Another lookup may have finished first. Both callers get its table.
    if let Some((_, table)) = tables.iter().find(|(known, _)| *known == identity) {
        return Ok(table.clone());
    }
    tables.try_reserve(1).map_err(|_| Error::NoMemory)?;
    tables.push((identity, table.clone()));
    Ok(table)
}

/// BLKRRPART: read the table again.
pub fn read_again(disk: &dyn BlockDevice) -> Result<(), Error> {
    known(disk)?;
    let table = Arc::try_new(read(disk)?).map_err(|_| Error::NoMemory)?;
    let mut tables = TABLES.lock();
    let known = tables.iter_mut().find(|(known, _)| *known == disk.identity());
    let previous = known.map(|(_, known)| core::mem::replace(known, table));
    drop(tables);
    drop(previous);
    Ok(())
}

/// Whether the disk carries the persistent install, as its table reads now. A
/// table that cannot be read is an error, so a caller that must not write to
/// the install can refuse.
pub fn holds_install(disk: &dyn BlockDevice) -> Result<bool, Error> {
    Ok(read(disk)?.iter().any(|entry| entry.persistent))
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    struct Disk {
        bytes: SpinLock<Vec<u8>>,
        unreadable: Option<u64>,
    }

    impl BlockDevice for Disk {
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            if self.unreadable == Some(block) {
                return Err(BlockError::IoError);
            }
            let at = block as usize * 512;
            buf.copy_from_slice(&self.bytes.lock()[at..at + 512]);
            Ok(())
        }
        fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> { Err(BlockError::IoError) }
        fn block_size(&self) -> usize { 512 }
        fn num_blocks(&self) -> u64 { self.bytes.lock().len() as u64 / 512 }
        fn flush(&self) -> Result<(), BlockError> { Ok(()) }
    }

    fn disk(bytes: Vec<u8>) -> Disk {
        Disk { bytes: SpinLock::new(bytes), unreadable: None }
    }

    fn part(type_guid: gpt::Guid, number: u8, first: u64, last: u64) -> gpt::Partition {
        gpt::Partition { type_guid, unique: gpt::guid(u32::from(number), 2, 3, [4; 8]), first, last }
    }

    const PLAIN: gpt::Guid = gpt::guid(0x0fc6_3daf, 0x8483, 0x4772, [0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4]);

    #[test]
    fn a_gpt_names_its_partitions_by_their_place_in_the_table() {
        let unused = part([0; 16], 0, 0, 0);
        // Sector 399 is past the last usable one.
        let outside = part(PLAIN, 4, 300, 399);
        let found = disk(gpt::tests::disk(400, &[part(PLAIN, 1, 100, 199), unused, part(PLAIN, 3, 200, 219), outside]));
        assert_eq!(read(&found), Ok(vec![
            Entry { number: 1, first: 100, sectors: 100, persistent: false },
            Entry { number: 3, first: 200, sectors: 20, persistent: false },
        ]));
        assert_eq!(holds_install(&found), Ok(false));
    }

    #[test]
    fn each_persistent_type_marks_the_disk_as_the_installs() {
        for kind in [gpt::SYSTEM_TYPE, gpt::HOME_TYPE, gpt::BREENFS_SYSTEM_TYPE, gpt::BREENFS_HOME_TYPE] {
            let install = gpt::tests::disk(400, &[part(gpt::TEST_ROOT_TYPE, 1, 100, 199), part(kind, 2, 200, 299)]);
            assert_eq!(holds_install(&disk(install)), Ok(true), "{kind:x?}");
        }
        let test_only = gpt::tests::disk(400, &[part(gpt::TEST_ROOT_TYPE, 1, 100, 199)]);
        assert_eq!(holds_install(&disk(test_only)), Ok(false));
    }

    #[test]
    fn a_table_that_cannot_be_read_is_an_error_and_a_damaged_one_is_no_table() {
        let bytes = gpt::tests::disk(400, &[part(gpt::SYSTEM_TYPE, 1, 100, 199)]);
        for unreadable in [1, 2, 33] {
            let failing = Disk { bytes: SpinLock::new(bytes.clone()), unreadable: Some(unreadable) };
            assert_eq!(holds_install(&failing), Err(Error::Unreadable), "sector {unreadable}");
        }
        let mut damaged = bytes;
        damaged[2 * 512 + 40] ^= 1;
        assert_eq!(read(&disk(damaged)), Ok(vec![]));
        assert_eq!(read(&disk(vec![0; 400 * 512])), Ok(vec![]));
    }

    fn record(bytes: &mut [u8], index: usize, status: u8, kind: u8, first: u32, sectors: u32) {
        let record = &mut bytes[446 + 16 * index..][..16];
        record[0] = status;
        record[4] = kind;
        record[8..12].copy_from_slice(&first.to_le_bytes());
        record[12..16].copy_from_slice(&sectors.to_le_bytes());
        bytes[510..512].copy_from_slice(&[0x55, 0xaa]);
    }

    #[test]
    fn a_master_boot_record_gives_its_primary_partitions_or_nothing() {
        let mut bytes = vec![0; 400 * 512];
        record(&mut bytes, 0, 0x80, 0x0c, 63, 100);
        record(&mut bytes, 2, 0, 0x83, 200, 200);
        assert_eq!(read(&disk(bytes.clone())), Ok(vec![
            Entry { number: 1, first: 63, sectors: 100, persistent: false },
            Entry { number: 3, first: 200, sectors: 200, persistent: false },
        ]));
        // A FAT boot sector has the signature and code where the records go.
        for (status, kind, first, sectors) in [(0x33, 0x83, 1, 1), (0, 0x83, 390, 11), (0, 0xee, 1, 399), (0, 0x83, 0, 8)] {
            let mut bytes = bytes.clone();
            record(&mut bytes, 1, status, kind, first, sectors);
            assert_eq!(read(&disk(bytes)), Ok(vec![]), "{status:#x} {kind:#x} {first} {sectors}");
        }
    }

    #[test]
    fn the_known_table_changes_only_when_it_is_read_again() {
        let changing = disk(gpt::tests::disk(400, &[part(PLAIN, 1, 100, 199)]));
        assert_eq!(known(&changing).unwrap().len(), 1);
        *changing.bytes.lock() = gpt::tests::disk(400, &[part(PLAIN, 1, 100, 199), part(PLAIN, 2, 200, 219)]);
        assert_eq!(known(&changing).unwrap().len(), 1);
        read_again(&changing).unwrap();
        assert_eq!(known(&changing).unwrap().len(), 2);
    }
}
