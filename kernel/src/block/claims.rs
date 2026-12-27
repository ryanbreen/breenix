//! Who is using which sectors of which disk: the mounted filesystems, and the
//! device nodes open for writing.
//!
//! A filesystem mounted from a disk or a partition claims its sectors for as
//! long as it holds the device. A device node open for writing claims its own.
//! The two exclude each other where their sectors overlap: while a partition is
//! mounted, neither it, its whole disk, nor a partition that shares a sector
//! with it opens for writing, and while one is open for writing, none that
//! shares a sector with it is mounted. A partition beside a mounted one opens.
//! open(2) and mount(2) both report the refusal as EBUSY. An open for reading
//! makes no claim.
//!
//! Mounts do not exclude mounts (BreenFS decides which of its mounts may share
//! a device), and writers do not exclude writers, as open(2) has no rule
//! against two.
//!
//! A swap area claims its sectors against a mount, a writer, and another swap
//! area.

use crate::block::BlockDevice;
use crate::irq_safe_mutex::IrqSafeMutex;
use alloc::boxed::Box;
use alloc::vec::Vec;

/// A run of sectors of one disk. `disk` is the whole disk's
/// `BlockDevice::identity`, whichever partition the device covers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Extent {
    pub disk: usize,
    pub first: u64,
    pub sectors: u64,
}

impl Extent {
    pub fn overlaps(&self, other: &Self) -> bool {
        self.disk == other.disk
            && self.first < other.first.saturating_add(other.sectors)
            && other.first < self.first.saturating_add(self.sectors)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Role {
    Mount,
    Writer,
    Swap,
}

fn excludes((held, by): &(Extent, Role), extent: &Extent, role: Role) -> bool {
    (*by != role || role == Role::Swap) && held.overlaps(extent)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    Busy,
    NoMemory,
}

// Interrupts stay off while it is held: a claim drops wherever the last
// descriptor or mount does.
static CLAIMS: IrqSafeMutex<Vec<(Extent, Role)>> = IrqSafeMutex::new(Vec::new());

/// One claim, given up when it is dropped. The drop takes only the registry's
/// lock and frees no memory, so a descriptor may close under PROCESS_MANAGER.
#[derive(Debug)]
pub struct Claim {
    extent: Extent,
    role: Role,
}

impl Claim {
    pub fn mount(extent: Extent) -> Result<Self, Refused> {
        Self::take(extent, Role::Mount)
    }

    pub fn writer(extent: Extent) -> Result<Self, Refused> {
        Self::take(extent, Role::Writer)
    }

    pub fn swap(extent: Extent) -> Result<Self, Refused> {
        Self::take(extent, Role::Swap)
    }

    fn take(extent: Extent, role: Role) -> Result<Self, Refused> {
        let mut claims = CLAIMS.lock();
        if claims.iter().any(|claim| excludes(claim, &extent, role)) {
            return Err(Refused::Busy);
        }
        claims.try_reserve(1).map_err(|_| Refused::NoMemory)?;
        claims.push((extent, role));
        Ok(Self { extent, role })
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut claims = CLAIMS.lock();
        if let Some(index) = claims.iter().position(|held| *held == (self.extent, self.role)) {
            claims.swap_remove(index);
        }
    }
}

/// Claim the sectors as a mount of them does, until shutdown.
pub fn keep(extent: Extent) -> Result<(), Refused> {
    Claim::mount(extent).map(core::mem::forget)
}

/// Find a device and claim its sectors. Between the two, BLKRRPART may give the
/// device's node other sectors, so it is found again once it is claimed, and the
/// claim stands only when it is of the sectors found then.
pub fn find_claimed(
    find: impl Fn() -> Option<Box<dyn BlockDevice>>,
    take: fn(Extent) -> Result<Claim, Refused>,
) -> Result<Option<(Box<dyn BlockDevice>, Claim)>, Refused> {
    let Some(mut device) = find() else { return Ok(None) };
    loop {
        let claim = take(device.extent())?;
        let Some(again) = find() else { return Ok(None) };
        if again.extent() == claim.extent {
            return Ok(Some((again, claim)));
        }
        device = again;
    }
}

/// Whether a filesystem is mounted from any of these sectors.
pub fn mounted(extent: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| *role == Role::Mount && held.overlaps(&extent))
}

/// Whether any of these sectors are in a swap area.
pub fn swap_on(extent: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| *role == Role::Swap && held.overlaps(&extent))
}

/// Whether a mount, a swap area, or an open for writing claims any of these sectors of the
/// disk covered by `whole`. A writer of the whole disk does not count: it is
/// the one changing the table, as for `partition_open_for_writing`.
pub fn in_use(extent: Extent, whole: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| held.overlaps(&extent) && !(*role == Role::Writer && *held == whole))
}

/// Whether a partition of the disk covered by `whole` is open for writing. A
/// writer of the whole disk does not count: it is the one changing the table.
pub fn partition_open_for_writing(whole: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| *role == Role::Writer && *held != whole && held.disk == whole.disk)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Each test has a disk of its own: the registry is shared.
    fn at(disk: usize, first: u64, sectors: u64) -> Extent {
        Extent { disk, first, sectors }
    }

    #[test]
    fn a_mount_and_a_writer_exclude_each_other_where_their_sectors_overlap() {
        const DISK: usize = 0xc1a1_0001;
        let (whole, one, two) = (at(DISK, 0, 1000), at(DISK, 100, 100), at(DISK, 200, 100));
        // A table read with BLKPG can name parts of a partition.
        let (first, last) = (at(DISK, 50, 51), at(DISK, 199, 1));
        let beside = [two, at(DISK, 0, 100), at(DISK + 1, 100, 100)];
        let mount = Claim::mount(one).unwrap();
        for extent in [one, whole, first, last] {
            assert_eq!(Claim::writer(extent).unwrap_err(), Refused::Busy, "{extent:?}");
            assert!(mounted(extent), "{extent:?}");
        }
        for extent in beside {
            assert!(!mounted(extent), "{extent:?}");
            drop(Claim::writer(extent).unwrap());
        }
        drop(mount);
        assert!(!mounted(whole));
        let writer = Claim::writer(one).unwrap();
        for extent in [one, whole, first, last] {
            assert_eq!(Claim::mount(extent).unwrap_err(), Refused::Busy, "{extent:?}");
        }
        for extent in beside {
            drop(Claim::mount(extent).unwrap());
        }
        drop(writer);
        drop(Claim::mount(one).unwrap());
    }

    #[test]
    fn a_writer_refuses_a_mount_until_its_last_claim_goes() {
        const DISK: usize = 0xc1a1_0003;
        let (whole, one) = (at(DISK, 0, 1000), at(DISK, 100, 100));
        let first = Claim::writer(whole).unwrap();
        let second = Claim::writer(whole).unwrap();
        assert_eq!(Claim::mount(one).unwrap_err(), Refused::Busy);
        drop(first);
        assert_eq!(Claim::mount(one).unwrap_err(), Refused::Busy);
        drop(second);
        let mount = Claim::mount(one).unwrap();
        // Two mounts may share a device. BreenFS decides which do.
        drop(Claim::mount(one).unwrap());
        assert!(mounted(one), "one mount's end released the other's claim");
        drop(mount);
    }

    #[test]
    fn a_swap_area_excludes_every_other_use_of_its_own_sectors() {
        const DISK: usize = 0xc1a1_0005;
        let (whole, one, two) = (at(DISK, 0, 1000), at(DISK, 100, 100), at(DISK, 200, 100));
        let swap = Claim::swap(one).unwrap();
        for extent in [one, whole] {
            for take in [Claim::mount, Claim::writer, Claim::swap] {
                assert_eq!(take(extent).unwrap_err(), Refused::Busy, "{extent:?}");
            }
            assert!(swap_on(extent), "{extent:?}");
        }
        // A swap partition sits beside the partitions the system mounts.
        assert!(!swap_on(two));
        let mount = Claim::mount(two).unwrap();
        drop(swap);
        assert!(!swap_on(whole));
        drop(Claim::swap(one).unwrap());
        assert_eq!(Claim::swap(two).unwrap_err(), Refused::Busy);
        assert_eq!(Claim::swap(whole).unwrap_err(), Refused::Busy);
        drop(mount);
        let writer = Claim::writer(whole).unwrap();
        assert_eq!(Claim::swap(one).unwrap_err(), Refused::Busy);
        drop(writer);
    }

    #[test]
    fn only_a_partition_writer_stops_the_table_being_read_again() {
        const DISK: usize = 0xc1a1_0004;
        let whole = at(DISK, 0, 1000);
        let _disk = Claim::writer(whole).unwrap();
        assert!(!partition_open_for_writing(whole));
        let _part = Claim::writer(at(DISK, 100, 100)).unwrap();
        assert!(partition_open_for_writing(whole));
    }
}
