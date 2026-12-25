//! BreenFS v2 front end (docs/plans/breenfs-v2/design.md section 7): the
//! open generation's namespace changes held in memory ahead of the B-trees.
//!
//! With the front end on, a regular file's create, a closed file's last
//! unlink and the inode edits of the files the overlay holds update this
//! overlay and append their journal record; the B-tree edit is deferred to the
//! checkpoint, where the commit worker applies the deferred changes to its
//! preparation copy, in order, before anything else (vfs.rs
//! `prepare_attempt`). Lookups, attributes and readdir consult the overlay
//! first and fall back to the tree. Other mutations, and reads that are not
//! overlay-aware, first settle the front end: the deferred changes are applied
//! to the open view (vfs.rs `OpenFiles::front_materialize`).
//!
//! Each entry carries the epoch (open generation) that last set it. When a
//! generation installs, its changes are in the tree, so entries no later
//! epoch touched are dropped (`installed`).
use super::format::Inode;
use super::ordered::{NoMemory, OrderedMap};
use alloc::boxed::Box;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicBool, Ordering};

/// The front end's switch: on by default, for writable journalled mounts
/// (rig check 2, docs/plans/breenfs-v2/rig-check-2.md). The simulator turns
/// it off with `BREENFS_SIM_FRONT=0`.
pub static FEATURE: AtomicBool = AtomicBool::new(true);

pub fn enabled() -> bool {
    FEATURE.load(Ordering::Relaxed)
}

/// Overlay operations served and materializations, for the simulator.
pub mod counters {
    use core::sync::atomic::{AtomicU64, Ordering};
    pub static CREATES: AtomicU64 = AtomicU64::new(0);
    pub static UNLINKS: AtomicU64 = AtomicU64::new(0);
    pub static RENAMES: AtomicU64 = AtomicU64::new(0);
    /// Unlinks that cancelled their file's create in the open generation.
    pub static CANCELLED: AtomicU64 = AtomicU64::new(0);
    pub static INODE_EDITS: AtomicU64 = AtomicU64::new(0);
    /// Inode edits folded into their file's deferred create (design 7.3).
    pub static FOLDED_EDITS: AtomicU64 = AtomicU64::new(0);
    pub static MATERIALIZED: AtomicU64 = AtomicU64::new(0);
    pub static MATERIALIZED_CHANGES: AtomicU64 = AtomicU64::new(0);
    pub static APPLIED_CHANGES: AtomicU64 = AtomicU64::new(0);
    /// Create or unlink waits for a freeze with the deferred list full.
    pub static WAITS: AtomicU64 = AtomicU64::new(0);
    /// A frozen generation's list (design 6.1, land once): freezes that
    /// moved a non-empty list, checkpoint preparations that applied one,
    /// and foreground settles that applied one to the scratch fork, before
    /// N's install (`FROZEN_EARLY`, which the fork needs) or after it and
    /// before the replay's swap (`FROZEN_LANDING`, which N's next view
    /// holds already). `LANDING_WAITS`: settles that waited for the swap.
    pub static FROZEN_LISTS: AtomicU64 = AtomicU64::new(0);
    pub static CHECKPOINT_LISTS: AtomicU64 = AtomicU64::new(0);
    pub static FROZEN_EARLY: AtomicU64 = AtomicU64::new(0);
    pub static FROZEN_LANDING: AtomicU64 = AtomicU64::new(0);
    pub static LANDING_WAITS: AtomicU64 = AtomicU64::new(0);
    /// Tree nodes the front-end grants priced, and frozen generations' grant
    /// blocks released at their preparation (`settle_prepared`).
    pub static PRICED_NODES: AtomicU64 = AtomicU64::new(0);
    pub static SETTLED_BLOCKS: AtomicU64 = AtomicU64::new(0);
    /// Declines by cause: a lookup error, the grant, unlink's open, link or
    /// trim check, then admission's (`MountState::front_admits`): the mount
    /// failed, a D8 overlay, a second root, staging, a tagged tree.
    pub static DECLINES: [AtomicU64; 8] = [const { AtomicU64::new(0) }; 8];
    pub fn decline(cause: usize) {
        DECLINES[cause].fetch_add(1, Ordering::Relaxed);
    }
    /// The simulator: the time the front end's deferred changes spend
    /// encoding their journal records, by change (create, inode edit,
    /// remove, other), in the mutation-cost clock's nanoseconds.
    #[cfg(test)]
    pub static JOURNAL_NS: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    #[cfg(test)]
    pub static JOURNAL_N: [AtomicU64; 4] = [const { AtomicU64::new(0) }; 4];
    pub fn add(counter: &AtomicU64, n: u64) {
        counter.fetch_add(n, Ordering::Relaxed);
    }
}

/// The longest name key: an 8-byte directory number and a 255-byte name.
const KEY_MAX: usize = 8 + 255;

#[derive(Clone, Copy)]
struct Named {
    ino: Option<u64>,
    /// A present name's directory index (its DIR_INDEX key).
    index: u64,
    /// A present name's file type bits (`S_IFMT` of its inode's mode at the
    /// create), which no later edit changes, so readdir needs no inode.
    file_type: u32,
    epoch: u64,
}

#[derive(Clone, Copy)]
struct Stored {
    inode: Inode,
    epoch: u64,
    birth: Option<Birth>,
}

/// The deferred edits of one front-end-created file a cancellation can
/// replace; a file with more is not cancelled.
const BIRTH_EDITS: usize = 6;

/// Where a file the open generation's front end created sits in the
/// deferred list (design 7.2): its create's index and journal record
/// number, and the indices of its inode edits since. Valid while the list
/// keeps its indices: a freeze moves the list and a settle applies it, and
/// each bumps the overlay's stamp.
#[derive(Clone, Copy)]
pub struct Birth {
    pub create: usize,
    pub record: u64,
    edits: [usize; BIRTH_EDITS],
    count: usize,
    overflow: bool,
    stamp: u64,
}

impl Birth {
    /// The file's inode edits in the deferred list; no list when it has
    /// more than a cancellation tracks.
    pub fn edits(&self) -> Option<&[usize]> {
        (!self.overflow).then(|| &self.edits[..self.count])
    }
}

/// What the overlay says about a name.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Name {
    /// The overlay has no entry: the tree decides.
    Unknown,
    /// Removed since the tree's state.
    Absent,
    Present(u64),
}

#[derive(Default)]
pub struct Namespace {
    names: OrderedMap<Box<[u8]>, Named>,
    inodes: OrderedMap<u64, Stored>,
    /// Per tree tag, the next local inode number the overlay hands out; it
    /// leads the tree's own counter while deferred creates are not applied.
    next_inode: OrderedMap<u64, u64>,
    epoch: u64,
    /// A birth carries the stamp it was made under; a freeze or a settle
    /// moves the stamp on, which ends the births made before it.
    stamp: u64,
}

fn key(dir: u64, name: &[u8], out: &mut [u8; KEY_MAX]) -> usize {
    out[..8].copy_from_slice(&dir.to_be_bytes());
    out[8..8 + name.len()].copy_from_slice(name);
    8 + name.len()
}

impl Namespace {
    pub fn new(epoch: u64) -> Self {
        Self { epoch, ..Self::default() }
    }
    pub fn is_empty(&self) -> bool {
        self.names.is_empty() && self.inodes.is_empty()
    }
    pub fn len(&self) -> (usize, usize) {
        (self.names.len(), self.inodes.len())
    }
    pub fn name(&self, dir: u64, name: &[u8]) -> Name {
        if name.len() > 255 {
            return Name::Unknown;
        }
        let mut buf = [0u8; KEY_MAX];
        let n = key(dir, name, &mut buf);
        match self.names.get(&buf[..n]) {
            None => Name::Unknown,
            Some(Named { ino: None, .. }) => Name::Absent,
            Some(Named { ino: Some(ino), .. }) => Name::Present(*ino),
        }
    }
    pub fn inode(&self, ino: u64) -> Option<Inode> {
        self.inodes.get(&ino).map(|stored| stored.inode)
    }
    /// The inodes the overlay holds.
    pub fn inodes(&self) -> impl Iterator<Item = u64> + '_ {
        self.inodes.iter().map(|(&ino, _)| ino)
    }
    /// Room for `names` name entries and `inodes` inode entries, taken before
    /// an operation changes anything, so its updates cannot fail half way.
    pub fn reserve(&mut self, names: usize, inodes: usize) -> Result<(), NoMemory> {
        self.names.reserve_inserts(names)?;
        self.inodes.reserve_inserts(inodes)?;
        self.next_inode.reserve_inserts(1)
    }
    /// A name key, allocated before the operation changes anything.
    pub fn name_key(dir: u64, name: &[u8]) -> Result<Box<[u8]>, NoMemory> {
        let mut buf = [0u8; KEY_MAX];
        let n = key(dir, name, &mut buf);
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(n).map_err(|_| NoMemory)?;
        bytes.extend_from_slice(&buf[..n]);
        Ok(bytes.into_boxed_slice())
    }
    /// Set a name (reserved room and a key from `name_key`); `index` and
    /// `mode` are a present name's directory index and its inode's mode.
    pub fn set_name(&mut self, key: Box<[u8]>, ino: Option<u64>, index: u64, mode: u32) {
        let file_type = mode & 0o170000;
        // One search: an existing entry keeps its key and takes the value.
        self.names.insert_reserved(key, Named { ino, index, file_type, epoch: self.epoch });
    }
    /// Whether the overlay holds a name in `dir`, present or removed.
    pub fn names_in(&self, dir: u64) -> bool {
        self.span(dir).next().is_some()
    }
    /// The present names of `dir`: name, inode number, directory index and
    /// file type bits, in name order.
    pub fn entries(&self, dir: u64) -> impl Iterator<Item = (&[u8], u64, u64, u32)> + '_ {
        self.span(dir).filter_map(|(key, named)| {
            named.ino.map(|ino| (&key[8..], ino, named.index, named.file_type))
        })
    }
    fn span(&self, dir: u64) -> impl Iterator<Item = (&Box<[u8]>, &Named)> + '_ {
        use core::ops::Bound;
        let low = dir.to_be_bytes();
        let high = dir.checked_add(1).map(u64::to_be_bytes);
        let end = match &high {
            Some(high) => Bound::Excluded(&high[..]),
            None => Bound::Unbounded,
        };
        self.names.range::<[u8], _>((Bound::Included(&low[..]), end))
    }
    /// Set an inode (reserved room); an entry keeps its birth.
    pub fn set_inode(&mut self, ino: u64, inode: Inode) {
        if let Some(stored) = self.inodes.get_mut(&ino) {
            stored.inode = inode;
            stored.epoch = self.epoch;
            return;
        }
        self.inodes.insert_reserved(ino, Stored { inode, epoch: self.epoch, birth: None });
    }
    /// A file the front end creates (reserved room): its inode, and its
    /// create's index in the deferred list and journal record number.
    pub fn set_born(&mut self, ino: u64, inode: Inode, create: usize, record: u64) {
        let birth = Birth { create, record, edits: [0; BIRTH_EDITS], count: 0, overflow: false, stamp: self.stamp };
        self.inodes.insert_reserved(ino, Stored { inode, epoch: self.epoch, birth: Some(birth) });
    }
    /// An inode edit of `ino` at `index` of the deferred list.
    pub fn note_edit(&mut self, ino: u64, index: usize) {
        let stamp = self.stamp;
        let Some(birth) = self.inodes.get_mut(&ino).and_then(|stored| stored.birth.as_mut()) else { return };
        if birth.stamp != stamp {
            return;
        }
        if birth.count == BIRTH_EDITS {
            birth.overflow = true;
        } else {
            birth.edits[birth.count] = index;
            birth.count += 1;
        }
    }
    /// `ino`'s birth, if the deferred list still holds it at its indices.
    pub fn birth(&self, ino: u64) -> Option<Birth> {
        self.inodes.get(&ino)?.birth.filter(|birth| birth.stamp == self.stamp)
    }
    /// `ino`'s create was cancelled: it has no birth any more.
    pub fn end_birth(&mut self, ino: u64) {
        if let Some(stored) = self.inodes.get_mut(&ino) {
            stored.birth = None;
        }
    }
    /// The deferred list's indices move (a settle applies it): no birth
    /// may be cancelled any more.
    pub fn forget_births(&mut self) {
        self.stamp += 1;
    }
    /// The next local inode number of tree `tag`: the larger of the
    /// overlay's and the tree's. The overlay's leads while its creates are
    /// not applied; once a checkpoint applied them, a tree create can move
    /// the tree's past it.
    pub fn peek_inode(&self, tag: u64, tree: u64) -> u64 {
        self.next_inode.get(&tag).copied().map_or(tree, |next| next.max(tree))
    }
    /// Hand out `local` (from `peek_inode`); the room was reserved.
    pub fn take_inode(&mut self, tag: u64, local: u64) {
        self.next_inode.insert_reserved(tag, local + 1);
    }
    /// The open generation froze: later changes belong to `epoch`.
    pub fn advance(&mut self, epoch: u64) {
        self.epoch = epoch;
        self.stamp += 1;
    }
    /// Generation `epoch` installed: its changes are in the tree, so the
    /// entries no later generation set are dropped. The inode counters stay:
    /// a later generation's deferred creates may still lead the tree.
    pub fn installed(&mut self, epoch: u64) {
        self.names.retain(|_, named| named.epoch > epoch);
        self.inodes.retain(|_, stored| stored.epoch > epoch);
    }
    /// The open view holds the deferred changes: the overlay is emptied.
    pub fn clear(&mut self) {
        self.names.clear();
        self.inodes.clear();
        self.next_inode.clear();
        self.stamp += 1;
    }
}
