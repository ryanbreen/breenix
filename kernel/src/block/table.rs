//! The partitions a disk's own table describes: a GUID partition table (UEFI
//! 2.10 section 5.3), or the four primary records of a legacy master boot
//! record (section 5.2.1) and the logical partitions inside an extended one.
//!
//! An extended partition begins with a sector like a master boot record, whose
//! records are a logical partition, by its distance from that sector, and a link
//! to the next such sector, by its distance from the start of the extended
//! partition. The chain, the numbers from 5 on in its order, and the first 1024
//! bytes that the extended partition itself has as a node were measured on Linux
//! with tables that sfdisk(8) wrote.

use super::{claims, gpt, BlockDevice, BlockError};
use crate::sync::SpinLock;
use alloc::sync::Arc;
use alloc::vec::Vec;
use core::cell::Cell;

/// Where a master boot record keeps its four records, and the type of the one
/// that stands for a GPT (UEFI 2.10 section 5.2.3).
const RECORDS: core::ops::Range<usize> = 446..510;
const PROTECTIVE: u8 = 0xee;
/// The types of an extended partition: DOS's, the one for large disks, and Linux's.
const EXTENDED: [u8; 3] = [0x05, 0x0f, 0x85];
/// The most sectors with records in one extended partition, so that a damaged
/// chain has an end.
const MOST_LINKS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry {
    /// The entry's place in the table, from 1.
    pub number: u8,
    pub first: u64,
    pub sectors: u64,
}

impl Entry {
    fn overlaps(&self, other: &Self) -> bool {
        self.first < other.first + other.sectors && other.first < self.first + self.sectors
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Unreadable,
    NoMemory,
    /// The table is not replaced while a partition it names is in use. A
    /// BLKPG change is refused so too, and when it would take a number or
    /// sectors another partition has.
    Busy,
    /// A BLKPG change names a partition the table does not have.
    Missing,
    /// A BLKPG change's partition has no sectors, or is not on the disk.
    Invalid,
}

/// The three BLKPG operations (ioctl_list(2); partx(8), addpart(8), delpart(8)
/// and resizepart(8) describe them). Each changes only the kernel's copy of
/// the table, which names the nodes; the disk is not written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Change {
    Add(Entry),
    Delete(u8),
    /// The new size; `first` must be where the partition starts already.
    Resize(Entry),
}

/// Read the table. A disk with no table, or a damaged one, has no partitions.
pub fn read(disk: &dyn BlockDevice) -> Result<Vec<Entry>, Error> {
    let mut entries = Vec::new();
    let Some(mut sector) = sector(disk)? else { return Ok(entries) };
    disk.read_block(1, &mut sector).map_err(unreadable)?;
    if let Ok(header) = gpt::header(&sector, disk.num_blocks()) {
        let whole = walk(disk, &header, |index, found| {
            // Device numbers hold partitions 1 to 255.
            let Some(number) = u8::try_from(index + 1).ok().filter(|_| header.holds(&found)) else {
                return Ok(());
            };
            entries.try_reserve(1).map_err(|_| Error::NoMemory)?;
            entries.push(Entry { number, first: found.first, sectors: found.sectors() });
            Ok(())
        })?;
        if !whole {
            entries.clear();
        }
    } else {
        disk.read_block(0, &mut sector).map_err(unreadable)?;
        let records = legacy(&sector, disk.num_blocks());
        for (entry, _) in records.iter().flatten() {
            entries.try_reserve(1).map_err(|_| Error::NoMemory)?;
            entries.push(*entry);
        }
        if !overlap(&entries) {
            for (outer, _) in records.iter().flatten().filter(|(_, kind)| EXTENDED.contains(kind)) {
                logical(disk, &mut sector, outer, &mut entries)?;
            }
        }
    }
    // UEFI 2.10 sections 5.2.1 and 5.3 allow no overlap, so this one is damaged.
    if overlap(&entries) {
        entries.clear();
    }
    Ok(entries)
}

fn overlap(entries: &[Entry]) -> bool {
    entries.iter().enumerate().any(|(at, one)| entries[..at].iter().any(|two| one.overlaps(two)))
}

/// A buffer for one of the disk's sectors, if the disk can have a table.
fn sector(disk: &dyn BlockDevice) -> Result<Option<Vec<u8>>, Error> {
    let size = disk.block_size();
    if !matches!(size, gpt::SECTOR | gpt::MAX_SECTOR) || disk.num_blocks() < 2 {
        return Ok(None);
    }
    let mut sector = Vec::new();
    sector.try_reserve_exact(size).map_err(|_| Error::NoMemory)?;
    sector.resize(size, 0);
    Ok(Some(sector))
}

/// Give `each` a GPT's used entries with their indexes from 0. False when the
/// entries are damaged, and the caller discards what it was given.
fn walk(
    disk: &dyn BlockDevice,
    header: &gpt::Header,
    mut each: impl FnMut(u32, gpt::Partition) -> Result<(), Error>,
) -> Result<bool, Error> {
    let failure = Cell::new(None);
    let stop = |error| {
        failure.set(Some(error));
        "the walk of the partition table stopped"
    };
    let walked = gpt::entries(
        header,
        |lba, out| disk.read_block(lba, out).map_err(|error| stop(unreadable(error))),
        |index, found| each(index, found).map_err(&stop),
    );
    match failure.get() {
        Some(error) => Err(error),
        None => Ok(walked.is_ok()),
    }
}

fn unreadable(error: BlockError) -> Error {
    if error == BlockError::OutOfMemory { Error::NoMemory } else { Error::Unreadable }
}

/// The type, the first sector, and the sectors of one record.
fn fields(record: &[u8]) -> (u8, u64, u64) {
    let word = |at: usize| u64::from(u32::from_le_bytes([record[at], record[at + 1], record[at + 2], record[at + 3]]));
    (record[4], word(8), word(12))
}

/// The used records of a master boot record with their types. A boot sector's code can sit where
/// the records would, so one record that is not valid refuses the four.
fn legacy(sector: &[u8], blocks: u64) -> [Option<(Entry, u8)>; 4] {
    let mut found = [None; 4];
    if sector[510..512] != [0x55, 0xaa] {
        return found;
    }
    for (index, record) in sector[RECORDS].chunks_exact(16).enumerate() {
        let (kind, first, sectors) = fields(record);
        if kind == 0 || sectors == 0 {
            if record.iter().any(|&byte| byte != 0) { return [None; 4]; }
            continue;
        }
        // A protective record stands for a GPT, and this one did not check out.
        if !matches!(record[0], 0 | 0x80) || kind == PROTECTIVE || first == 0 || first + sectors > blocks {
            return [None; 4];
        }
        found[index] = Some((Entry { number: index as u8 + 1, first, sectors }, kind));
    }
    found
}

/// Add the logical partitions of the extended one `outer`, which `entries` has,
/// as far as they are sound: the chain ends at a sector without the signature, at
/// a partition that leaves the extended one or overlaps another, and at a link
/// that leads out of it or back. `outer` itself is left with the records at its
/// start, as a filesystem on it would destroy the others.
fn logical(disk: &dyn BlockDevice, sector: &mut [u8], outer: &Entry, entries: &mut Vec<Entry>) -> Result<(), Error> {
    let end = outer.first + outer.sectors;
    let Some(place) = entries.iter().position(|entry| entry == outer) else { return Ok(()) };
    entries[place].sectors = outer.sectors.min(1024_u64.div_ceil(sector.len() as u64));
    let mut seen: Vec<u64> = Vec::new();
    let mut at = outer.first;
    while seen.len() < MOST_LINKS && !seen.contains(&at) {
        seen.try_reserve(1).map_err(|_| Error::NoMemory)?;
        seen.push(at);
        disk.read_block(at, sector).map_err(unreadable)?;
        if sector[510..512] != [0x55, 0xaa] {
            break;
        }
        let mut next = None;
        for record in sector[RECORDS].chunks_exact(16) {
            let (kind, first, sectors) = fields(record);
            if kind == 0 || sectors == 0 {
                continue;
            }
            if EXTENDED.contains(&kind) {
                next = next.or(Some(outer.first + first));
                continue;
            }
            // Device numbers hold partitions 1 to 255.
            let last = entries.iter().map(|entry| entry.number).max().unwrap_or(0).max(4);
            let Some(number) = last.checked_add(1) else { return Ok(()) };
            let entry = Entry { number, first: at + first, sectors };
            if first == 0 || entry.first + sectors > end {
                return Ok(());
            }
            if entries[place].overlaps(&entry) && entry.first > outer.first {
                entries[place].sectors = entry.first - outer.first;
            }
            if entries.iter().any(|other| other.overlaps(&entry)) {
                return Ok(());
            }
            entries.try_reserve(1).map_err(|_| Error::NoMemory)?;
            entries.push(entry);
        }
        match next {
            Some(next) if next > outer.first && next < end => at = next,
            _ => break,
        }
    }
    Ok(())
}

type Table = Arc<Vec<Entry>>;
static TABLES: SpinLock<Vec<(usize, Table)>> = SpinLock::new(Vec::new());

/// The partitions the nodes name: the table as the disk held it when it was
/// first looked at, or when BLKRRPART last read it again. A loop device has no
/// partitions until one of them is asked for: its table is read only for
/// LO_FLAGS_PARTSCAN (losetup(8), --partscan).
pub fn known(disk: &dyn BlockDevice) -> Result<Table, Error> {
    let identity = disk.identity();
    if let Some((_, table)) = TABLES.lock().iter().find(|(known, _)| *known == identity) {
        return Ok(table.clone());
    }
    let table = if disk.stacked() { Vec::new() } else { read(disk)? };
    let table = Arc::try_new(table).map_err(|_| Error::NoMemory)?;
    let mut tables = TABLES.lock();
    // Another lookup may have finished first. Both callers get its table.
    if let Some((_, table)) = tables.iter().find(|(known, _)| *known == identity) {
        return Ok(table.clone());
    }
    tables.try_reserve(1).map_err(|_| Error::NoMemory)?;
    tables.push((identity, table.clone()));
    Ok(table)
}

/// Drop the partitions of a disk that is no more.
pub fn forget(identity: usize) {
    let mut tables = TABLES.lock();
    let at = tables.iter().position(|(known, _)| *known == identity);
    let gone = at.map(|at| tables.swap_remove(at));
    drop(tables);
    drop(gone);
}

/// BLKRRPART: read the table again. A partition may have been opened or mounted
/// while it was read. One claimed after the check below finds its sectors in
/// the new table (`claims::find_claimed`), as that takes the tables' lock.
pub fn read_again(disk: &dyn BlockDevice) -> Result<(), Error> {
    known(disk)?;
    let table = Arc::try_new(read(disk)?).map_err(|_| Error::NoMemory)?;
    let mut tables = TABLES.lock();
    let whole = disk.extent();
    if claims::mounted(whole) || claims::swap_on(whole) || claims::partition_open_for_writing(whole) {
        return Err(Error::Busy);
    }
    let known = tables.iter_mut().find(|(known, _)| *known == disk.identity());
    let previous = known.map(|(_, known)| core::mem::replace(known, table));
    drop(tables);
    drop(previous);
    Ok(())
}

/// BLKPG: change the partitions the nodes name. A partition that is mounted
/// or open for writing is not deleted, and keeps all the sectors its user has
/// (a writer of the whole disk is the caller, and does not count). So it can be
/// made longer, and as short again as it was. One claimed while this runs finds
/// the changed table (`claims::find_claimed`), as for `read_again`. Whoever has
/// the partition keeps the sectors it found there, as after BLKRRPART, and a
/// new open has the new ones.
pub fn change(disk: &dyn BlockDevice, change: Change) -> Result<(), Error> {
    known(disk)?;
    let mut tables = TABLES.lock();
    let identity = disk.identity();
    let whole = disk.extent();
    let (_, table) = tables.iter_mut().find(|(known, _)| *known == identity).ok_or(Error::Unreadable)?;
    let mut entries = Vec::new();
    entries.try_reserve_exact(table.len() + 1).map_err(|_| Error::NoMemory)?;
    entries.extend_from_slice(table);
    let number = match change {
        Change::Add(entry) | Change::Resize(entry) => entry.number,
        Change::Delete(number) => number,
    };
    let at = entries.iter().position(|entry| entry.number == number);
    let extent = |entry: &Entry| claims::Extent { disk: whole.disk, first: entry.first, sectors: entry.sectors };
    match (change, at) {
        (Change::Add(entry), None) => {
            fits(disk, &entry)?;
            entries.push(entry);
        }
        (Change::Add(_), Some(_)) => return Err(Error::Busy),
        (Change::Delete(_) | Change::Resize(_), None) => return Err(Error::Missing),
        (Change::Delete(_), Some(at)) => {
            if claims::in_use(extent(&entries[at]), whole) {
                return Err(Error::Busy);
            }
            entries.remove(at);
        }
        (Change::Resize(entry), Some(at)) => {
            if entry.first != entries[at].first {
                return Err(Error::Invalid);
            }
            fits(disk, &entry)?;
            if !claims::holds(extent(&entry), extent(&entries[at]), whole) {
                return Err(Error::Busy);
            }
            entries[at] = entry;
        }
    }
    if overlap(&entries) {
        return Err(Error::Busy);
    }
    entries.sort_unstable_by_key(|entry| entry.number);
    let previous = core::mem::replace(table, Arc::try_new(entries).map_err(|_| Error::NoMemory)?);
    drop(tables);
    drop(previous);
    Ok(())
}

/// A partition numbered as the device numbers allow, with sectors on the disk.
fn fits(disk: &dyn BlockDevice, entry: &Entry) -> Result<(), Error> {
    let end = entry.first.checked_add(entry.sectors).ok_or(Error::Invalid)?;
    if entry.number == 0 || entry.sectors == 0 || end > disk.num_blocks() {
        return Err(Error::Invalid);
    }
    Ok(())
}

/// Whether any of these sectors of the disk (`claims::Extent`) are the
/// persistent install's (`install`).
pub fn holds_install(disk: &dyn BlockDevice, extent: claims::Extent) -> Result<bool, Error> {
    Ok(install(disk)?.iter().any(|part| claims::Extent { disk: extent.disk, ..*part }.overlaps(&extent)))
}

/// The sectors of the disk that are the persistent install's: the partitions of
/// one of its types, as the table reads
/// now. An entry whose range cannot be right counts as everywhere. It
/// reads past the slots that are given nodes, to the table's end. A primary table
/// that is damaged or gone leaves the backup, whose header is in the last sector
/// (UEFI 2.10 section 5.3.2). A sector that cannot be read is an error, and so
/// is a disk with the signs of a GPT and no good copy of it, so a caller that
/// must not write to the install can refuse.
pub fn install(disk: &dyn BlockDevice) -> Result<Vec<claims::Extent>, Error> {
    let Some(mut sector) = sector(disk)? else { return Ok(Vec::new()) };
    let whole = claims::Extent { first: 0, sectors: u64::MAX, ..disk.extent() };
    let mut damaged = false;
    for lba in [1, disk.num_blocks() - 1] {
        disk.read_block(lba, &mut sector).map_err(unreadable)?;
        if let Ok(header) = gpt::header_at(&sector, lba, disk.num_blocks()) {
            let mut install = Vec::new();
            let complete = walk(disk, &header, |_, found| {
                if gpt::PERSISTENT_TYPES.contains(&found.type_guid) {
                    install.try_reserve(1).map_err(|_| Error::NoMemory)?;
                    install.push(match found.last.checked_sub(found.first) {
                        Some(span) => claims::Extent { first: found.first, sectors: span.saturating_add(1), ..whole },
                        None => whole,
                    });
                }
                Ok(())
            })?;
            if complete {
                return Ok(install);
            }
        }
        damaged |= sector.starts_with(gpt::SIGNATURE);
    }
    disk.read_block(0, &mut sector).map_err(unreadable)?;
    damaged |= sector[510..512] == [0x55, 0xaa] && sector[RECORDS].chunks_exact(16).any(|record| record[4] == PROTECTIVE);
    if damaged { Err(Error::Unreadable) } else { Ok(Vec::new()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::claims::{Claim, Extent};
    use alloc::boxed::Box;
    use alloc::vec;

    struct Disk {
        bytes: SpinLock<Vec<u8>>,
        unreadable: Option<u64>,
        /// An open for writing to make during the next read of the table.
        opens: SpinLock<Option<Extent>>,
        opened: SpinLock<Option<Claim>>,
    }

    impl BlockDevice for Disk {
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            if self.unreadable == Some(block) {
                return Err(BlockError::IoError);
            }
            if let Some(extent) = self.opens.lock().take() {
                *self.opened.lock() = Some(Claim::writer(extent).unwrap());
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
        Disk { bytes: SpinLock::new(bytes), unreadable: None, opens: SpinLock::new(None), opened: SpinLock::new(None) }
    }

    fn part(type_guid: gpt::Guid, number: u8, first: u64, last: u64) -> gpt::Partition {
        gpt::Partition { type_guid, unique: gpt::guid(u32::from(number), 2, 3, [4; 8]), first, last }
    }

    const PLAIN: gpt::Guid = gpt::guid(0x0fc6_3daf, 0x8483, 0x4772, [0x8e, 0x79, 0x3d, 0x69, 0xd8, 0x47, 0x7d, 0xe4]);

    /// Whether the install is anywhere on the disk.
    fn on_disk(disk: &Disk) -> Result<bool, Error> {
        holds_install(disk, disk.extent())
    }

    #[test]
    fn a_gpt_names_its_partitions_by_their_place_in_the_table() {
        let unused = part([0; 16], 0, 0, 0);
        // Sector 399 is past the last usable one.
        let outside = part(PLAIN, 4, 300, 399);
        let found = disk(gpt::tests::disk(400, &[part(PLAIN, 1, 100, 199), unused, part(PLAIN, 3, 200, 219), outside]));
        assert_eq!(read(&found), Ok(vec![
            Entry { number: 1, first: 100, sectors: 100 },
            Entry { number: 3, first: 200, sectors: 20 },
        ]));
        assert_eq!(on_disk(&found), Ok(false));
    }

    #[test]
    fn each_persistent_type_marks_the_disk_as_the_installs() {
        for kind in [gpt::SYSTEM_TYPE, gpt::HOME_TYPE, gpt::BREENFS_SYSTEM_TYPE, gpt::BREENFS_HOME_TYPE] {
            let install = gpt::tests::disk(400, &[part(gpt::TEST_ROOT_TYPE, 1, 100, 199), part(kind, 2, 200, 299)]);
            assert_eq!(on_disk(&disk(install)), Ok(true), "{kind:x?}");
        }
        let test_only = gpt::tests::disk(400, &[part(gpt::TEST_ROOT_TYPE, 1, 100, 199)]);
        assert_eq!(on_disk(&disk(test_only)), Ok(false));
    }

    #[test]
    fn the_install_holds_its_own_partitions_and_not_their_neighbours() {
        let found = disk(gpt::tests::disk(400, &[
            part(PLAIN, 1, 50, 99),
            part(gpt::BREENFS_SYSTEM_TYPE, 2, 100, 199),
            part(gpt::BREENFS_HOME_TYPE, 3, 200, 299),
        ]));
        let at = |first, sectors| holds_install(&found, Extent { first, sectors, ..found.extent() });
        assert_eq!(at(50, 50), Ok(false));
        assert_eq!(at(300, 50), Ok(false));
        for (first, sectors) in [(0, 400), (50, 51), (100, 100), (199, 1), (299, 50)] {
            assert_eq!(at(first, sectors), Ok(true), "{first}+{sectors}");
        }
        // An entry that ends before it begins.
        let backwards = disk(gpt::tests::disk(400, &[part(gpt::BREENFS_HOME_TYPE, 1, 200, 199)]));
        assert_eq!(holds_install(&backwards, Extent { first: 50, sectors: 50, ..backwards.extent() }), Ok(true));
    }

    #[test]
    fn a_table_that_cannot_be_read_is_an_error_and_a_damaged_one_is_no_table() {
        let bytes = gpt::tests::disk(400, &[part(gpt::SYSTEM_TYPE, 1, 100, 199)]);
        for unreadable in [1, 2, 33] {
            let failing = Disk { unreadable: Some(unreadable), ..disk(bytes.clone()) };
            assert_eq!(on_disk(&failing), Err(Error::Unreadable), "sector {unreadable}");
        }
        let mut damaged = bytes;
        damaged[2 * 512 + 40] ^= 1;
        assert_eq!(read(&disk(damaged)), Ok(vec![]));
        assert_eq!(read(&disk(vec![0; 400 * 512])), Ok(vec![]));
    }

    /// Give the disk the backup of its table: the same entries before a header
    /// in the last sector (UEFI 2.10 section 5.3.2).
    fn back_up(bytes: &mut [u8]) {
        let last = bytes.len() / 512 - 1;
        bytes.copy_within(2 * 512..34 * 512, (last - 32) * 512);
        bytes.copy_within(512..1024, last * 512);
        let header = &mut bytes[last * 512..];
        header[16..20].fill(0);
        header[24..32].copy_from_slice(&(last as u64).to_le_bytes());
        header[32..40].copy_from_slice(&1u64.to_le_bytes());
        header[72..80].copy_from_slice(&(last as u64 - 32).to_le_bytes());
        let crc = gpt::crc32(&header[..92]);
        header[16..20].copy_from_slice(&crc.to_le_bytes());
    }

    #[test]
    fn a_damaged_table_answers_from_its_backup_or_not_at_all() {
        for (kind, install) in [(gpt::SYSTEM_TYPE, true), (PLAIN, false)] {
            let bytes = gpt::tests::disk(400, &[part(kind, 1, 100, 199)]);
            // The header, and then an entry.
            for at in [512 + 40, 2 * 512 + 40] {
                let (mut alone, mut backed) = (bytes.clone(), bytes.clone());
                back_up(&mut backed);
                alone[at] ^= 1;
                backed[at] ^= 1;
                assert_eq!(on_disk(&disk(alone)), Err(Error::Unreadable), "byte {at}");
                assert_eq!(on_disk(&disk(backed)), Ok(install), "byte {at}");
            }
            let mut erased = bytes.clone();
            back_up(&mut erased);
            erased[..34 * 512].fill(0);
            assert_eq!(on_disk(&disk(erased)), Ok(install));
        }
        // A protective record promises a table that is missing.
        let mut bytes = vec![0; 400 * 512];
        record(&mut bytes, 0, 0, 0xee, 1, 399);
        assert_eq!(on_disk(&disk(bytes)), Err(Error::Unreadable));
        assert_eq!(on_disk(&disk(vec![0; 400 * 512])), Ok(false));
    }

    #[test]
    fn an_install_is_found_in_a_slot_no_node_has() {
        // Slot 300 of 1,024, in a range no node would be given either.
        let mut bytes = vec![0; 1000 * 512];
        bytes[..400 * 512].copy_from_slice(&gpt::tests::disk(400, &[]));
        let at = 2 * 512 + 299 * 128;
        bytes[at..at + 16].copy_from_slice(&gpt::HOME_TYPE);
        bytes[at + 16] = 1;
        bytes[at + 32..at + 40].copy_from_slice(&300u64.to_le_bytes());
        bytes[at + 40..at + 48].copy_from_slice(&399u64.to_le_bytes());
        let entries = gpt::crc32(&bytes[2 * 512..][..1024 * 128]);
        let header = &mut bytes[512..1024];
        header[16..20].fill(0);
        header[80..84].copy_from_slice(&1024u32.to_le_bytes());
        header[88..92].copy_from_slice(&entries.to_le_bytes());
        let crc = gpt::crc32(&header[..92]);
        header[16..20].copy_from_slice(&crc.to_le_bytes());
        let found = disk(bytes);
        assert_eq!(read(&found), Ok(vec![]));
        assert_eq!(on_disk(&found), Ok(true));
    }

    #[test]
    fn a_table_whose_partitions_overlap_gives_none() {
        let apart = [part(PLAIN, 1, 100, 199), part(PLAIN, 2, 200, 219)];
        assert_eq!(read(&disk(gpt::tests::disk(400, &apart))).unwrap().len(), 2);
        let overlapping = [part(PLAIN, 1, 100, 199), part(PLAIN, 2, 199, 219)];
        assert_eq!(read(&disk(gpt::tests::disk(400, &overlapping))), Ok(vec![]));
        let mut bytes = vec![0; 400 * 512];
        record(&mut bytes, 0, 0, 0x83, 100, 100);
        record(&mut bytes, 1, 0, 0x83, 150, 100);
        assert_eq!(read(&disk(bytes)), Ok(vec![]));
    }

    #[test]
    fn a_table_is_not_replaced_under_a_partition_opened_while_it_was_read() {
        let changing = disk(gpt::tests::disk(400, &[part(PLAIN, 1, 100, 199)]));
        assert_eq!(known(&changing).unwrap()[0].first, 100);
        *changing.bytes.lock() = gpt::tests::disk(400, &[part(PLAIN, 1, 200, 299)]);
        let extent = Extent { disk: changing.identity(), first: 100, sectors: 100 };
        *changing.opens.lock() = Some(extent);
        assert_eq!(read_again(&changing), Err(Error::Busy));
        assert!(changing.opened.lock().take().is_some());
        assert_eq!(known(&changing).unwrap()[0].first, 100);
        read_again(&changing).unwrap();
        assert_eq!(known(&changing).unwrap()[0].first, 200);
    }

    #[test]
    fn a_claim_is_of_the_sectors_the_table_gives_once_it_is_made() {
        struct Part(u64);
        impl BlockDevice for Part {
            fn extent(&self) -> Extent { Extent { disk: 0xc1a1_0006, first: self.0, sectors: 50 } }
            fn read_block(&self, _: u64, _: &mut [u8]) -> Result<(), BlockError> { Err(BlockError::IoError) }
            fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> { Err(BlockError::IoError) }
            fn block_size(&self) -> usize { 512 }
            fn num_blocks(&self) -> u64 { 50 }
            fn flush(&self) -> Result<(), BlockError> { Ok(()) }
        }
        // The table changes between finding the partition and claiming it.
        let first = Cell::new(100);
        let find = || -> Option<Box<dyn BlockDevice>> { Some(Box::new(Part(first.replace(200)))) };
        let (device, _claim) = claims::find_claimed(find, Claim::writer).unwrap().unwrap();
        assert_eq!(device.extent().first, 200);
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
            Entry { number: 1, first: 63, sectors: 100 },
            Entry { number: 3, first: 200, sectors: 200 },
        ]));
        // A FAT boot sector has the signature and code where the records go.
        for (status, kind, first, sectors) in [(0x33, 0x83, 1, 1), (0, 0x83, 390, 11), (0, 0xee, 1, 399), (0, 0x83, 0, 8)] {
            let mut bytes = bytes.clone();
            record(&mut bytes, 1, status, kind, first, sectors);
            assert_eq!(read(&disk(bytes)), Ok(vec![]), "{status:#x} {kind:#x} {first} {sectors}");
        }
    }

    /// Records at sector `at`: a type, the first sector, and the sectors.
    fn records(bytes: &mut [u8], at: usize, records: &[(u8, u32, u32)]) {
        for (index, &(kind, first, sectors)) in records.iter().enumerate() {
            record(&mut bytes[at * 512..][..512], index, 0, kind, first, sectors);
        }
    }

    #[test]
    fn an_extended_partition_gives_its_logical_ones_in_the_order_of_the_chain() {
        let entry = |number, first, sectors| Entry { number, first, sectors };
        for kind in EXTENDED {
            // As sfdisk(8) writes them: a partition is counted from its own records, and a link
            // from the start of the extended partition.
            let mut bytes = vec![0; 1000 * 512];
            records(&mut bytes, 0, &[(0x83, 10, 40), (kind, 100, 800)]);
            records(&mut bytes, 100, &[(0x83, 100, 50), (5, 200, 200)]);
            records(&mut bytes, 300, &[(0x82, 50, 100), (5, 600, 50)]);
            records(&mut bytes, 700, &[(0x83, 20, 180)]);
            assert_eq!(read(&disk(bytes.clone())), Ok(vec![
                entry(1, 10, 40), entry(2, 100, 2), entry(5, 200, 50), entry(6, 350, 100), entry(7, 720, 180),
            ]));
            // What is damaged ends the chain, and what came before it stays.
            let good = [entry(1, 10, 40), entry(2, 100, 2), entry(5, 200, 50)];
            for damage in [(0x83, 50, 551), (0x83, 0, 10), (0x83, 900, 1)] {
                let mut bytes = bytes.clone();
                records(&mut bytes, 300, &[damage, (5, 600, 50)]);
                assert_eq!(read(&disk(bytes)).unwrap(), good, "{damage:?}");
            }
            bytes[300 * 512 + 510] = 0;
            assert_eq!(read(&disk(bytes.clone())).unwrap(), good);
            for link in [800, u32::MAX] {
                records(&mut bytes, 100, &[(0x83, 100, 50), (5, link, 1)]);
                assert_eq!(read(&disk(bytes.clone())).unwrap(), good, "{link}");
            }
            let failing = Disk { unreadable: Some(100), ..disk(bytes) };
            assert_eq!(read(&failing), Err(Error::Unreadable));
        }
    }

    #[test]
    fn a_chain_of_logical_partitions_has_an_end() {
        let numbers = |bytes: Vec<u8>| read(&disk(bytes)).unwrap().iter().map(|entry| entry.number).collect::<Vec<_>>();
        // One that leads back, to an empty link and to one with a partition.
        let mut bytes = vec![0; 1000 * 512];
        records(&mut bytes, 0, &[(5, 100, 800)]);
        records(&mut bytes, 100, &[(0, 0, 0), (5, 200, 10)]);
        records(&mut bytes, 300, &[(0x83, 10, 10), (5, 200, 10)]);
        assert_eq!(numbers(bytes.clone()), [1, 5]);
        // The next records can be before these.
        records(&mut bytes, 300, &[(0x83, 10, 10), (5, 50, 10)]);
        records(&mut bytes, 150, &[(0x83, 1, 10), (5, 200, 10)]);
        assert_eq!(numbers(bytes), [1, 5, 6]);
        // One partition right behind the first records.
        let mut bytes = vec![0; 1000 * 512];
        records(&mut bytes, 0, &[(5, 100, 800)]);
        records(&mut bytes, 100, &[(0x83, 1, 10)]);
        assert_eq!(read(&disk(bytes)).unwrap()[0].sectors, 1);
        // More than there are numbers for.
        let mut bytes = vec![0; 2000 * 512];
        records(&mut bytes, 0, &[(5, 10, 1900)]);
        for at in 0..300 {
            records(&mut bytes, 10 + at * 4, &[(0x83, 1, 2), (5, at as u32 * 4 + 4, 4)]);
        }
        let numbers = numbers(bytes);
        assert_eq!((numbers.len(), numbers.last()), (252, Some(&255)));
    }

    #[test]
    fn blkpg_changes_only_the_kernels_copy_of_the_table() {
        let changing = disk(gpt::tests::disk(400, &[part(PLAIN, 1, 100, 199)]));
        let on_disk = changing.bytes.lock().clone();
        let entry = |number, first, sectors| Entry { number, first, sectors };
        // Number 1 is taken, 150 overlaps it, and 390 + 20 is past the disk.
        assert_eq!(change(&changing, Change::Add(entry(1, 300, 10))), Err(Error::Busy));
        assert_eq!(change(&changing, Change::Add(entry(2, 150, 100))), Err(Error::Busy));
        assert_eq!(change(&changing, Change::Add(entry(2, 390, 20))), Err(Error::Invalid));
        assert_eq!(change(&changing, Change::Add(entry(0, 300, 10))), Err(Error::Invalid));
        assert_eq!(change(&changing, Change::Add(entry(2, 300, 0))), Err(Error::Invalid));
        change(&changing, Change::Add(entry(7, 300, 10))).unwrap();
        assert_eq!(known(&changing).unwrap().as_slice(), &[entry(1, 100, 100), entry(7, 300, 10)]);
        // A resize keeps the start, and does not reach another partition.
        assert_eq!(change(&changing, Change::Resize(entry(7, 301, 10))), Err(Error::Invalid));
        assert_eq!(change(&changing, Change::Resize(entry(1, 100, 201))), Err(Error::Busy));
        assert_eq!(change(&changing, Change::Resize(entry(3, 300, 10))), Err(Error::Missing));
        change(&changing, Change::Resize(entry(7, 300, 50))).unwrap();
        assert_eq!(known(&changing).unwrap()[1], entry(7, 300, 50));
        // A partition in use is not deleted, and never made shorter than it was for its user. It
        // can be made longer, up to the next one.
        change(&changing, Change::Add(entry(8, 380, 10))).unwrap();
        for take in [Claim::writer, Claim::mount, Claim::volume, Claim::swap, Claim::sole] {
            let claim = take(Extent { disk: changing.identity(), first: 300, sectors: 50 }).unwrap();
            assert_eq!(change(&changing, Change::Delete(7)), Err(Error::Busy));
            assert_eq!(change(&changing, Change::Resize(entry(7, 300, 49))), Err(Error::Busy));
            assert_eq!(change(&changing, Change::Resize(entry(7, 299, 60))), Err(Error::Invalid));
            assert_eq!(change(&changing, Change::Resize(entry(7, 300, 81))), Err(Error::Busy));
            change(&changing, Change::Resize(entry(7, 300, 80))).unwrap();
            assert_eq!(change(&changing, Change::Delete(7)), Err(Error::Busy));
            change(&changing, Change::Resize(entry(7, 300, 50))).unwrap();
            drop(claim);
        }
        change(&changing, Change::Delete(8)).unwrap();
        // The caller's own whole-disk writer (an O_RDWR open of the disk
        // node) is the one changing the table, as for BLKRRPART.
        let whole = Claim::disk(changing.extent()).unwrap();
        change(&changing, Change::Resize(entry(7, 300, 40))).unwrap();
        change(&changing, Change::Delete(7)).unwrap();
        change(&changing, Change::Add(entry(7, 300, 50))).unwrap();
        drop(whole);
        change(&changing, Change::Delete(7)).unwrap();
        assert_eq!(change(&changing, Change::Delete(7)), Err(Error::Missing));
        assert_eq!(known(&changing).unwrap().as_slice(), &[entry(1, 100, 100)]);
        // The disk's bytes are as they were, and BLKRRPART reads it again.
        assert_eq!(*changing.bytes.lock(), on_disk);
        change(&changing, Change::Add(entry(2, 300, 10))).unwrap();
        read_again(&changing).unwrap();
        assert_eq!(known(&changing).unwrap().as_slice(), &[entry(1, 100, 100)]);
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
