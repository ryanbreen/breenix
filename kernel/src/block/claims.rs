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
//! BreenFS decides which of its mounts may share a device, so their claims do
//! not exclude each other. A filesystem that mount(2) reads from any disk is
//! the only one on its sectors: its claim excludes every other, from before its
//! first read until its device is given back. Two mounts of one disk that come
//! at once so make one filesystem, whichever of their names the sectors have.
//! Writers do not exclude writers, as open(2) has no rule against two.
//!
//! A swap area claims its sectors against a mount, a writer, and another swap
//! area. So does a loop device whose blocks are about to be others of its file.
//! An open of a loop device for writing keeps only these two away until its
//! first write, since mount(8) has the device open while it mounts it.
//!
//! An open for writing with O_EXCL is the only use of its sectors: no mount,
//! swap area, or writer has any of them until it closes. So what mkfs(8) finds
//! on a disk is what it replaces.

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
    /// The one filesystem there.
    Volume,
    Writer,
    /// An open for writing with O_EXCL.
    Sole,
    /// A loop device that is open for writing.
    Open,
    Swap,
    Move,
}

impl Role {
    fn mounted(self) -> bool {
        matches!(self, Self::Mount | Self::Volume)
    }

    fn writes(self) -> bool {
        matches!(self, Self::Writer | Self::Sole)
    }
}

fn excludes((held, by): &(Extent, Role), extent: &Extent, role: Role) -> bool {
    let share = match (*by, role) {
        (Role::Mount, Role::Mount) | (Role::Writer, Role::Writer) => true,
        // A move is short, and what is opened then sees the blocks after it.
        (Role::Open, by) => !matches!(by, Role::Swap | Role::Move),
        (by, Role::Open) => by != Role::Swap,
        _ => false,
    };
    !share && held.overlaps(extent)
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

    /// The claim of the only filesystem on these sectors.
    pub fn volume(extent: Extent) -> Result<Self, Refused> {
        Self::take(extent, Role::Volume)
    }

    pub fn writer(extent: Extent) -> Result<Self, Refused> {
        Self::take(extent, Role::Writer)
    }

    pub fn sole(extent: Extent) -> Result<Self, Refused> {
        Self::take(extent, Role::Sole)
    }

    /// Refused by a swap area alone.
    pub fn open(extent: Extent) -> Result<Self, Refused> {
        Self::take(extent, Role::Open)
    }

    /// The claim of a device whose blocks are about to move. The caller itself
    /// can have `own` claims on all of it, by an open for writing.
    pub fn moving(extent: Extent, own: usize) -> Result<Self, Refused> {
        let mut claims = CLAIMS.lock();
        let used = claims.iter().filter(|claim| excludes(claim, &extent, Role::Move)).count();
        let mine = claims.iter().filter(|claim| matches!(claim, (all, Role::Writer | Role::Sole | Role::Open) if *all == extent)).count().min(own);
        if used > mine {
            return Err(Refused::Busy);
        }
        Self::put(&mut claims, extent, Role::Move)
    }

    pub fn swap(extent: Extent) -> Result<Self, Refused> {
        Self::take(extent, Role::Swap)
    }

    fn take(extent: Extent, role: Role) -> Result<Self, Refused> {
        let mut claims = CLAIMS.lock();
        if claims.iter().any(|claim| excludes(claim, &extent, role)) {
            return Err(Refused::Busy);
        }
        Self::put(&mut claims, extent, role)
    }

    fn put(claims: &mut Vec<(Extent, Role)>, extent: Extent, role: Role) -> Result<Self, Refused> {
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

/// What mount(2) finds on a device: a filesystem that is mounted, or the
/// sectors for one, claimed.
#[derive(Debug, PartialEq, Eq)]
pub enum Found<M, C> {
    Mounted(M),
    Claimed(C),
}

/// Look for the filesystem that is mounted on a device, and claim the sectors
/// for one if there is none. The claim excludes that of another mount(2), which
/// has it until its filesystem is found by `look` and for as long as that is
/// mounted. So nothing can come between the two here. If the claim is refused,
/// another mount(2) may have ended since the look.
pub fn look_or_claim<M, C, E>(
    look: impl Fn() -> Result<Option<M>, E>,
    claim: impl FnOnce() -> Result<C, E>,
) -> Result<Found<M, C>, E> {
    if let Some(mounted) = look()? {
        return Ok(Found::Mounted(mounted));
    }
    match claim() {
        Ok(claimed) => Ok(Found::Claimed(claimed)),
        Err(refused) => look()?.map(Found::Mounted).ok_or(refused),
    }
}

/// Whether a filesystem is mounted from any of these sectors.
pub fn mounted(extent: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| role.mounted() && held.overlaps(&extent))
}

/// Whether any of these sectors are in a swap area.
pub fn swap_on(extent: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| *role == Role::Swap && held.overlaps(&extent))
}

/// Whether an open for writing with O_EXCL has any of these sectors.
pub fn sole(extent: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| *role == Role::Sole && held.overlaps(&extent))
}

/// Whether anything has any of these sectors but an open that has written nothing.
pub fn held(extent: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| *role != Role::Open && held.overlaps(&extent))
}

/// Whether a mount, a swap area, or an open for writing claims any of these sectors of the
/// disk covered by `whole`. A writer of the whole disk does not count: it is
/// the one changing the table, as for `partition_open_for_writing`.
pub fn in_use(extent: Extent, whole: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| {
        held.overlaps(&extent) && *role != Role::Open && !(role.writes() && *held == whole)
    })
}

/// Whether a partition of the disk covered by `whole` is open for writing. A
/// writer of the whole disk does not count: it is the one changing the table.
pub fn partition_open_for_writing(whole: Extent) -> bool {
    CLAIMS.lock().iter().any(|(held, role)| role.writes() && *held != whole && held.disk == whole.disk)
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

    /// Two mkfs(8) at once, and one beside every other use of the disk.
    #[test]
    fn an_exclusive_writer_is_the_only_use_of_its_sectors() {
        const DISK: usize = 0xc1a1_0008;
        let (whole, one, two) = (at(DISK, 0, 1000), at(DISK, 100, 100), at(DISK, 200, 100));
        let takes = [Claim::sole, Claim::writer, Claim::mount, Claim::volume, Claim::swap];
        for take in takes {
            for (first, second) in [(one, one), (one, whole), (whole, one)] {
                let used = take(first).unwrap();
                assert_eq!(Claim::sole(second).unwrap_err(), Refused::Busy);
                assert!(held(second));
                drop(used);
                let sole = Claim::sole(first).unwrap();
                assert_eq!(take(second).unwrap_err(), Refused::Busy);
                drop(sole);
            }
        }
        let own = Claim::sole(one).unwrap();
        assert!(super::sole(whole) && !super::sole(two));
        drop(Claim::sole(two).unwrap());
        // As for any writer, the table of the disk is not read again meanwhile, but by itself.
        assert!(partition_open_for_writing(whole) && in_use(one, whole));
        drop(own);
        let _open = Claim::open(whole).unwrap();
        assert!(!held(whole));
        let _own = Claim::sole(whole).unwrap();
        assert!(!partition_open_for_writing(whole) && !in_use(one, whole));
        drop(Claim::moving(whole, 2).unwrap());
        assert_eq!(Claim::moving(whole, 1).unwrap_err(), Refused::Busy);
    }

    /// Two mount(2) calls for one disk, by the names of a partition and of the
    /// whole disk, in each order of their steps.
    #[test]
    fn two_mounts_at_once_make_one_filesystem() {
        const DISK: usize = 0xc1a1_0006;
        let (whole, one, two) = (at(DISK, 0, 1000), at(DISK, 100, 100), at(DISK, 200, 100));
        let nothing = || Ok::<Option<u32>, Refused>(None);
        for (first, second) in [(one, one), (one, whole), (whole, one)] {
            // Both have looked before either has claimed.
            let mine = look_or_claim(nothing, || Claim::volume(first)).unwrap();
            assert_eq!(look_or_claim(nothing, || Claim::volume(second)).unwrap_err(), Refused::Busy);
            // The first is mounted between the look and the claim of the second.
            let looks = core::cell::Cell::new(0);
            let look = || {
                looks.set(looks.get() + 1);
                Ok((looks.get() == 2).then_some(7))
            };
            assert!(matches!(look_or_claim(look, || Claim::volume(second)), Ok(Found::Mounted(7))));
            for take in [Claim::mount, Claim::writer, Claim::swap] {
                assert_eq!(take(second).unwrap_err(), Refused::Busy);
            }
            assert!(mounted(second));
            assert_eq!(Claim::volume(two).is_ok(), first == one);
            drop(mine);
            drop(Claim::volume(second).unwrap());
        }
        // Nor beside BreenFS, which shares its disk with itself alone.
        let _mount = Claim::mount(one).unwrap();
        assert_eq!(Claim::volume(whole).unwrap_err(), Refused::Busy);
    }

    #[test]
    fn a_device_moves_only_when_no_other_uses_it() {
        const DISK: usize = 0xc1a1_0007;
        let (whole, one) = (at(DISK, 0, u64::MAX), at(DISK, 100, 100));
        for take in [Claim::writer, Claim::mount, Claim::volume, Claim::swap] {
            let used = take(one).unwrap();
            for own in [0, 1] {
                assert_eq!(Claim::moving(whole, own).unwrap_err(), Refused::Busy);
            }
            drop(used);
        }
        // Opens for writing keep it in place, and no mount or writer away.
        let mine = Claim::open(whole).unwrap();
        assert_eq!(Claim::moving(whole, 0).unwrap_err(), Refused::Busy);
        drop(Claim::moving(whole, 1).unwrap());
        let other = Claim::open(whole).unwrap();
        assert_eq!(Claim::moving(whole, 1).unwrap_err(), Refused::Busy);
        for take in [Claim::writer, Claim::mount, Claim::volume] {
            drop(take(whole).unwrap());
        }
        assert_eq!(Claim::swap(whole).unwrap_err(), Refused::Busy);
        assert!(!in_use(one, whole));
        drop((mine, other));
        let swap = Claim::swap(whole).unwrap();
        assert_eq!(Claim::open(whole).unwrap_err(), Refused::Busy);
        drop(swap);
        // The caller's own open that has written, and another one.
        let mine = Claim::writer(whole).unwrap();
        assert_eq!(Claim::moving(whole, 0).unwrap_err(), Refused::Busy);
        let other = Claim::writer(whole).unwrap();
        assert_eq!(Claim::moving(whole, 1).unwrap_err(), Refused::Busy);
        drop(other);
        let moving = Claim::moving(whole, 1).unwrap();
        for take in [Claim::writer, Claim::mount, Claim::volume, Claim::swap] {
            assert_eq!(take(one).unwrap_err(), Refused::Busy);
        }
        drop((moving, mine));
        drop(Claim::writer(one).unwrap());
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
