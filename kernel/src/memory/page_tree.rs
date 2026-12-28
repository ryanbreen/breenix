//! The page cache's radix tree (E3 plan, section 4.3).
//!
//! A digital search tree on the page index (Fredkin 1960; Knuth, TAOCP vol. 3,
//! section 6.3). Each node has 64 slots and consumes 6 bits of the index per
//! level, so a u64 index needs at most 11 levels. The height grows and shrinks
//! with the largest index present.
//!
//! Insertion takes nodes only from a [`NodeList`] the caller reserved before
//! taking the tree's lock, and checks that the reservation covers it before it
//! changes the tree. Removal does not allocate: emptied nodes go onto a list the
//! caller returns to its node source after releasing the lock.
//!
//! The module has no kernel dependency. The kernel supplies the lock and the
//! node source (E1's slab cache from E3-6).

use core::marker::PhantomData;
use core::ptr::{self, NonNull};

/// Index bits each level consumes.
pub const SLOT_BITS: u32 = 6;
/// Slots per node.
pub const SLOTS: usize = 1 << SLOT_BITS;
/// The height that covers the full u64 index range.
pub const MAX_HEIGHT: u32 = 11;
/// Number of tags.
pub const TAGS: usize = 2;

/// The word of a slot that holds nothing, and of the root of an empty tree.
/// [`Node::EMPTY`] fills a new node with it.
const EMPTY_WORD: u64 = 0;

/// A mark on a page's entry. Each node repeats the marks below it, one bit
/// for a slot, so a search for marked pages enters only subtrees that have one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tag {
    Dirty,
    Writeback,
}

/// What a store puts at an index, as one word: a page's frame number shifted
/// left by one with bit 0 set, or [`HOLE_WORD`]. Neither is [`EMPTY_WORD`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Entry(u64);

/// Bit 0 of an entry word that names a page.
const PAGE_BIT: u64 = 1;
/// The entry word of a hole.
const HOLE_WORD: u64 = 2;

/// What the tree holds at an index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Absent,
    /// The page in frame `pfn`.
    Page { pfn: u64 },
    /// A page of the file with no bytes stored: it reads as 00.
    Hole,
}

impl Entry {
    /// The entry of the page in frame `pfn`, or `None` for a number that does
    /// not fit in 63 bits.
    pub const fn page(pfn: u64) -> Option<Entry> {
        if pfn > u64::MAX >> 1 {
            return None;
        }
        Some(Entry(pfn << 1 | PAGE_BIT))
    }

    pub const fn hole() -> Entry {
        Entry(HOLE_WORD)
    }

    pub const fn slot(self) -> Slot {
        if self.0 & PAGE_BIT != 0 {
            Slot::Page { pfn: self.0 >> 1 }
        } else if self.0 == EMPTY_WORD {
            Slot::Absent
        } else {
            Slot::Hole
        }
    }
}

/// A tree node: 64 entry words, an occupancy bitmap and one bitmap per tag.
#[repr(C, align(64))]
pub struct Node {
    slots: [u64; SLOTS],
    present: u64,
    tags: [u64; TAGS],
}

impl Node {
    const EMPTY: Node = Node {
        slots: [EMPTY_WORD; SLOTS],
        present: 0,
        tags: [0; TAGS],
    };
}

/// Where tree nodes come from. A [`NodeList`] and a [`PageTree`] are bound to
/// one source type, so a node can only go back to a source of the type that
/// allocated it.
///
/// # Safety
///
/// `alloc_node` returns memory valid for reads and writes of one `Node`, owned
/// by the caller until it is passed back to `free_node`. The instances of the
/// implementing type share one allocator: `free_node` on any instance
/// accepts a node from `alloc_node` on any instance of the same type. A type
/// whose instances own separate storage does not meet this.
pub unsafe trait NodeSource {
    fn alloc_node(&mut self) -> Option<NonNull<Node>>;
    /// # Safety
    ///
    /// `node` came from `alloc_node` on an instance of this type and is no
    /// longer referenced.
    unsafe fn free_node(&mut self, node: NonNull<Node>);
}

/// A list of nodes from sources of type `S`, threaded through their first
/// slot. It needs no capacity, so a removal records what it frees without
/// allocating.
pub struct NodeList<S> {
    head: Option<NonNull<Node>>,
    len: usize,
    source: PhantomData<fn() -> S>,
}

/// A reservation failed: the source refused a node. The reservation it was
/// filling is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReserveError;

impl<S: NodeSource> NodeList<S> {
    pub const fn new() -> NodeList<S> {
        NodeList {
            head: None,
            len: 0,
            source: PhantomData,
        }
    }

    pub const fn len(&self) -> usize {
        self.len
    }

    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Take `count` more nodes from `source`. On failure the nodes this call
    /// took go back to the source and the list is as it was.
    pub fn fill_from(&mut self, source: &mut S, count: usize) -> Result<(), ReserveError> {
        let mut taken = NodeList::new();
        for _ in 0..count {
            match source.alloc_node() {
                Some(node) => taken.put(node),
                None => {
                    taken.release(source);
                    return Err(ReserveError);
                }
            }
        }
        while let Some(node) = taken.get() {
            self.put(node);
        }
        Ok(())
    }

    /// Move `count` nodes of `other` to this list, or all it has if fewer.
    pub fn take_from(&mut self, other: &mut NodeList<S>, count: usize) {
        for _ in 0..count {
            let Some(node) = other.get() else { return };
            self.put(node);
        }
    }

    /// Return the list's nodes to `source`.
    pub fn release(&mut self, source: &mut S) {
        while let Some(node) = self.get() {
            // SAFETY: the nodes on a `NodeList<S>` came from `alloc_node` on
            // an instance of `S` (through `fill_from`, or through a
            // `PageTree<S>` that took them from such a list), which the trait
            // contract lets any instance of `S` free; only the list refers to
            // them.
            unsafe { source.free_node(node) };
        }
    }

    fn put(&mut self, node: NonNull<Node>) {
        let next = self.head.map_or(0, |n| n.as_ptr() as u64);
        // SAFETY: the node is valid for writes and owned by this list.
        unsafe { ptr::addr_of_mut!((*node.as_ptr()).slots[0]).write(next) };
        self.head = Some(node);
        self.len += 1;
    }

    fn get(&mut self) -> Option<NonNull<Node>> {
        let node = self.head?;
        // SAFETY: `push` wrote the link into the node's first slot.
        let next = unsafe { ptr::addr_of!((*node.as_ptr()).slots[0]).read() };
        self.head = NonNull::new(next as *mut Node);
        self.len -= 1;
        Some(node)
    }
}

impl<S: NodeSource> Default for NodeList<S> {
    fn default() -> Self {
        NodeList::new()
    }
}

/// Why a store or a tag change was refused; the tree is unchanged.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeError {
    /// The reservation holds fewer nodes than the store needs.
    NeedNodes { needed: usize, reserved: usize },
    /// Tags apply only to page entries.
    NotAPage,
}

/// The entries of one file by page index.
///
/// The height is the least that holds the largest index present. At height 0
/// `root` is the entry of index 0, or [`EMPTY_WORD`]; above it, `root` is the
/// address of the top node. No node is empty.
pub struct PageTree<S> {
    root: u64,
    height: u32,
    /// Bit `tag` is set while an entry of the tree carries `tag`.
    root_tags: u8,
    nodes: usize,
    source: PhantomData<fn() -> S>,
}

// SAFETY: the tree is the sole owner of its nodes; the kernel serializes access
// with the FileCache's tree lock.
unsafe impl<S: NodeSource> Send for PageTree<S> {}

/// The least height of a tree that holds `index`: the number of digits of
/// `SLOT_BITS` bits that `index` has.
pub const fn height_to_hold(index: u64) -> u32 {
    (u64::BITS - index.leading_zeros()).div_ceil(SLOT_BITS)
}

/// The largest index a tree of `height` holds.
pub const fn last_index(height: u32) -> u64 {
    let bits = height * SLOT_BITS;
    if bits >= u64::BITS {
        u64::MAX
    } else {
        (1 << bits) - 1
    }
}

/// A reservation that covers `leaves` stores into a tree of at most `height`
/// once grown: up to `height` nodes to grow the root chain, and fewer than
/// `height` new path nodes for each leaf.
pub const fn worst_case_nodes(height: u32, leaves: usize) -> usize {
    height as usize * (leaves + 1)
}

const fn slot_of(index: u64, level: u32) -> usize {
    let shift = level * SLOT_BITS;
    if shift >= 64 {
        0
    } else {
        ((index >> shift) as usize) & (SLOTS - 1)
    }
}

/// The node whose address an interior word holds.
fn node_at(word: u64) -> *mut Node {
    word as *mut Node
}

/// The nodes from the root down to the leaf node that covers an index, by
/// level: element 0 is the leaf node.
struct Path {
    nodes: [*mut Node; MAX_HEIGHT as usize],
    index: u64,
}

impl Path {
    fn new(index: u64) -> Path {
        Path { nodes: [ptr::null_mut(); MAX_HEIGHT as usize], index }
    }

    /// The node at `level` and the index's slot in it.
    fn step(&self, level: u32) -> (*mut Node, usize) {
        (self.nodes[level as usize], slot_of(self.index, level))
    }
}

impl<S: NodeSource> PageTree<S> {
    pub const fn new() -> PageTree<S> {
        PageTree {
            root: EMPTY_WORD,
            height: 0,
            root_tags: 0,
            nodes: 0,
            source: PhantomData,
        }
    }

    pub const fn height(&self) -> u32 {
        self.height
    }

    /// The nodes the tree holds.
    pub const fn nodes(&self) -> usize {
        self.nodes
    }

    pub const fn is_empty(&self) -> bool {
        self.root == EMPTY_WORD
    }

    /// What `index` holds.
    pub fn lookup(&self, index: u64) -> Slot {
        self.entry_word(index).map_or(Slot::Absent, |w| Entry(w).slot())
    }

    fn entry_word(&self, index: u64) -> Option<u64> {
        if index > last_index(self.height) || self.root == EMPTY_WORD {
            return None;
        }
        let mut word = self.root;
        let mut level = self.height;
        while level > 0 {
            level -= 1;
            // SAFETY: interior words point at nodes the tree owns.
            let node = unsafe { &*node_at(word) };
            word = node.slots[slot_of(index, level)];
            if word == EMPTY_WORD {
                return None;
            }
        }
        Some(word)
    }

    /// The nodes a store at `index` would take from its reservation now.
    pub fn nodes_needed(&self, index: u64) -> usize {
        if self.root == EMPTY_WORD {
            return height_to_hold(index) as usize;
        }
        let target = height_to_hold(index);
        if target > self.height {
            // New roots for the levels from the old height up, then a fresh
            // path below the top root: the index's top slot is not 0.
            return (target - self.height) as usize + (target - 1) as usize;
        }
        let mut word = self.root;
        let mut level = self.height;
        while level > 0 {
            level -= 1;
            // SAFETY: interior words point at nodes the tree owns.
            let node = unsafe { &*node_at(word) };
            let next = node.slots[slot_of(index, level)];
            if level > 0 && next == EMPTY_WORD {
                return level as usize;
            }
            word = next;
        }
        0
    }

    /// At most the nodes that stores at every index of `[first, last)`, one
    /// after another, take from their reservations: for each level of the
    /// grown tree, the nodes that cover the range, and a new root chain for
    /// each level the tree grows by. For a run of n pages that is about
    /// n / 64 nodes, where `worst_case_nodes` would reserve a full path for
    /// each page.
    /// claim-lint:ok: tools/pagecache-host-tests/tests/page_tree.rs a_run_reservation_covers_each_store_of_the_run_seed_e3060001.
    pub fn run_nodes(&self, first: u64, last: u64) -> usize {
        if first >= last {
            return 0;
        }
        let height = height_to_hold(last - 1).max(self.height);
        let mut nodes = (height - self.height.min(height)) as usize;
        for level in 1..=height {
            let shift = level * SLOT_BITS;
            let span = if shift >= 64 { 1 } else { ((last - 1) >> shift) - (first >> shift) + 1 };
            nodes = nodes.saturating_add(span as usize);
        }
        nodes
    }

    /// Put `entry` at `index`, without tags, and return what was there. New
    /// nodes come from `reserved`, which must hold [`PageTree::nodes_needed`]
    /// of them: with fewer the store is refused and the tree is unchanged.
    pub fn store(&mut self, index: u64, entry: Entry, reserved: &mut NodeList<S>) -> Result<Slot, TreeError> {
        let needed = self.nodes_needed(index);
        if reserved.len() < needed {
            return Err(TreeError::NeedNodes { needed, reserved: reserved.len() });
        }
        self.grow(height_to_hold(index), reserved);
        if self.height == 0 {
            self.root_tags = 0;
            return Ok(Entry(core::mem::replace(&mut self.root, entry.0)).slot());
        }
        if self.root == EMPTY_WORD {
            self.root = self.take(reserved) as u64;
        }
        let mut path = Path::new(index);
        let mut node = node_at(self.root);
        for level in (1..self.height).rev() {
            path.nodes[level as usize] = node;
            let slot = slot_of(index, level);
            // SAFETY: a node the tree owns, which `&mut self` holds alone.
            let mut child = unsafe { (*node).slots[slot] };
            if child == EMPTY_WORD {
                child = self.take(reserved) as u64;
                // SAFETY: as above; `take` made another node.
                unsafe {
                    (*node).slots[slot] = child;
                    (*node).present |= 1 << slot;
                }
            }
            node = node_at(child);
        }
        path.nodes[0] = node;
        let slot = slot_of(index, 0);
        // SAFETY: as above.
        let old = unsafe {
            (*node).present |= 1 << slot;
            core::mem::replace(&mut (*node).slots[slot], entry.0)
        };
        self.untag(&path, Tag::Dirty);
        self.untag(&path, Tag::Writeback);
        Ok(Entry(old).slot())
    }

    /// Raise the tree to `height`, if it is lower, with new root nodes whose
    /// first slot holds the tree so far.
    fn grow(&mut self, height: u32, reserved: &mut NodeList<S>) {
        if self.root == EMPTY_WORD {
            self.height = height;
            return;
        }
        while self.height < height {
            let node = self.take(reserved);
            // SAFETY: `take` returned a node the tree owns.
            unsafe {
                (*node).slots[0] = self.root;
                (*node).present = 1;
                for tag in 0..TAGS {
                    (*node).tags[tag] = u64::from(self.root_tags >> tag & 1);
                }
            }
            self.root = node as u64;
            self.height += 1;
        }
    }

    fn take(&mut self, reserved: &mut NodeList<S>) -> *mut Node {
        let node = reserved
            .get()
            .expect("store checked the reservation before changing the tree");
        // SAFETY: a reserved node is valid for writes and owned by the list,
        // whose ownership now passes to the tree.
        unsafe { node.as_ptr().write(Node::EMPTY) };
        self.nodes += 1;
        node.as_ptr()
    }

    /// Take out what `index` holds, with its tags, and return it. Nodes the
    /// tree no longer needs go on `freed`; nothing is allocated.
    pub fn remove(&mut self, index: u64, freed: &mut NodeList<S>) -> Slot {
        let Some((path, word)) = self.path_to(index) else { return Slot::Absent };
        self.untag(&path, Tag::Dirty);
        self.untag(&path, Tag::Writeback);
        // From the leaf up, until a node keeps another entry.
        let mut level = 0;
        loop {
            if level == self.height {
                self.root = EMPTY_WORD;
                self.height = 0;
                break;
            }
            let (node, slot) = path.step(level);
            // SAFETY: a node on the path belongs to the tree, which `&mut
            // self` holds alone.
            let left = unsafe {
                (*node).slots[slot] = EMPTY_WORD;
                (*node).present &= !(1 << slot);
                (*node).present
            };
            if left != 0 {
                break;
            }
            self.give(node, freed);
            level += 1;
        }
        // Drop each top node that only leads to its first slot.
        while self.height > 0 {
            let top = node_at(self.root);
            // SAFETY: as above.
            let (present, first) = unsafe { ((*top).present, (*top).slots[0]) };
            if present != 1 {
                break;
            }
            self.root = first;
            self.height -= 1;
            self.give(top, freed);
        }
        Entry(word).slot()
    }

    /// Move a node that nothing in the tree refers to onto `freed`.
    fn give(&mut self, node: *mut Node, freed: &mut NodeList<S>) {
        self.nodes -= 1;
        // SAFETY: the address of a node is not null.
        freed.put(unsafe { NonNull::new_unchecked(node) });
    }

    /// The path to `index` and the entry word there, if it holds an entry.
    fn path_to(&self, index: u64) -> Option<(Path, u64)> {
        if index > last_index(self.height) || self.root == EMPTY_WORD {
            return None;
        }
        let mut path = Path::new(index);
        let mut word = self.root;
        for level in (0..self.height).rev() {
            let node = node_at(word);
            path.nodes[level as usize] = node;
            // SAFETY: interior words point at nodes the tree owns.
            word = unsafe { (*node).slots[slot_of(index, level)] };
            if word == EMPTY_WORD {
                return None;
            }
        }
        Some((path, word))
    }

    /// Clear `tag` at the end of `path`, and in each node above that has no
    /// other tagged slot.
    fn untag(&mut self, path: &Path, tag: Tag) {
        for level in 0..self.height {
            let (node, slot) = path.step(level);
            // SAFETY: a node on the path belongs to the tree, which `&mut
            // self` holds alone.
            let left = unsafe {
                (*node).tags[tag as usize] &= !(1 << slot);
                (*node).tags[tag as usize]
            };
            if left != 0 {
                return;
            }
        }
        self.root_tags &= !(1 << tag as u8);
    }

    /// Empty the tree, putting its nodes on `freed`.
    pub fn clear(&mut self, freed: &mut NodeList<S>) {
        if self.height > 0 {
            Self::free_subtree(node_at(self.root), self.height - 1, freed);
        }
        self.root = EMPTY_WORD;
        self.height = 0;
        self.root_tags = 0;
        self.nodes = 0;
    }

    fn free_subtree(node: *mut Node, level: u32, freed: &mut NodeList<S>) {
        if level > 0 {
            // SAFETY: a node the tree owns.
            let mut bits = unsafe { (*node).present };
            while bits != 0 {
                let slot = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                // SAFETY: as above.
                let child = unsafe { (*node).slots[slot] };
                Self::free_subtree(node_at(child), level - 1, freed);
            }
        }
        // SAFETY: its parent is being freed with it.
        freed.put(unsafe { NonNull::new_unchecked(node) });
    }

    /// Whether an entry carries `tag`. Reads one word.
    pub const fn any_tagged(&self, tag: Tag) -> bool {
        self.root_tags & (1 << tag as u8) != 0
    }

    /// Whether the entry at `index` carries `tag`.
    pub fn tagged(&self, index: u64, tag: Tag) -> bool {
        match self.path_to(index) {
            Some(_) if self.height == 0 => self.any_tagged(tag),
            Some((path, _)) => {
                let (node, slot) = path.step(0);
                // SAFETY: a node on the path belongs to the tree.
                unsafe { (*node).tags[tag as usize] >> slot & 1 != 0 }
            }
            None => false,
        }
    }

    /// Put `tag` on the page at `index`.
    pub fn set_tag(&mut self, index: u64, tag: Tag) -> Result<(), TreeError> {
        let Some((path, word)) = self.path_to(index) else { return Err(TreeError::NotAPage) };
        if word & PAGE_BIT == 0 {
            return Err(TreeError::NotAPage);
        }
        for level in 0..self.height {
            let (node, slot) = path.step(level);
            // SAFETY: a node on the path belongs to the tree, which `&mut
            // self` holds alone.
            unsafe { (*node).tags[tag as usize] |= 1 << slot };
        }
        self.root_tags |= 1 << tag as u8;
        Ok(())
    }

    /// Take `tag` off the entry at `index`, if there is one.
    pub fn clear_tag(&mut self, index: u64, tag: Tag) {
        if let Some((path, _)) = self.path_to(index) {
            self.untag(&path, tag);
        }
    }

    /// The first entry at or after `from`.
    pub fn next_present(&self, from: u64) -> Option<(u64, Slot)> {
        self.find(from, None)
    }

    /// The first page at or after `from` that carries `tag`, visiting only
    /// tagged subtrees.
    pub fn next_tagged(&self, from: u64, tag: Tag) -> Option<(u64, Slot)> {
        self.find(from, Some(tag))
    }

    fn find(&self, from: u64, tag: Option<Tag>) -> Option<(u64, Slot)> {
        if self.root == EMPTY_WORD || from > last_index(self.height) {
            return None;
        }
        if let Some(tag) = tag {
            if self.root_tags & (1 << tag as u8) == 0 {
                return None;
            }
        }
        if self.height == 0 {
            return Some((0, Entry(self.root).slot()));
        }
        Self::search(node_at(self.root), self.height - 1, 0, from, tag)
    }

    fn search(node: *mut Node, level: u32, base: u64, from: u64, tag: Option<Tag>) -> Option<(u64, Slot)> {
        // SAFETY: a node the tree owns.
        let node = unsafe { &*node };
        let shift = level * SLOT_BITS;
        let first = if from > base { slot_of(from, level) } else { 0 };
        let mut bits = match tag {
            Some(tag) => node.tags[tag as usize],
            None => node.present,
        } & (u64::MAX << first);
        while bits != 0 {
            let slot = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let child_base = base | ((slot as u64) << shift);
            let word = node.slots[slot];
            if level == 0 {
                return Some((child_base, Entry(word).slot()));
            }
            let child_from = if slot == first { from.max(child_base) } else { child_base };
            if let Some(found) = Self::search(node_at(word), level - 1, child_base, child_from, tag) {
                return Some(found);
            }
        }
        None
    }
}

impl<S: NodeSource> Default for PageTree<S> {
    fn default() -> Self {
        PageTree::new()
    }
}
