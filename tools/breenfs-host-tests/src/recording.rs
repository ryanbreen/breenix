//! Device oracle for breenfs-format section 3's writer rules.
// The BreenFS modules are this module's siblings: at the crate root here, and
// under `breenfs` in vfs-host-tests, whose root `format` is the VFS one.
use crate::block::{BlockDevice, BlockError};
use super::{
    btree::{self, NodeStore},
    crc32c,
    format::{
        self, BlockPtr, Extent, InternalEntry, LeafItemHeader, NodeHeader, Ref, Root, Superblock,
        BLOCK_SIZE, DEAD, EXTENT, NODE_SIZE, REF, ROOT,
    },
};
use alloc::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
    vec::Vec,
};
use core::cell::RefCell;
use spin::Mutex;

pub const SECTOR_SIZE: usize = 512;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Event {
    Write {
        sector: u64,
        bytes: [u8; SECTOR_SIZE],
    },
    Flush,
}

/// What the last commit walk verified, so the next walk of a large volume
/// does not verify unchanged nodes and data blocks again. A node's
/// checked header, its decoding and a leaf's item actions are reused only
/// while the node's current bytes equal the bytes they came from (a decoding
/// only for the same pointer, actions only for the same tree), so a reuse
/// returns exactly what checking or decoding would. A leaf's data checksums
/// are taken as still matching only when the previous walk verified that leaf
/// and no flush since has written one of the run's blocks into the durable
/// image. Nodes the last walk did not reach are dropped, so the memo stays one
/// commit's size.
#[derive(Default)]
struct Decoded {
    walk: u64,
    nodes: BTreeMap<u64, Memo>,
    // Durable blocks a flush wrote since the last walk.
    written: BTreeSet<u64>,
}
struct Memo {
    bytes: Vec<u8>,
    header: Option<NodeHeader>,
    node: Option<(BlockPtr, Arc<btree::Node>)>,
    // A leaf's actions for its tree, and the last walk that completed them.
    leaf: Option<(u8, Arc<Vec<Action>>, u64)>,
    walk: u64,
}
impl Memo {
    fn new(bytes: Vec<u8>, walk: u64) -> Self {
        Self { bytes, header: None, node: None, leaf: None, walk }
    }
}
impl Decoded {
    /// Node `addr`'s memo, emptied unless it came from exactly `bytes`.
    fn memo(&mut self, addr: u64, bytes: &[u8]) -> &mut Memo {
        let walk = self.walk;
        let memo = self.nodes.entry(addr).or_insert_with(|| Memo::new(Vec::new(), walk));
        // A walk reads one immutable image, so bytes compared earlier in
        // this walk (the root, on each leaf's search) are still equal.
        let compared = memo.walk == walk && memo.bytes.len() == bytes.len();
        if !compared && memo.bytes.as_slice() != bytes {
            *memo = Memo::new(bytes.to_vec(), walk);
        }
        memo.walk = walk;
        memo
    }
}

/// What one leaf item asks of the walk, in item order.
enum Action {
    /// A ROOT item's FS tree.
    Root(BlockPtr),
    /// A DEAD item's tree, rooted at the node it names.
    Dead(u64),
    /// An EXTENT item's physical allocation.
    Range(u64, u64),
    /// A data REF item's blocks and their checksums.
    Data(u64, Vec<u32>),
}

/// Decode a leaf's items into the walk's actions; malformed items fail here.
fn leaf_actions(bytes: &[u8], nitems: u16, tree: u8) -> Result<Vec<Action>, BlockError> {
    let mut actions = Vec::new();
    for i in 0..usize::from(nitems) {
        let lo = 48 + i * 21;
        let item = LeafItemHeader::decode(&bytes[lo..lo + 21]).map_err(|_| BlockError::IoError)?;
        let lo = usize::from(item.data_off);
        let value = bytes
            .get(lo..lo + usize::from(item.data_len))
            .ok_or(BlockError::IoError)?;
        match (tree, item.key.item_type) {
            (2, ROOT) => {
                let r = Root::decode(value).map_err(|_| BlockError::IoError)?;
                actions.push(Action::Root(r.root));
            }
            (2, DEAD) => actions.push(Action::Dead(item.key.object)),
            (1, EXTENT) => {
                let e = Extent::decode(value).map_err(|_| BlockError::IoError)?;
                if !(1..=256).contains(&e.phys_len)
                    || e.num_blocks == 0
                    || u64::from(e.extent_offset) + u64::from(e.num_blocks)
                        > u64::from(e.phys_len)
                {
                    return Err(BlockError::IoError);
                }
                // Refcounts own the physical allocation, including pieces
                // outside an extent's current logical slice.
                actions.push(Action::Range(e.phys_start, u64::from(e.phys_len)));
            }
            (2, REF) => {
                let r = Ref::decode(value).map_err(|_| BlockError::IoError)?;
                if r.kind == 3 {
                    if !(1..=256).contains(&item.key.offset)
                        || r.crcs.len() as u64 != item.key.offset
                    {
                        return Err(BlockError::IoError);
                    }
                    actions.push(Action::Data(item.key.object, r.crcs));
                }
            }
            _ => {}
        }
    }
    Ok(actions)
}

struct Image<'a> {
    bytes: &'a [u8],
    decoded: RefCell<&'a mut Decoded>,
}
impl<'a> Image<'a> {
    fn node(&self, addr: u64) -> Result<&'a [u8], btree::Error> {
        let start = usize::try_from(addr)
            .ok()
            .and_then(|a| a.checked_mul(BLOCK_SIZE))
            .ok_or(btree::Error::Store)?;
        let end = start.checked_add(NODE_SIZE).ok_or(btree::Error::Store)?;
        self.bytes.get(start..end).ok_or(btree::Error::Store)
    }
    /// Node `addr`'s bytes and its checked header.
    fn header(&self, addr: u64) -> Result<(&'a [u8], NodeHeader), BlockError> {
        let bytes = self.node(addr).map_err(|_| BlockError::IoError)?;
        let mut decoded = self.decoded.borrow_mut();
        let memo = decoded.memo(addr, bytes);
        if memo.header.is_none() {
            memo.header = Some(NodeHeader::decode(bytes).map_err(|_| BlockError::IoError)?);
        }
        Ok((bytes, memo.header.unwrap()))
    }
}
impl NodeStore for Image<'_> {
    fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
        self.node(addr).map(|b| b.to_vec())
    }
    fn read_node(&self, ptr: BlockPtr) -> Result<Arc<btree::Node>, btree::Error> {
        let bytes = self.node(ptr.addr)?;
        let mut decoded = self.decoded.borrow_mut();
        let memo = decoded.memo(ptr.addr, bytes);
        if let Some((cached, node)) = &memo.node {
            if *cached == ptr {
                return Ok(node.clone());
            }
        }
        let node = btree::decode_node(bytes, ptr)?;
        memo.node = Some((ptr, node.clone()));
        Ok(node)
    }
    fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> {
        Err(btree::Error::Store)
    }
    fn alloc(&mut self) -> Result<u64, btree::Error> {
        Err(btree::Error::Store)
    }
}

// Derive a commit's ownership by walking its encoded roots.
struct Walk<'a> {
    image: Image<'a>,
    sb: &'a Superblock,
    nodes: BTreeSet<u64>,
    live: Live,
}
impl Walk<'_> {
    fn range(&mut self, start: u64, length: u64) -> Result<(), BlockError> {
        let end = start.checked_add(length).ok_or(BlockError::IoError)?;
        if start < 20 || length == 0 || end > self.sb.total_blocks - 4 {
            return Err(BlockError::IoError);
        }
        for block in start..end {
            self.live.insert(block);
        }
        Ok(())
    }

    /// A leaf's items, in order, from its memoized actions.
    fn leaf(&mut self, addr: u64, bytes: &[u8], nitems: u16, tree: u8) -> Result<(), BlockError> {
        let (actions, verified, walk) = {
            let mut decoded = self.image.decoded.borrow_mut();
            let walk = decoded.walk;
            let memo = decoded.memo(addr, bytes);
            match &memo.leaf {
                Some((leaf_tree, actions, verified)) if *leaf_tree == tree => {
                    (actions.clone(), *verified + 1 == walk, walk)
                }
                _ => {
                    let actions = Arc::new(leaf_actions(bytes, nitems, tree)?);
                    memo.leaf = Some((tree, actions.clone(), 0));
                    (actions, false, walk)
                }
            }
        };
        for action in actions.iter() {
            match action {
                Action::Root(root) => self.tree(*root, *root, 1, self.sb.generation)?,
                Action::Dead(addr) => {
                    let (bytes, dead) = self.image.header(*addr)?;
                    let ptr = BlockPtr {
                        addr: *addr,
                        generation: dead.generation,
                        level: dead.level,
                        csum: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
                    };
                    self.tree(ptr, ptr, 1, self.sb.generation)?;
                }
                Action::Range(start, length) => self.range(*start, *length)?,
                Action::Data(start, crcs) => {
                    let end = *start + crcs.len() as u64;
                    self.range(*start, crcs.len() as u64)?;
                    let unchanged = verified
                        && self.image.decoded.borrow().written.range(*start..end).next().is_none();
                    if !unchanged {
                        for (i, expected) in crcs.iter().enumerate() {
                            let lo = (*start as usize + i) * BLOCK_SIZE;
                            if crc32c::checksum(&self.image.bytes[lo..lo + BLOCK_SIZE]) != *expected {
                                return Err(BlockError::IoError);
                            }
                        }
                    }
                }
            }
        }
        let mut decoded = self.image.decoded.borrow_mut();
        if let Some((_, _, verified)) = &mut decoded.memo(addr, bytes).leaf {
            *verified = walk;
        }
        Ok(())
    }

    fn tree(
        &mut self,
        root: BlockPtr,
        ptr: BlockPtr,
        tree: u8,
        limit: u64,
    ) -> Result<(), BlockError> {
        if ptr.level >= 8 || ptr.generation == 0 || ptr.generation > limit {
            return Err(BlockError::IoError);
        }
        self.range(ptr.addr, 4)?;
        let (bytes, h) = self.image.header(ptr.addr)?;
        if (h.addr, h.generation, h.level, h.tree, h.fs_uuid)
            != (ptr.addr, ptr.generation, ptr.level, tree, self.sb.fs_uuid)
            || ptr.csum != u32::from_le_bytes(bytes[8..12].try_into().unwrap())
        {
            return Err(BlockError::IoError);
        }
        if !self.nodes.insert(ptr.addr) {
            return Ok(());
        }
        let width = if h.level == 0 { 21 } else { 37 };
        if 48 + usize::from(h.nitems) * width > NODE_SIZE {
            return Err(BlockError::IoError);
        }
        if h.nitems == 0 {
            if h.level != 0 || ptr != root {
                return Err(BlockError::IoError);
            }
        } else {
            // Searching the leaf's first key from its tree root invokes the
            // kernel reader's node layout, key ordering and ancestor checks.
            let key = format::Key::decode(&bytes[48..65]).map_err(|_| BlockError::IoError)?;
            btree::search(&self.image, root, key).map_err(|_| BlockError::IoError)?;
        }
        if h.level == 0 {
            return self.leaf(ptr.addr, bytes, h.nitems, tree);
        }
        for i in 0..usize::from(h.nitems) {
            let lo = 48 + i * width;
            let child = InternalEntry::decode(&bytes[lo..lo + width])
                .map_err(|_| BlockError::IoError)?;
            self.tree(
                root,
                BlockPtr {
                    addr: child.child_addr,
                    generation: child.child_generation,
                    csum: child.child_csum,
                    level: h.level - 1,
                },
                tree,
                h.generation,
            )?;
        }
        Ok(())
    }
}

/// A commit's live blocks, one bit per volume block: a large volume holds
/// millions, which a per-block ordered set rebuilt per commit made slow.
#[derive(Clone)]
struct Live(Vec<u64>);
impl Live {
    fn new(blocks: u64) -> Self {
        Self(alloc::vec![0; blocks.div_ceil(64) as usize])
    }
    fn insert(&mut self, block: u64) {
        self.0[(block / 64) as usize] |= 1 << (block % 64);
    }
    fn contains(&self, block: &u64) -> bool {
        self.0.get((*block / 64) as usize).is_some_and(|word| word & (1 << (*block % 64)) != 0)
    }
}

#[derive(Clone)]
struct Commit {
    sb: Superblock,
    live: Live,
}
impl Commit {
    fn read(image: &[u8], sb: Superblock, decoded: &mut Decoded) -> Result<Self, BlockError> {
        decoded.walk += 1;
        let walk_id = decoded.walk;
        let mut walk = Walk {
            image: Image { bytes: image, decoded: RefCell::new(decoded) },
            sb: &sb,
            nodes: BTreeSet::new(),
            live: Live::new(sb.total_blocks),
        };
        let walked = walk.tree(sb.space_root, sb.space_root, 2, sb.generation);
        let live = walk.live;
        let decoded = walk.image.decoded.into_inner();
        decoded.nodes.retain(|_, memo| memo.walk == walk_id);
        decoded.written.clear();
        walked?;
        Ok(Self { live, sb })
    }
}

struct State {
    image: Vec<u8>,
    // Shared with crash-cut readers (`durable_shared`); a flush copies it
    // only while such a reader still holds it.
    durable: Arc<Vec<u8>>,
    decoded: Decoded,
    events: Vec<Event>,
    commits: BTreeMap<u64, Commit>,
    dirty: BTreeSet<u64>,
    touched_slots: BTreeSet<u64>,
    pending: BTreeMap<u64, Commit>,
    breach: Option<&'static str>,
}
impl State {
    fn write_sector(&mut self, sector: u64, bytes: [u8; SECTOR_SIZE]) {
        self.events.push(Event::Write { sector, bytes });
        let block = sector / (BLOCK_SIZE / SECTOR_SIZE) as u64;
        if self.commits.values().any(|c| c.live.contains(&block)) {
            self.fail("W1");
        }
        if self.slot(block).is_some() {
            if !self.dirty.is_empty() {
                self.fail("W2");
            }
        } else if self.pending.values().any(|c| c.live.contains(&block)) {
            self.fail("W2");
        }
        let lo = sector as usize * SECTOR_SIZE;
        self.image[lo..lo + SECTOR_SIZE].copy_from_slice(&bytes);
        if self.slot(block).is_some() {
            self.touched_slots.insert(block);
            self.pending.remove(&block);
            if let Some(sb) = self.superblock(block) {
                if sb.fs_uuid != self.commits.last_key_value().unwrap().1.sb.fs_uuid {
                    self.fail("W2");
                }
                // Trees and data must already exist in the pre-superblock
                // durable image, not just in the volatile device cache.
                let commit = Commit::read(&self.durable, sb, &mut self.decoded).unwrap_or_else(|_| self.fail("W2"));
                self.pending.insert(block, commit);
            }
        } else {
            self.dirty.insert(sector);
        }
    }

    fn healthy(&self) {
        if let Some(rule) = self.breach {
            panic!("{rule}: recording run already failed");
        }
    }
    fn fail(&mut self, rule: &'static str) -> ! {
        self.breach = Some(rule);
        panic!("{rule}: breenfs recording device writer-rule breach");
    }
    fn total(&self) -> u64 {
        self.image.len() as u64 / BLOCK_SIZE as u64
    }
    fn slot(&self, block: u64) -> Option<(u8, u8)> {
        if (16..20).contains(&block) {
            Some((0, (block - 16) as u8))
        } else if (self.total() - 4..self.total()).contains(&block) {
            Some((1, (block - (self.total() - 4)) as u8))
        } else {
            None
        }
    }
    fn superblock(&self, block: u64) -> Option<Superblock> {
        let (ring, slot) = self.slot(block)?;
        let lo = block as usize * BLOCK_SIZE;
        let bytes = &self.image[lo..lo + BLOCK_SIZE];
        if !format::valid_superblock_slot(bytes, self.total(), ring, slot) {
            return None;
        }
        let sb = Superblock::decode(bytes).ok()?;
        (sb.total_blocks == self.total()).then_some(sb)
    }
    fn keep(&mut self, commit: Commit) -> Result<(), BlockError> {
        if let Some(old) = self.commits.get(&commit.sb.generation) {
            let normalized = Superblock {
                ring: old.sb.ring,
                ..commit.sb.clone()
            };
            if normalized != old.sb {
                return Err(BlockError::IoError);
            }
        }
        self.commits.insert(commit.sb.generation, commit);
        while self.commits.len() > 2 {
            self.commits.pop_first();
        }
        Ok(())
    }
}

/// Synchronous 512-byte device with volatile writes and flush-delimited images.
/// Rule breaches panic and latch the run as failed; bounds errors return an I/O
/// result. Durability observers intentionally remain readable after a breach.
pub struct RecordingDevice {
    state: Mutex<State>,
}
impl RecordingDevice {
    /// The initial image is already durable (normally a breenfs-mkfs output).
    pub fn new(image: Vec<u8>) -> Result<Self, BlockError> {
        if image.len() % BLOCK_SIZE != 0 || image.len() / BLOCK_SIZE < 16384 {
            return Err(BlockError::IoError);
        }
        let mut state = State {
            durable: Arc::new(image.clone()),
            decoded: Decoded::default(),
            image,
            events: Vec::new(),
            commits: BTreeMap::new(),
            dirty: BTreeSet::new(),
            touched_slots: BTreeSet::new(),
            pending: BTreeMap::new(),
            breach: None,
        };
        let mut uuid = None;
        for block in (16..20).chain(state.total() - 4..state.total()) {
            if let Some(sb) = state.superblock(block) {
                if uuid.is_some_and(|id| id != sb.fs_uuid) {
                    return Err(BlockError::IoError);
                }
                uuid = Some(sb.fs_uuid);
                // This immutable byte image has no device read errors: failure
                // here means invalid contents, not transient storage I/O.
                if let Ok(commit) = Commit::read(&state.durable, sb, &mut state.decoded) {
                    state.keep(commit)?;
                }
            }
        }
        if state.commits.is_empty() {
            return Err(BlockError::IoError);
        }
        Ok(Self {
            state: Mutex::new(state),
        })
    }
    pub fn events(&self) -> Vec<Event> {
        self.state.lock().events.clone()
    }
    pub fn durable_image(&self) -> Vec<u8> {
        Vec::clone(&self.state.lock().durable)
    }
    /// The durable image without a copy. Drop it before the next flush, which
    /// otherwise copies the image to keep this one unchanged.
    pub fn durable_shared(&self) -> Arc<Vec<u8>> {
        self.state.lock().durable.clone()
    }
    pub fn durable_generations(&self) -> Vec<u64> {
        self.state.lock().commits.keys().copied().collect()
    }
}
impl BlockDevice for RecordingDevice {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let state = self.state.lock();
        state.healthy();
        if block >= state.image.len() as u64 / SECTOR_SIZE as u64 {
            return Err(BlockError::OutOfBounds);
        }
        if buf.len() < SECTOR_SIZE {
            return Err(BlockError::IoError);
        }
        let lo = block as usize * SECTOR_SIZE;
        buf[..SECTOR_SIZE].copy_from_slice(&state.image[lo..lo + SECTOR_SIZE]);
        Ok(())
    }
    fn write_block(&self, sector: u64, buf: &[u8]) -> Result<(), BlockError> {
        self.write_blocks(sector, 1, buf)
    }
    fn write_blocks(&self, start: u64, count: usize, buf: &[u8]) -> Result<(), BlockError> {
        let mut s = self.state.lock();
        s.healthy();
        if start
            .checked_add(count as u64)
            .is_none_or(|end| end > s.image.len() as u64 / SECTOR_SIZE as u64)
        {
            return Err(BlockError::OutOfBounds);
        }
        let len = count.checked_mul(SECTOR_SIZE).ok_or(BlockError::IoError)?;
        let buf = buf.get(..len).ok_or(BlockError::IoError)?;
        // One command can still leave any subset of its sectors on the media.
        for (i, bytes) in buf.chunks_exact(SECTOR_SIZE).enumerate() {
            s.write_sector(start + i as u64, bytes.try_into().unwrap());
        }
        Ok(())
    }
    fn max_single_write_bytes(&self) -> usize {
        BLOCK_SIZE
    }
    fn block_size(&self) -> usize {
        SECTOR_SIZE
    }
    fn num_blocks(&self) -> u64 {
        self.state.lock().image.len() as u64 / SECTOR_SIZE as u64
    }
    fn flush(&self) -> Result<(), BlockError> {
        let mut guard = self.state.lock();
        let s = &mut *guard;
        s.healthy();
        s.events.push(Event::Flush);
        // The mutex serializes writes and flushes through their completion.
        // Publish a commit only here, after the superblock's following flush.
        let pending = core::mem::take(&mut s.pending);
        for commit in pending.into_values() {
            s.keep(commit).unwrap_or_else(|_| s.fail("W2"));
        }
        let dirty = core::mem::take(&mut s.dirty);
        let slots = core::mem::take(&mut s.touched_slots);
        if dirty.is_empty() && slots.is_empty() {
            return Ok(());
        }
        let durable = Arc::make_mut(&mut s.durable);
        for sector in dirty {
            let lo = sector as usize * SECTOR_SIZE;
            durable[lo..lo + SECTOR_SIZE].copy_from_slice(&s.image[lo..lo + SECTOR_SIZE]);
            s.decoded.written.insert(sector / (BLOCK_SIZE / SECTOR_SIZE) as u64);
        }
        for block in slots {
            let lo = block as usize * BLOCK_SIZE;
            durable[lo..lo + BLOCK_SIZE].copy_from_slice(&s.image[lo..lo + BLOCK_SIZE]);
            s.decoded.written.insert(block);
        }
        Ok(())
    }
}

