//! Size-indexed extents over one fixed region. The index lives in free blocks.
//! For ordinary alignment, allocation looks at at most two class heads. Each
//! class is an address radix tree with its largest extent at the root. Its
//! depth is bounded by the offset width, including classes of equal-size holes.
//! Boundary tags let free find both physical neighbors directly.

use core::alloc::Layout;
use core::ptr::NonNull;

const NONE: u32 = u32::MAX;
const ALIGN: u32 = 8;
pub(super) const HEADER: u32 = 8;
pub(super) const MIN_BLOCK: u32 = 16;
const FREE: u32 = 1;
const PADDING: u32 = 2;
/// An allocated block `hold` made over part of a free extent, whose caller
/// may unmap its data (a span arena's held run). `hold` sets it in the held
/// block's header; a padding word carries `PADDING` alone.
const HELD: u32 = 4;
const CLASSES: usize = 128;
/// `usable_size` exceeds the size a block was allocated or resized for by
/// less than this: under 8 bytes of rounding, plus a remainder of under
/// `MIN_BLOCK` bytes too small to index on its own.
pub(super) const RESIZE_SLACK: usize = (MIN_BLOCK + ALIGN) as usize;

#[derive(Clone, Copy)]
#[repr(C)]
struct Header {
    size_flags: u32,
    previous_size: u32,
}

impl Header {
    fn size(self) -> u32 {
        self.size_flags & !(ALIGN - 1)
    }

    fn is_free(self) -> bool {
        self.size_flags & FREE != 0
    }

    fn is_held(self) -> bool {
        self.size_flags & (FREE | HELD) == HELD
    }
}

/// One block of a heap as `Heap::block` reads it from its header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Block {
    /// The block's offset in the region, its header's first byte.
    pub offset: u32,
    /// The block's bytes, its header included.
    pub size: u32,
    pub free: bool,
    /// An allocated block `hold` made.
    pub held: bool,
}

/// Offsets are relative to an exclusive, aligned region smaller than 4 GiB.
/// An allocated block has a header and user data. A free block uses the first
/// two words of that data for its child offsets.
pub(super) struct Heap {
    base: *mut u8,
    size: u32,
    used: u32,
    nodes: u32,
    nonempty: u128,
    roots: [u32; CLASSES],
}

// SAFETY: The caller serializes access. A move preserves the backing region
// and links are relative to that region.
unsafe impl Send for Heap {}

impl Heap {
    pub(super) const fn empty() -> Self {
        Self {
            base: core::ptr::null_mut(),
            size: 0,
            used: 0,
            nodes: 0,
            nonempty: 0,
            roots: [NONE; CLASSES],
        }
    }

    /// Safety: `base` is 8-byte aligned and the region is valid for exclusive
    /// use by this heap for the lifetime of its allocations.
    pub(super) unsafe fn init(&mut self, base: *mut u8, size: usize) {
        assert!(self.size == 0 && base.addr().is_multiple_of(ALIGN as usize));
        let size = u32::try_from(size).expect("kernel heap offsets must fit in u32") & !(ALIGN - 1);
        assert!(size >= MIN_BLOCK);
        self.base = base;
        self.size = size;
        self.write_header(0, size | FREE, 0);
        self.insert(0, size);
    }

    pub(super) fn used(&self) -> usize {
        self.used as usize
    }

    pub(super) fn free(&self) -> usize {
        (self.size - self.used) as usize
    }

    /// Count of free extents and exact size of the largest.
    pub(super) fn free_shape(&self) -> (u32, u32) {
        let largest = if self.nonempty == 0 {
            0
        } else {
            let class = CLASSES - 1 - self.nonempty.leading_zeros() as usize;
            self.header(self.roots[class]).size()
        };
        (self.nodes, largest)
    }

    pub(super) fn allocate(&mut self, layout: Layout) -> (Option<NonNull<u8>>, u32) {
        let mut visits = 0;
        let ptr = self.allocate_inner(layout, &mut visits);
        (ptr, visits)
    }

    fn allocate_inner(&mut self, layout: Layout, visits: &mut u32) -> Option<NonNull<u8>> {
        let size = layout.size().checked_next_multiple_of(ALIGN as usize)?;
        let size = u32::try_from(size)
            .ok()?
            .checked_add(HEADER)?
            .max(MIN_BLOCK);
        let align = layout.align().max(ALIGN as usize);
        let first = self.candidate(size, visits)?;
        let (block, pad) = if let Some(pad) = self.padding(first, size, align) {
            (first, pad)
        } else {
            // An unusually aligned request may need a larger extent. Try one
            // that fits at any address before searching smaller candidates
            // near exhaustion, where rejecting a fitting extent would be OOM.
            let guaranteed = u32::try_from(align - ALIGN as usize)
                .ok()
                .and_then(|pad| size.checked_add(pad))
                .and_then(|need| self.candidate(need, visits));
            if let Some(block) = guaranteed {
                (
                    block,
                    self.padding(block, size, align)
                        .expect("guaranteed alignment"),
                )
            } else {
                self.find_aligned(size, align, visits)?
            }
        };

        let old = self.header(block);
        *visits += self.remove(block, old.size());
        let ptr_offset = block + pad + HEADER;
        // Leave a reusable prefix when possible. One alignment word is too
        // small to index, so charge it and flag it just before the user pointer.
        let prefix = if pad >= MIN_BLOCK { pad } else { 0 };
        let start = block + prefix;
        let previous = if prefix == 0 {
            old.previous_size
        } else {
            self.write_header(block, prefix | FREE, old.previous_size);
            *visits += self.insert(block, prefix);
            prefix
        };
        let end = block + old.size();
        let mut used = size + pad - prefix;
        if end - (start + used) < MIN_BLOCK {
            used = end - start;
        }
        self.write_header(start, used, previous);
        if pad != prefix {
            self.write_header(start + HEADER, PADDING, 0);
        }
        let tail = end - (start + used);
        if tail != 0 {
            let rest = start + used;
            self.write_header(rest, tail | FREE, used);
            *visits += self.insert(rest, tail);
        }
        self.set_previous(end, if tail == 0 { used } else { tail });
        self.used += used;

        // SAFETY: Placement leaves `layout.size()` bytes aligned inside the
        // region, and the extent is no longer indexed as free.
        Some(unsafe { NonNull::new_unchecked(self.base.add(ptr_offset as usize)) })
    }

    /// Safety: `ptr` is a still-live allocation from this heap.
    pub(super) unsafe fn deallocate(&mut self, ptr: NonNull<u8>) {
        let mut start = (ptr.addr().get() - self.base.addr()) as u32 - HEADER;
        if self.header(start).size_flags == PADDING {
            start -= ALIGN;
        }
        self.free_block(start);
    }

    /// The region's first byte: block offsets count from it.
    pub(super) fn region(&self) -> *mut u8 {
        self.base
    }

    /// The block at `offset`, read from its header, while `offset` is inside
    /// the region. A walk from offset 0 by each block's size visits each
    /// block once and reads block headers alone.
    pub(super) fn block(&self, offset: u32) -> Option<Block> {
        if offset >= self.size {
            return None;
        }
        let header = self.header(offset);
        Some(Block { offset, size: header.size(), free: header.is_free(), held: header.is_held() })
    }

    /// Make `[start, end)` of the free block at `block` an allocated block
    /// flagged held, leaving the bytes before and after it free. Returns
    /// the held block's pointer, which `release_hold` frees, or leaves the
    /// heap unchanged and answers no pointer when the block is not free, the
    /// range is not aligned or not inside it, or a remainder on either side
    /// is too small to index.
    ///
    /// It writes only the prefix's header and links at `block`, the held
    /// block's header at `start`, the suffix's header and links at `end`,
    /// the previous-size word of the block after the extent, and links of
    /// other free blocks, and so leaves `[start + 8, end)` alone; while the
    /// block stays held the heap does not write there either: a span arena
    /// unmaps whole pages there and maps them again before `release_hold`.
    /// claim-lint:ok: tools/kmem-host-tests/tests/span_vmap.rs a_cross_arena_rebuild_strands_no_span_after_a_reading_release poisons the held pages and checks them at recommit.
    pub(super) fn hold(&mut self, block: u32, start: u32, end: u32) -> Option<NonNull<u8>> {
        let old = self.block(block)?;
        let block_end = block + old.size;
        let prefix = start.checked_sub(block)?;
        let suffix = block_end.checked_sub(end)?;
        let size = end.checked_sub(start)?;
        if !old.free
            || start % ALIGN != 0
            || end % ALIGN != 0
            || size < MIN_BLOCK
            || (prefix != 0 && prefix < MIN_BLOCK)
            || (suffix != 0 && suffix < MIN_BLOCK)
        {
            return None;
        }
        let previous_size = self.header(block).previous_size;
        self.remove(block, old.size);
        let previous = if prefix == 0 {
            previous_size
        } else {
            self.write_header(block, prefix | FREE, previous_size);
            self.insert(block, prefix);
            prefix
        };
        self.write_header(start, size | HELD, previous);
        if suffix != 0 {
            self.write_header(end, suffix | FREE, size);
            self.insert(end, suffix);
        }
        self.set_previous(block_end, if suffix == 0 { size } else { suffix });
        self.used += size;
        // SAFETY: `start + HEADER` is inside the region, which `base` begins.
        Some(unsafe { NonNull::new_unchecked(self.base.add((start + HEADER) as usize)) })
    }

    /// `hold` over the free block at `block` joined to the held blocks
    /// directly before it, `before`, and directly after it, `after`, given
    /// by offset: one held block `[start, end)` where `start` is `before`'s
    /// offset, or inside the free block as `hold` takes it, and `end` is the
    /// end of `after`, or inside the free block. Returns the held block's
    /// pointer, or leaves the heap unchanged and answers no pointer when the
    /// blocks are not so, or `hold` would refuse the range in the free block.
    ///
    /// Like `hold` it writes only headers, links and previous-size words in
    /// the free block and around it: the held block's header at `start`,
    /// which is `before`'s own header word when there is one. It leaves
    /// `before`'s and `after`'s data alone, which a span arena unmapped.
    /// claim-lint:ok: tools/kmem-host-tests/tests/span_vmap.rs held_run_headers_do_not_pin_a_page_a_reading poisons the held pages and checks them at each recommit.
    pub(super) fn hold_joined(&mut self, before: Option<u32>, block: u32, after: Option<u32>, start: u32, end: u32) -> Option<NonNull<u8>> {
        let free = self.block(block)?;
        let free_end = block + free.size;
        if !free.free || start % ALIGN != 0 || end % ALIGN != 0 {
            return None;
        }
        let before = match before {
            Some(offset) => {
                let held = self.block(offset)?;
                (held.held && offset + held.size == block && start == offset).then_some(held)?;
                Some(held)
            }
            None => None,
        };
        let after = match after {
            Some(offset) => {
                let held = self.block(offset)?;
                (held.held && offset == free_end && end == offset + held.size).then_some(held)?;
                Some(held)
            }
            None => None,
        };
        let prefix = if before.is_some() { 0 } else { start.checked_sub(block)? };
        let suffix = if after.is_some() { 0 } else { free_end.checked_sub(end)? };
        let size = end.checked_sub(start)?;
        if size < MIN_BLOCK || (prefix != 0 && prefix < MIN_BLOCK) || (suffix != 0 && suffix < MIN_BLOCK) {
            return None;
        }
        let previous_size = self.header(start.min(block)).previous_size;
        self.remove(block, free.size);
        let previous = if prefix == 0 {
            previous_size
        } else {
            self.write_header(block, prefix | FREE, previous_size);
            self.insert(block, prefix);
            prefix
        };
        self.write_header(start, size | HELD, previous);
        if suffix != 0 {
            self.write_header(end, suffix | FREE, size);
            self.insert(end, suffix);
        }
        let joined_end = end.max(free_end);
        self.set_previous(joined_end, if suffix == 0 { size } else { suffix });
        self.used = self.used + size - before.map_or(0, |held| held.size) - after.map_or(0, |held| held.size);
        // SAFETY: `start + HEADER` is inside the region, which `base` begins.
        Some(unsafe { NonNull::new_unchecked(self.base.add((start + HEADER) as usize)) })
    }

    /// Free the front of the held block at `ptr`, up to offset `rest`, joined
    /// to a free block before it, and keep `[rest, end)` held. Returns the
    /// pointer of the block still held, or leaves the heap unchanged and
    /// answers no pointer when `rest` is not aligned or leaves either part
    /// smaller than `MIN_BLOCK`.
    ///
    /// It writes the free block's header and links at its start, the held
    /// block's header at `rest` and the previous-size word after it, so the
    /// caller maps the held block's data up to `rest + HEADER` first; it
    /// leaves the data after that alone.
    ///
    /// Safety: `ptr` came from `hold` or `hold_joined` and is still held.
    pub(super) unsafe fn release_hold_front(&mut self, ptr: NonNull<u8>, rest: u32) -> Option<NonNull<u8>> {
        let start = (ptr.addr().get() - self.base.addr()) as u32 - HEADER;
        let held = self.header(start);
        debug_assert!(held.is_held());
        let end = start + held.size();
        let front = rest.checked_sub(start)?;
        let back = end.checked_sub(rest)?;
        if rest % ALIGN != 0 || front < MIN_BLOCK || back < MIN_BLOCK {
            return None;
        }
        self.used -= front;
        let (mut free, mut previous_size) = (start, held.previous_size);
        if previous_size != 0 {
            let previous = start - previous_size;
            let header = self.header(previous);
            if header.is_free() {
                self.remove(previous, previous_size);
                free = previous;
                previous_size = header.previous_size;
            }
        }
        let size = rest - free;
        self.write_header(free, size | FREE, previous_size);
        self.insert(free, size);
        self.write_header(rest, back | HELD, size);
        self.set_previous(end, back);
        // SAFETY: `rest + HEADER` is inside the region, which `base` begins.
        Some(unsafe { NonNull::new_unchecked(self.base.add((rest + HEADER) as usize)) })
    }

    /// Free the held block at `ptr`, joining it to the free blocks beside
    /// it, as `deallocate` does, and return the free block it is now part
    /// of. Like `hold`, it writes only headers and links: the joined
    /// block's at its start, and the previous-size word after it.
    ///
    /// Safety: `ptr` came from `hold` and is still held.
    pub(super) unsafe fn release_hold(&mut self, ptr: NonNull<u8>) -> Block {
        let start = (ptr.addr().get() - self.base.addr()) as u32 - HEADER;
        debug_assert!(self.header(start).is_held());
        let (offset, size) = self.free_block(start);
        Block { offset, size, free: true, held: false }
    }

    /// Free the allocated block at offset `start`, joined to the free blocks
    /// beside it; returns the joined free block's offset and size.
    fn free_block(&mut self, mut start: u32) -> (u32, u32) {
        let allocation = self.header(start);
        let mut size = allocation.size();
        let mut previous_size = allocation.previous_size;
        self.used -= size;

        let next = start + size;
        if next < self.size {
            let header = self.header(next);
            if header.is_free() {
                self.remove(next, header.size());
                size += header.size();
            }
        }
        if previous_size != 0 {
            let previous = start - previous_size;
            let header = self.header(previous);
            if header.is_free() {
                self.remove(previous, previous_size);
                start = previous;
                size += previous_size;
                previous_size = header.previous_size;
            }
        }
        self.write_header(start, size | FREE, previous_size);
        self.set_previous(start + size, size);
        self.insert(start, size);
        (start, size)
    }

    /// The offset of the block holding the live allocation `ptr`.
    fn block_of(&self, ptr: NonNull<u8>) -> u32 {
        let start = (ptr.addr().get() - self.base.addr()) as u32 - HEADER;
        if self.header(start).size_flags == PADDING {
            start - ALIGN
        } else {
            start
        }
    }

    /// The bytes the block `ptr` names can hold from `ptr` on. This is at
    /// least the size it was allocated or last resized for, and less than
    /// that plus `RESIZE_SLACK`.
    ///
    /// Safety: `ptr` is a still-live allocation from this heap.
    pub(super) unsafe fn usable_size(&self, ptr: NonNull<u8>) -> usize {
        let start = self.block_of(ptr);
        let end = start + self.header(start).size();
        end as usize - (ptr.addr().get() - self.base.addr())
    }

    /// The block size, header included, that holds `new_size` bytes from
    /// `ptr` in the block at `start`.
    fn resized_block(&self, start: u32, ptr: NonNull<u8>, new_size: usize) -> Option<u32> {
        let lead = (ptr.addr().get() - self.base.addr()) as u32 - start;
        let size = new_size.checked_next_multiple_of(ALIGN as usize)?;
        u32::try_from(size).ok()?.checked_add(lead).map(|size| size.max(MIN_BLOCK))
    }

    /// Grow the live allocation `ptr` to hold `new_size` bytes without moving
    /// it, by taking the front of the free block after it. Returns false, with
    /// the heap unchanged, when that block is absent, allocated or too small.
    /// This is the boundary-tag step `deallocate` coalesces with: one class
    /// removal and at most one insertion.
    ///
    /// Safety: `ptr` is a still-live allocation from this heap.
    pub(super) unsafe fn grow_in_place(&mut self, ptr: NonNull<u8>, new_size: usize) -> bool {
        let start = self.block_of(ptr);
        let block = self.header(start);
        let Some(needed) = self.resized_block(start, ptr, new_size) else {
            return false;
        };
        if needed <= block.size() {
            return true;
        }
        let next = start + block.size();
        if next >= self.size {
            return false;
        }
        let following = self.header(next);
        let combined = block.size() + following.size();
        if !following.is_free() || combined < needed {
            return false;
        }
        self.remove(next, following.size());
        let rest = combined - needed;
        let size = if rest >= MIN_BLOCK { needed } else { combined };
        self.write_header(start, size, block.previous_size);
        if size == combined {
            self.set_previous(start + combined, combined);
        } else {
            self.write_header(start + size, rest | FREE, size);
            self.insert(start + size, rest);
            self.set_previous(start + combined, rest);
        }
        self.used += size - block.size();
        true
    }

    /// Shrink the live allocation `ptr` to `new_size` bytes without moving
    /// it, returning its tail to the free index, joined to a free block after
    /// it. A tail too small to index, with no free block after it to join,
    /// stays in the allocation. Returns false, with the heap unchanged, when
    /// `new_size` is larger than the block.
    ///
    /// Safety: `ptr` is a still-live allocation from this heap.
    pub(super) unsafe fn shrink_in_place(&mut self, ptr: NonNull<u8>, new_size: usize) -> bool {
        let start = self.block_of(ptr);
        let block = self.header(start);
        let Some(needed) = self.resized_block(start, ptr, new_size) else {
            return false;
        };
        if needed > block.size() {
            return false;
        }
        let end = start + block.size();
        let mut tail = block.size() - needed;
        let next_free = end < self.size && self.header(end).is_free();
        if tail == 0 || (tail < MIN_BLOCK && !next_free) {
            return true;
        }
        if next_free {
            let following = self.header(end).size();
            self.remove(end, following);
            tail += following;
        }
        self.write_header(start, needed, block.previous_size);
        self.write_header(start + needed, tail | FREE, needed);
        self.insert(start + needed, tail);
        self.set_previous(start + needed + tail, tail);
        self.used -= block.size() - needed;
        true
    }

    /// `grow_in_place` or `shrink_in_place`, as `new_size` asks.
    ///
    /// Safety: `ptr` is a still-live allocation from this heap.
    pub(super) unsafe fn resize_in_place(&mut self, ptr: NonNull<u8>, new_size: usize) -> bool {
        if new_size > self.usable_size(ptr) {
            self.grow_in_place(ptr, new_size)
        } else {
            self.shrink_in_place(ptr, new_size)
        }
    }

    fn class(size: u32) -> usize {
        let units = size / ALIGN;
        if units < 16 {
            units as usize
        } else {
            let power = 31 - units.leading_zeros();
            // Four subdivisions per doubling, ordered by exact size within
            // each class at the root. Allocations are carved at block alignment.
            (16 + 4 * (power - 4) + ((units >> (power - 2)) & 3)) as usize
        }
    }

    fn candidate(&self, size: u32, visits: &mut u32) -> Option<u32> {
        let mut classes = self.nonempty & (u128::MAX << Self::class(size));
        if classes == 0 {
            return None;
        }
        let block = self.roots[classes.trailing_zeros() as usize];
        *visits += 1;
        if self.header(block).size() >= size {
            return Some(block);
        }
        // The next class has a strictly larger minimum size.
        classes &= classes - 1;
        if classes == 0 {
            return None;
        }
        *visits += 1;
        Some(self.roots[classes.trailing_zeros() as usize])
    }

    fn padding(&self, offset: u32, size: u32, align: usize) -> Option<u32> {
        let space = self.header(offset).size().checked_sub(size)?;
        let addr = self.base.addr() + offset as usize + HEADER as usize;
        let pad = addr.wrapping_neg() & (align - 1);
        (pad <= space as usize).then_some(pad as u32)
    }

    fn find_aligned(&self, size: u32, align: usize, visits: &mut u32) -> Option<(u32, u32)> {
        let mut classes = self.nonempty & (u128::MAX << Self::class(size));
        while classes != 0 {
            let root = self.roots[classes.trailing_zeros() as usize];
            if let Some(found) = self.find_aligned_in(root, size, align, visits) {
                return Some(found);
            }
            classes &= classes - 1;
        }
        None
    }

    fn find_aligned_in(
        &self,
        node: u32,
        size: u32,
        align: usize,
        visits: &mut u32,
    ) -> Option<(u32, u32)> {
        if node == NONE {
            return None;
        }
        *visits += 1;
        // Descendants are no larger than this node.
        if self.header(node).size() < size {
            return None;
        }
        if let Some(pad) = self.padding(node, size, align) {
            return Some((node, pad));
        }
        let [left, right] = self.links(node);
        self.find_aligned_in(left, size, align, visits)
            .or_else(|| self.find_aligned_in(right, size, align, visits))
    }

    fn branch(offset: u32, depth: u32) -> usize {
        ((offset / ALIGN >> depth) & 1) as usize
    }

    fn insert(&mut self, mut block: u32, size: u32) -> u32 {
        let class = Self::class(size);
        self.nonempty |= 1 << class;
        self.nodes += 1;
        let mut node = self.roots[class];
        let (mut parent, mut side, mut depth) = (NONE, 0, 0);
        while node != NONE {
            let children = self.links(node);
            if self.header(block).size() > self.header(node).size() {
                // Put the largest block here. The displaced node shares this
                // subtree's address prefix and is reinserted one bit deeper.
                self.set_link(class, parent, side, block);
                self.write_links(block, children);
                core::mem::swap(&mut block, &mut node);
            }
            parent = node;
            side = Self::branch(block, depth);
            depth += 1;
            node = children[side];
        }
        self.write_links(block, [NONE; 2]);
        self.set_link(class, parent, side, block);
        depth
    }

    fn remove(&mut self, block: u32, size: u32) -> u32 {
        let class = Self::class(size);
        let (mut parent, mut side, mut depth) = (NONE, 0, 0);
        let mut node = self.roots[class];
        let mut visits = 0;
        while node != block {
            visits += 1;
            parent = node;
            side = Self::branch(block, depth);
            depth += 1;
            node = self.links(node)[side];
        }

        // Fill the vacancy with the larger child, repeating down that child's
        // old path. The sibling stays under its original address-prefix bit.
        let mut children = self.links(node);
        loop {
            let [left, right] = children;
            visits += u32::from(left != NONE) + u32::from(right != NONE);
            let larger = usize::from(
                right != NONE
                    && (left == NONE || self.header(right).size() > self.header(left).size()),
            );
            let promote = children[larger];
            self.set_link(class, parent, side, promote);
            if promote == NONE {
                break;
            }
            parent = promote;
            side = larger;
            let descendants = self.links(promote);
            children[larger] = NONE;
            self.write_links(promote, children);
            children = descendants;
        }
        self.nodes -= 1;
        if self.roots[class] == NONE {
            self.nonempty &= !(1 << class);
        }
        visits
    }

    fn set_link(&mut self, class: usize, parent: u32, side: usize, child: u32) {
        if parent == NONE {
            self.roots[class] = child;
        } else {
            self.write_word(parent + HEADER + side as u32 * 4, child);
        }
    }

    fn set_previous(&mut self, offset: u32, previous_size: u32) {
        if offset < self.size {
            self.write_word(offset + 4, previous_size);
        }
    }

    fn header(&self, offset: u32) -> Header {
        // SAFETY: Only indexed or adjacent initialized headers are read.
        unsafe { self.base.add(offset as usize).cast::<Header>().read() }
    }

    fn write_header(&mut self, offset: u32, size_flags: u32, previous_size: u32) {
        // SAFETY: The block starts on an aligned offset in this region.
        unsafe {
            self.base
                .add(offset as usize)
                .cast::<Header>()
                .write(Header {
                    size_flags,
                    previous_size,
                });
        }
    }

    fn links(&self, offset: u32) -> [u32; 2] {
        // SAFETY: Only indexed blocks are read. They contain two initialized links.
        unsafe {
            self.base
                .add((offset + HEADER) as usize)
                .cast::<[u32; 2]>()
                .read()
        }
    }

    fn write_links(&mut self, offset: u32, links: [u32; 2]) {
        // SAFETY: Only free blocks, which have at least MIN_BLOCK bytes, hold links.
        unsafe {
            self.base
                .add((offset + HEADER) as usize)
                .cast::<[u32; 2]>()
                .write(links)
        }
    }

    fn write_word(&mut self, offset: u32, value: u32) {
        // SAFETY: Callers write only aligned words in their metadata.
        unsafe { self.base.add(offset as usize).cast::<u32>().write(value) }
    }
}
