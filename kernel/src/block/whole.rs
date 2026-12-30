//! A write through the node of a whole disk, some parts of which can be in use.
//!
//! The disk opens for writing while a partition of it is mounted, is swap, or is
//! open with O_EXCL, since its table and the partitions beside that one are
//! nobody's then. A write is refused as a whole, before any byte of it is on the
//! disk, where it touches a sector of a partition in use. This is stricter than
//! Linux, which lets root write over a mounted filesystem. A device that is open
//! with O_EXCL needs none of this: nobody else has any part of it.

use super::claims::{self, Claim, Extent, Refused};
#[cfg(any(target_arch = "x86_64", test))]
use super::Opening;
use super::{bytes, table, BlockDevice};

/// Lets one write go to the disk, until it is dropped.
pub struct Admitted {
    // Dropped first, so the fence is closed again before the sectors can be
    // mounted.
    #[cfg(any(target_arch = "x86_64", test))]
    _opening: Option<Opening>,
    _claim: Claim,
}

/// The sectors that `length` bytes at `offset` of `disk` touch; `None` if none
/// of them are on it.
fn touched(disk: &dyn BlockDevice, offset: u64, length: u64) -> Option<Extent> {
    let (sector, whole) = (disk.block_size() as u64, disk.extent());
    let end = offset.saturating_add(length).min(bytes::size(disk));
    let first = offset / sector;
    (offset < end).then(|| Extent { first: whole.first + first, sectors: end.div_ceil(sector) - first, ..whole })
}

/// Admit a write of `length` bytes at `offset` of the whole disk `disk`. It is
/// `Busy` if one of its sectors is in a partition in use, or in `kept`. `None`
/// is a write that has no byte on the disk.
pub fn admit(disk: &dyn BlockDevice, kept: &[Extent], offset: u64, length: u64) -> Result<Option<Admitted>, table::Error> {
    let Some(touched) = touched(disk, offset, length) else { return Ok(None) };
    // No filesystem comes to these sectors before the write is done.
    let claim = Claim::write(touched).map_err(|refused| match refused {
        Refused::Busy => table::Error::Busy,
        Refused::NoMemory => table::Error::NoMemory,
    })?;
    // A filesystem can have less than its partition, which may have been made
    // longer. The rest of the partition is not free for that.
    let of_one_in_use = |entry: &table::Entry| {
        let part = Extent { first: entry.first, sectors: entry.sectors, ..touched };
        part.overlaps(&touched) && claims::alone(part)
    };
    if kept.iter().any(|kept| kept.overlaps(&touched)) || table::known(disk)?.iter().any(of_one_in_use) {
        return Err(table::Error::Busy);
    }
    #[cfg(any(target_arch = "x86_64", test))]
    let _opening = match disk.hardware_disk() {
        Some(disk) => Some(Opening::of(disk, touched.first, touched.sectors).ok_or(table::Error::NoMemory)?),
        None => None,
    };
    Ok(Some(Admitted {
        #[cfg(any(target_arch = "x86_64", test))]
        _opening,
        _claim: claim,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::block::{BlockError, HardwareDisk};
    use crate::sync::SpinLock;
    use alloc::vec;
    use alloc::vec::Vec;

    /// A disk behind the write fence.
    struct Disk {
        bytes: SpinLock<Vec<u8>>,
        sector: usize,
    }

    impl Disk {
        fn fence(&self) -> HardwareDisk {
            HardwareDisk::Virtio(self.identity())
        }
    }

    impl BlockDevice for Disk {
        fn hardware_disk(&self) -> Option<HardwareDisk> {
            Some(self.fence())
        }
        fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
            let at = block as usize * self.sector;
            buf.copy_from_slice(&self.bytes.lock()[at..at + self.sector]);
            Ok(())
        }
        fn write_block(&self, block: u64, buf: &[u8]) -> Result<(), BlockError> {
            assert!(Opening::allows(self.fence(), block, 1), "sector {block} is behind the fence");
            let at = block as usize * self.sector;
            self.bytes.lock()[at..at + self.sector].copy_from_slice(buf);
            Ok(())
        }
        fn block_size(&self) -> usize {
            self.sector
        }
        fn num_blocks(&self) -> u64 {
            (self.bytes.lock().len() / self.sector) as u64
        }
        fn flush(&self) -> Result<(), BlockError> {
            Ok(())
        }
    }

    /// Two primary partitions, and two logical ones in an extended one.
    fn disk(sector: usize) -> Disk {
        let mut bytes = vec![0x11; 1000 * sector];
        let mut records = |at: usize, records: &[(u8, u32, u32)]| {
            let table = &mut bytes[at * sector..][..512];
            table[446..510].fill(0);
            table[510..].copy_from_slice(&[0x55, 0xaa]);
            for (record, &(kind, first, sectors)) in table[446..].chunks_exact_mut(16).zip(records) {
                record[4] = kind;
                record[8..12].copy_from_slice(&first.to_le_bytes());
                record[12..].copy_from_slice(&sectors.to_le_bytes());
            }
        };
        records(0, &[(0x83, 10, 190), (0x83, 200, 100), (5, 300, 600)]);
        records(300, &[(0x83, 10, 200), (5, 300, 300)]);
        records(600, &[(0x83, 10, 200)]);
        Disk { bytes: SpinLock::new(bytes), sector }
    }

    fn write(disk: &Disk, kept: &[Extent], offset: u64, data: &[u8]) -> Result<usize, table::Error> {
        let _admitted = admit(disk, kept, offset, data.len() as u64)?;
        bytes::write(disk, offset, data).map_err(|_| table::Error::Unreadable)
    }

    /// Writes of any place and length through a whole disk, whose partitions come into use and
    /// go out of it meanwhile, against what the rule says of each byte.
    #[test]
    fn a_write_through_the_whole_disk_reaches_all_but_the_partitions_in_use() {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut random = move |below: u64| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state % below
        };
        let takes = [Claim::mount, Claim::volume, Claim::swap, Claim::sole];
        for (sector, turns) in [(512, 6000), (4096, 2000)] {
            let disk = disk(sector);
            let table = table::known(&disk).unwrap();
            assert_eq!(table.iter().map(|part| part.number).collect::<Vec<_>>(), [1, 2, 3, 5, 6]);
            let mut model = disk.bytes.lock().clone();
            let size = model.len() as u64;
            let _open = Claim::disk(disk.extent()).unwrap();
            let mut used: Vec<Option<Claim>> = table.iter().map(|_| None).collect();
            let (mut refused, mut written) = (0, 0);
            for turn in 0..turns {
                if turn % 8 == 0 {
                    let at = random(used.len() as u64) as usize;
                    let part = Extent { first: table[at].first, sectors: table[at].sectors, ..disk.extent() };
                    // One that has less than its partition, as after that was made longer.
                    let less = Extent { sectors: 1 + random(part.sectors), ..part };
                    let take = takes[random(4) as usize];
                    used[at] = if used[at].is_some() { None } else { Some(take([part, less][random(2) as usize]).unwrap()) };
                }
                // Many of them begin or end where a partition does.
                let edge = table[random(5) as usize];
                let edge = [edge.first, edge.first + edge.sectors][random(2) as usize] * sector as u64;
                let offset = match random(3) {
                    0 => random(size + 100),
                    1 => edge.saturating_sub(random(2) * sector as u64),
                    _ => edge.saturating_sub(random(3)),
                };
                let length = [random(20), random(4) * sector as u64, random(60 * sector as u64)][random(3) as usize];
                let data = vec![turn as u8; length as usize];
                let end = (offset + length).min(size);
                let busy = offset < end && table.iter().zip(&used).any(|(part, used)| {
                    let (first, last) = (offset / sector as u64, (end - 1) / sector as u64);
                    used.is_some() && first < part.first + part.sectors && part.first <= last
                });
                let result = write(&disk, &[], offset, &data);
                if busy {
                    assert_eq!(result, Err(table::Error::Busy), "{length} bytes at {offset}");
                    refused += 1;
                } else if offset < end {
                    assert_eq!(result, Ok((end - offset) as usize), "{length} bytes at {offset}");
                    model[offset as usize..end as usize].fill(turn as u8);
                    written += 1;
                }
                assert!(*disk.bytes.lock() == model, "{length} bytes at {offset} changed others");
            }
            assert!(refused > turns / 8 && written > turns / 8, "{refused} refused, {written} written");
        }
    }

    #[test]
    fn the_sectors_of_a_write_are_kept_only_while_it_lasts() {
        let disk = disk(512);
        let part = Extent { first: 200, sectors: 100, ..disk.extent() };
        let _open = Claim::disk(disk.extent()).unwrap();
        // One byte of the partition's last sector.
        let admitted = admit(&disk, &[], 299 * 512 + 7, 1).unwrap();
        for take in [Claim::mount, Claim::volume, Claim::swap, Claim::sole] {
            assert_eq!(take(part).unwrap_err(), Refused::Busy);
        }
        // Another write beside it, and the table: a write keeps nobody from that.
        assert!(admit(&disk, &[], 298 * 512, 1024).unwrap().is_some());
        assert!(!claims::in_use(part, disk.extent()) && !claims::partition_open_for_writing(disk.extent()));
        drop(admitted);
        drop(Claim::mount(part).unwrap());
        assert!(!Opening::allows(disk.fence(), 299, 1));
        // None of it is on the disk.
        assert!(admit(&disk, &[], 1000 * 512, 512).unwrap().is_none());
        assert!(admit(&disk, &[], 0, 0).unwrap().is_none());
    }

    #[test]
    fn what_is_kept_at_the_open_stays_so_when_the_table_no_longer_names_it() {
        let disk = disk(512);
        let kept = [Extent { first: 200, sectors: 100, ..disk.extent() }];
        assert_eq!(write(&disk, &kept, 199 * 512, &[0; 1024]), Err(table::Error::Busy));
        assert_eq!(write(&disk, &kept, 0, &[0; 512]), Ok(512));
        table::read_again(&disk).unwrap();
        assert!(table::known(&disk).unwrap().is_empty());
        assert_eq!(write(&disk, &kept, 299 * 512, &[0; 1]), Err(table::Error::Busy));
        assert_eq!(write(&disk, &kept, 300 * 512, &[0; 1]), Ok(1));
    }
}
