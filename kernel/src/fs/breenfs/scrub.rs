//! Read-only, address-ordered scrub of durable REF and DEAD allocations.
//!
//! The caller holds publication/reuse exclusion for each `step`, and supplies
//! the latest durable root and generation together. The cursor stores an
//! address and key bound; step resolves pointers and checksums from that root.
use super::{
    btree::{self, NodeStore},
    commit::DeviceStore,
    crc32c,
    format::{
        self, BlockPtr, InternalEntry, Key, LeafItemHeader, NodeHeader, Ref, BLOCK_SIZE, NODE_SIZE,
    },
};
use alloc::{collections::VecDeque, vec::Vec};
use core::cell::{Cell, RefCell};

/// The most data blocks one device request reads. More at once would hold up
/// the requests of others for longer than the scrub gains from it.
const RUN_BLOCKS: usize = 16;

/// When a scrub's next pass starts, and how much it reads: 50 MB/s in requests
/// of up to 64 KiB while the disk is otherwise idle, and one node at a time with
/// a long pause while others use it.
pub struct Pace {
    due_ns: u64,
    others: bool,
}
impl Pace {
    /// Decimal bytes per second.
    pub const LIMIT: u64 = 50_000_000;
    /// The pause that others get. A scrub learns of them after its next pass at
    /// the latest, and reads fast again once a whole pause goes by without them.
    pub const GIVE_WAY_NS: u64 = 4_000_000;
    /// How far behind its rate a scrub may be and still make up for it. Timer
    /// wakes are up to a tick late, which would otherwise come off the rate.
    pub const CATCH_UP_NS: u64 = 5_000_000;

    /// The disk counts as in use until a pause shows otherwise.
    pub fn new(now_ns: u64) -> Self {
        Self { due_ns: now_ns, others: true }
    }
    /// The next pass's budget for `Scrub::step`.
    pub fn budget(&self) -> usize {
        if self.others { NODE_SIZE } else { RUN_BLOCKS * BLOCK_SIZE }
    }
    /// When the next pass may start, after one of `bytes` bytes that ended at
    /// `now_ns`. `others` is whether anyone else used the disk since the pass
    /// before it.
    pub fn after(&mut self, now_ns: u64, bytes: usize, others: bool) -> u64 {
        self.others = others;
        self.due_ns = if others {
            now_ns.saturating_add(Self::GIVE_WAY_NS)
        } else {
            self.due_ns.max(now_ns.saturating_sub(Self::CATCH_UP_NS))
                + bytes as u64 * 1_000_000_000 / Self::LIMIT
        };
        self.due_ns
    }
}

// Keep a bounded navigation working set across batches of one durable generation.
// Uncached node reads and data reads consume the same raw-I/O budget.
struct BudgetStore<'a, S> {
    store: &'a S,
    nodes: RefCell<VecDeque<(u64, Vec<u8>)>>,
    used: Cell<usize>,
    reads: Cell<u64>,
    budget: usize,
    exhausted: Cell<bool>,
    refusal: Cell<Option<btree::Error>>,
}
/// Whether a read was refused before the device had it, as for lack of memory.
/// That says nothing about the bytes on disk.
fn refused(error: &btree::Error) -> bool {
    matches!(error, btree::Error::Read(failure)
        if failure.cause.pre_issue() || failure.cause == btree::ReadCause::Allocation)
}
impl<S> BudgetStore<'_, S> {
    fn left(&self) -> usize {
        self.budget - self.used.get()
    }
    fn charge(&self, bytes: usize) -> Result<(), btree::Error> {
        if bytes > self.left() {
            self.exhausted.set(true);
            return Err(btree::Error::Store);
        }
        self.used.set(self.used.get() + bytes);
        Ok(())
    }
    fn record_refusal<T>(&self, result: Result<T, btree::Error>) -> Result<T, btree::Error> {
        result.inspect_err(|error| {
            if refused(error) {
                self.refusal.set(Some(*error));
            }
        })
    }
    fn check_refusal(&self) -> Result<(), btree::Error> {
        self.refusal.get().map_or(Ok(()), Err)
    }
}
impl<S: Store> NodeStore for BudgetStore<'_, S> {
    fn get(&self, addr: u64) -> Result<Vec<u8>, btree::Error> {
        let mut nodes = self.nodes.borrow_mut();
        if let Some(i) = nodes.iter().position(|(a, _)| *a == addr) {
            let entry = nodes.remove(i).unwrap();
            let bytes = self.record_refusal(format::copied(&entry.1).map_err(btree::Error::from));
            nodes.push_back(entry);
            return bytes;
        }
        self.charge(NODE_SIZE)?;
        self.reads.set(self.reads.get() + 1);
        let bytes = self.record_refusal(self.store.get(addr))?;
        if nodes.len() == 16 {
            nodes.pop_front();
        }
        // The recent-node window is optional: a refused copy is not kept.
        if let Ok(copy) = format::copied(&bytes) {
            if nodes.try_reserve(1).is_ok() {
                nodes.push_back((addr, copy));
            }
        }
        Ok(bytes)
    }
    fn put(&mut self, _: u64, _: Vec<u8>) -> Result<(), btree::Error> {
        Err(btree::Error::Store)
    }
    fn alloc(&mut self) -> Result<u64, btree::Error> {
        Err(btree::Error::Store)
    }
}

/// Immutable device view. Navigation reads nodes through NodeStore; data reads
/// must likewise see durable bytes while the caller excludes publication/reuse.
/// Each call is one device request.
pub trait Store: NodeStore {
    fn data(&self, address: u64, blocks: usize) -> Result<Vec<u8>, btree::Error>;
}
impl Store for DeviceStore<'_> {
    fn data(&self, address: u64, blocks: usize) -> Result<Vec<u8>, btree::Error> {
        self.read_at(address, blocks * BLOCK_SIZE)
    }
}

/// Data blocks from the cursor on, charged to the budget and to be read as one:
/// the checksum that each must have.
struct Run {
    crcs: [u32; RUN_BLOCKS],
    blocks: usize,
}

/// What a search from the cursor found, as the walk treats it.
enum Next {
    End,
    Fault(Fault),
    /// An item that describes no allocation.
    Bad(Key, Kind),
    Journal(Key, u64),
    /// A node, without a REF when it is DEAD, and where it ends.
    Node(u64, Option<Ref>, u64),
    /// The first data block at or after the cursor, and its REF's start.
    Data(u64, u64, Ref),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Kind {
    Node,
    Data,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BadAddress {
    pub address: u64,
    pub kind: Kind,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Completion {
    pub generation: u64,
    pub errors: u64,
}

pub struct Scrub {
    address: u64,
    floor: Key,
    generation: u64,
    blocks: u64,
    reads: u64,
    // Data blocks below this are read one by one, so that a run the device
    // could not read, or that found no memory, names the blocks at fault.
    singly: u64,
    errors: u64,
    bad: Vec<BadAddress>,
    // The SPACE nodes among the errors, in order. Each can be met twice, on the
    // way to the items below it and at its own REF, and counts once.
    space: Vec<u64>,
    completion: Option<Completion>,
    nodes: VecDeque<(u64, Vec<u8>)>,
}
impl Default for Scrub {
    fn default() -> Self {
        Self::new()
    }
}
impl Scrub {
    pub fn new() -> Self {
        Self {
            address: 20,
            floor: key(0),
            generation: 0,
            blocks: 0,
            reads: 0,
            singly: 0,
            errors: 0,
            bad: Vec::new(),
            space: Vec::new(),
            completion: None,
            nodes: VecDeque::new(),
        }
    }
    pub fn blocks(&self) -> u64 {
        self.blocks
    }
    /// Device requests so far.
    pub fn reads(&self) -> u64 {
        self.reads
    }
    pub fn errors(&self) -> u64 {
        self.errors
    }
    pub fn bad(&self) -> &[BadAddress] {
        &self.bad
    }
    pub fn completion(&self) -> Option<Completion> {
        self.completion
    }
    fn record(&mut self, address: u64, kind: Kind) {
        self.errors = self.errors.saturating_add(1);
        // The count stays exact when the heap refuses a listed address.
        if self.bad.len() < 64 && self.bad.try_reserve(1).is_ok() {
            self.bad.push(BadAddress { address, kind });
        }
    }
    /// Record a corrupt SPACE node, unless it was met before. A heap that
    /// cannot remember it ends the pass, whose successor meets it again.
    fn record_space(&mut self, address: u64) -> Result<(), btree::Error> {
        if let Err(at) = self.space.binary_search(&address) {
            self.space.try_reserve(1).map_err(|_| btree::Error::allocation(address))?;
            self.space.insert(at, address);
            self.record(address, Kind::Node);
        }
        Ok(())
    }
    fn finish(&mut self, generation: u64) {
        self.completion = Some(Completion {
            generation,
            errors: self.errors,
        });
    }
    /// Bound raw reads, including navigation, to `budget` bytes. A node
    /// needs NODE_SIZE; cached navigation permits progress across small batches.
    /// Generation changes discard cached pointers before publication/reuse.
    pub fn step<S: Store>(
        &mut self,
        store: &S,
        root: BlockPtr,
        generation: u64,
        budget: usize,
    ) -> Result<usize, btree::Error> {
        if generation != self.generation {
            self.nodes.clear();
        }
        let limited = BudgetStore {
            store,
            nodes: RefCell::new(core::mem::take(&mut self.nodes)),
            used: Cell::new(0),
            reads: Cell::new(0),
            budget,
            exhausted: Cell::new(false),
            refusal: Cell::new(None),
        };
        let result = self.step_inner(&limited, root, generation);
        let used = limited.used.get();
        self.reads += limited.reads.get();
        self.nodes = limited.nodes.into_inner();
        result.map(|_| used)
    }
    fn step_inner<S: Store>(
        &mut self,
        store: &BudgetStore<'_, S>,
        root: BlockPtr,
        generation: u64,
    ) -> Result<(), btree::Error> {
        if self.completion.is_some() || store.budget == 0 {
            return Ok(());
        }
        if generation == 0 || generation < self.generation || root.generation > generation {
            return Err(btree::Error::InvalidNode);
        }
        self.generation = generation;
        let bytes = store.get(root.addr);
        store.check_refusal()?;
        if store.exhausted.get() {
            return Ok(());
        }
        let header = bytes
            .as_ref()
            .ok()
            .and_then(|b| verify_node(b, root, 2, None, generation).ok());
        let Some(header) = header else {
            self.record(root.addr, Kind::Node);
            self.finish(generation);
            return Ok(());
        };
        let reader = Reader {
            store,
            uuid: header.fs_uuid,
            generation,
        };
        let mut run = Run { crcs: [0; RUN_BLOCKS], blocks: 0 };
        // Nodes in the cache cost no budget, so only a read that does not fit ends
        // the pass.
        loop {
            let cursor = self.address + run.blocks as u64;
            // A new allocation may straddle the cursor after commits between
            // batches. Data REFs are at most 256 blocks; look back far enough
            // to rediscover that allocation without retaining its old REF.
            let lower = key(cursor.saturating_sub(255)).max(self.floor);
            let found = reader.next(root, lower, None, cursor);
            store.check_refusal()?;
            if store.exhausted.get() {
                break;
            }
            let next = classify(found, cursor, generation)?;
            // Anything but data right behind the run ends it.
            if run.blocks != 0 && !matches!(next, Next::Data(address, ..) if address == cursor) {
                self.verify(store, &mut run)?;
                continue;
            }
            match next {
                Next::End => {
                    self.finish(generation);
                    return Ok(());
                }
                Next::Fault(fault) => {
                    self.record_space(fault.address)?;
                    // No checksum can enumerate a corrupt SPACE subtree. Skip
                    // its key interval, but continue checking readable branches.
                    let Some(next) = fault.resume else {
                        self.finish(generation);
                        return Ok(());
                    };
                    self.floor = next;
                }
                Next::Bad(k, kind) => {
                    self.record(k.object, kind);
                    self.floor = successor(k);
                }
                // The journal region (BreenFS v2) holds no node or extent data:
                // each entry carries its own CRC, checked by recovery's scan.
                Next::Journal(k, end) => {
                    self.address = self.address.max(end);
                    self.floor = successor(k);
                }
                Next::Data(address, start, reference) => {
                    let limit = if address < self.singly { 1 } else { RUN_BLOCKS };
                    let crcs = &reference.crcs[(address - start) as usize..];
                    let blocks = crcs.len().min(limit - run.blocks).min(store.left() / BLOCK_SIZE);
                    if blocks == 0 {
                        break;
                    }
                    store.charge(blocks * BLOCK_SIZE)?;
                    if run.blocks == 0 {
                        self.address = address;
                    }
                    run.crcs[run.blocks..run.blocks + blocks].copy_from_slice(&crcs[..blocks]);
                    run.blocks += blocks;
                    if run.blocks == limit {
                        self.verify(store, &mut run)?;
                    }
                    if store.left() == 0 {
                        break;
                    }
                }
                Next::Node(address, reference, end) => {
                    let bytes = store.get(address);
                    store.check_refusal()?;
                    if store.exhausted.get() {
                        break;
                    }
                    let tree = reference.as_ref().map_or(1, |r| r.kind);
                    let good = bytes.is_ok_and(|bytes| {
                        let Ok(h) = NodeHeader::decode(&bytes) else {
                            return false;
                        };
                        let ptr = BlockPtr {
                            addr: address,
                            generation: reference
                                .as_ref()
                                .map_or(h.generation, |r| r.alloc_generation),
                            level: h.level,
                            csum: u32::from_le_bytes(bytes[8..12].try_into().unwrap()),
                        };
                        verify_node(&bytes, ptr, tree, Some(reader.uuid), generation).is_ok()
                    });
                    if !good && tree == 2 {
                        self.record_space(address)?;
                    } else if !good {
                        self.record(address, Kind::Node);
                    }
                    self.address = end;
                    self.blocks += 4;
                }
            }
        }
        self.verify(store, &mut run)
    }
    /// Read `run` and check it, which moves the cursor past it. A run of several
    /// blocks that cannot be read stays ahead of the cursor, to be read singly.
    fn verify<S: Store>(
        &mut self,
        store: &BudgetStore<'_, S>,
        run: &mut Run,
    ) -> Result<(), btree::Error> {
        let blocks = core::mem::take(&mut run.blocks);
        if blocks == 0 {
            return Ok(());
        }
        store.reads.set(store.reads.get() + 1);
        let bytes = match store.store.data(self.address, blocks) {
            Ok(bytes) if bytes.len() == blocks * BLOCK_SIZE => bytes,
            _ if blocks > 1 => {
                self.singly = self.address + blocks as u64;
                return Ok(());
            }
            Err(error) if refused(&error) => return Err(error),
            _ => Vec::new(),
        };
        for (i, &crc) in run.crcs[..blocks].iter().enumerate() {
            let block = bytes.get(i * BLOCK_SIZE..(i + 1) * BLOCK_SIZE);
            if block.is_none_or(|block| crc32c::checksum(block) != crc) {
                self.record(self.address + i as u64, Kind::Data);
            }
        }
        self.address += blocks as u64;
        self.blocks += blocks as u64;
        Ok(())
    }
}
fn classify(
    found: Result<Option<(Key, Vec<u8>, core::ops::Range<usize>)>, Fault>,
    cursor: u64,
    generation: u64,
) -> Result<Next, btree::Error> {
    let (k, node, value) = match found {
        Ok(Some(item)) => item,
        Ok(None) => return Ok(Next::End),
        Err(fault) => return Ok(Next::Fault(fault)),
    };
    let value = &node[value];
    let reference = if k.item_type == format::REF {
        match Ref::decode(value) {
            Ok(reference) => Some(reference),
            // A refused copy is not evidence about the bytes on disk.
            Err(format::Error::NoMemory) => return Err(btree::Error::allocation(k.object)),
            Err(_) => None,
        }
    } else {
        None
    };
    let length = k.offset;
    let valid = if k.item_type == format::DEAD {
        length == 4 && value.is_empty()
    } else {
        reference.as_ref().is_some_and(|r| {
            r.refcount != 0
                && r.alloc_generation != 0
                && r.alloc_generation <= generation
                && super::space::valid_shape(length, r.kind, r.refcount, r.crcs.len())
        })
    };
    let end = k.object.checked_add(length).filter(|_| valid);
    Ok(match (reference, end) {
        (reference, None) => {
            let data = reference.is_some_and(|r| r.kind == 3);
            Next::Bad(k, if data { Kind::Data } else { Kind::Node })
        }
        (Some(r), Some(end)) if r.kind == format::REF_KIND_JOURNAL => Next::Journal(k, end),
        (Some(r), Some(_)) if r.kind == 3 => Next::Data(cursor.max(k.object), k.object, r),
        (reference, Some(end)) => Next::Node(k.object, reference, end),
    })
}
fn key(object: u64) -> Key {
    Key {
        object,
        item_type: 0,
        offset: 0,
    }
}
fn successor(k: Key) -> Key {
    if k.offset != u64::MAX {
        Key {
            offset: k.offset + 1,
            ..k
        }
    } else if k.item_type != u8::MAX {
        Key {
            item_type: k.item_type + 1,
            offset: 0,
            ..k
        }
    } else {
        key(k.object.saturating_add(1))
    }
}
fn verify_node(
    bytes: &[u8],
    ptr: BlockPtr,
    tree: u8,
    uuid: Option<[u8; 16]>,
    generation: u64,
) -> Result<NodeHeader, btree::Error> {
    btree::decode_node(bytes, ptr)?;
    let h = NodeHeader::decode(bytes)?;
    if h.tree != tree || uuid.is_some_and(|id| h.fs_uuid != id) || h.generation > generation {
        return Err(btree::Error::InvalidNode);
    }
    Ok(h)
}
struct Fault {
    address: u64,
    resume: Option<Key>,
}
struct Reader<'a, S> {
    store: &'a S,
    uuid: [u8; 16],
    generation: u64,
}
impl<S: NodeStore> Reader<'_, S> {
    fn next(
        &self,
        ptr: BlockPtr,
        lower: Key,
        upper: Option<Key>,
        address: u64,
    ) -> Result<Option<(Key, Vec<u8>, core::ops::Range<usize>)>, Fault> {
        let load = || -> Result<_, btree::Error> {
            let bytes = self.store.get(ptr.addr)?;
            let h = verify_node(&bytes, ptr, 2, Some(self.uuid), self.generation)?;
            Ok((bytes, h))
        };
        let (bytes, h) = load().map_err(|_| Fault {
            address: ptr.addr,
            resume: upper,
        })?;
        for i in 0..usize::from(h.nitems) {
            if h.level == 0 {
                let at = 48 + i * 21;
                let item = LeafItemHeader::decode(&bytes[at..at + 21]).map_err(|_| Fault {
                    address: ptr.addr,
                    resume: upper,
                })?;
                let k = item.key;
                if k < lower || !matches!(k.item_type, format::REF | format::DEAD) {
                    continue;
                }
                if k.object
                    .checked_add(k.offset)
                    .is_some_and(|end| end <= address)
                {
                    continue;
                }
                // The node's own buffer carries the item: no copy to refuse.
                let at = usize::from(item.data_off);
                return Ok(Some((k, bytes, at..at + usize::from(item.data_len))));
            }
            let at = 48 + i * 37;
            let entry = InternalEntry::decode(&bytes[at..at + 37]).map_err(|_| Fault {
                address: ptr.addr,
                resume: upper,
            })?;
            let bound = if i + 1 < usize::from(h.nitems) {
                Some(Key::decode(&bytes[at + 37..at + 54]).map_err(|_| Fault {
                    address: ptr.addr,
                    resume: upper,
                })?)
            } else {
                upper
            };
            if bound.is_some_and(|k| k <= lower) {
                continue;
            }
            let child = BlockPtr {
                addr: entry.child_addr,
                generation: entry.child_generation,
                csum: entry.child_csum,
                level: h.level - 1,
            };
            if let Some(found) = self.next(child, lower, bound, address)? {
                return Ok(Some(found));
            }
        }
        Ok(None)
    }
}
