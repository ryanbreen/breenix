//! Disjoint VMAs keyed by start address. The AVL tree seeks to a range and
//! cuts out a run of keys in logarithmic time. Links in address order let
//! callers walk that run and edit it without seeking again for each VMA.
//! Slots survive rotations and growth, and freed slots supply later splits.
//! Callers reserve fallibly before changing mappings or page tables.

use alloc::{collections::TryReserveError, vec::Vec};
use core::num::NonZeroUsize;

#[cfg(not(target_arch = "x86_64"))]
use crate::memory::arch_stub::VirtAddr;
use crate::memory::vma::{MmapFlags, Protection, RangeEnd, Vma};
#[cfg(target_arch = "x86_64")]
use x86_64::VirtAddr;

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
std::thread_local! {
    static STEPS: core::cell::Cell<usize> = const { core::cell::Cell::new(0) };
}

#[inline]
fn step() {
    #[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
    STEPS.with(|steps| steps.set(steps.get() + 1));
}

/// A live slot under the mapping lock. Removal invalidates its ID.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct VmaId(NonZeroUsize);

type Link = Option<VmaId>;

struct Node {
    vma: Option<Vma>,
    left: Link,
    right: Link,
    lower: Link,
    higher: Link,
    height: u8,
}

#[derive(Default)]
pub struct VmaIndex {
    nodes: Vec<Node>,
    root: Link,
    highest: Link,
    free: Link,
    len: usize,
    bytes: u64,
    data_bytes: u64,
}

impl VmaIndex {
    pub(crate) const fn new() -> Self {
        Self {
            nodes: Vec::new(),
            root: None,
            highest: None,
            free: None,
            len: 0,
            bytes: 0,
            data_bytes: 0,
        }
    }

    pub(crate) fn len(&self) -> usize {
        self.len
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub(crate) fn clear(&mut self) {
        self.nodes.clear();
        self.root = None;
        self.highest = None;
        self.free = None;
        self.len = 0;
        self.bytes = 0;
        self.data_bytes = 0;
    }

    pub(crate) fn try_reserve(&mut self, additional: usize) -> Result<(), TryReserveError> {
        let available = self.nodes.len() - self.len;
        self.nodes.try_reserve(additional.saturating_sub(available))
    }

    pub(crate) fn bytes(&self) -> u64 {
        self.bytes
    }

    pub(crate) fn data_bytes(&self) -> u64 {
        self.data_bytes
    }

    fn node(&self, id: VmaId) -> &Node {
        &self.nodes[id.0.get() - 1]
    }

    fn node_mut(&mut self, id: VmaId) -> &mut Node {
        &mut self.nodes[id.0.get() - 1]
    }

    pub(crate) fn get(&self, id: VmaId) -> &Vma {
        self.node(id).vma.as_ref().expect("live VMA slot")
    }

    fn start(&self, id: VmaId) -> u64 {
        self.get(id).start.as_u64()
    }

    pub(crate) fn higher(&self, id: VmaId) -> Link {
        step();
        self.node(id).higher
    }

    fn at_or_above(&self, mut right_of: impl FnMut(&Vma) -> bool) -> Link {
        let mut candidate = None;
        let mut cursor = self.root;
        while let Some(id) = cursor {
            step();
            if right_of(self.get(id)) {
                candidate = Some(id);
                cursor = self.node(id).left;
            } else {
                cursor = self.node(id).right;
            }
        }
        candidate
    }

    fn floor(&self, address: u64) -> Link {
        let mut candidate = None;
        let mut cursor = self.root;
        while let Some(id) = cursor {
            step();
            match self.start(id).cmp(&address) {
                core::cmp::Ordering::Less => {
                    candidate = Some(id);
                    cursor = self.node(id).right;
                }
                core::cmp::Ordering::Equal => return Some(id),
                core::cmp::Ordering::Greater => cursor = self.node(id).left,
            }
        }
        candidate
    }

    pub(crate) fn containing(&self, address: u64) -> Link {
        self.floor(address)
            .filter(|&id| address < self.get(id).end.as_u64())
    }

    pub(crate) fn find(&self, address: u64) -> Option<&Vma> {
        self.containing(address).map(|id| self.get(id))
    }

    /// First possible overlap, in ascending order. Ends are ordered too.
    pub(crate) fn first_overlap(&self, start: u64) -> Link {
        self.at_or_above(|vma| vma.end.as_u64() > start)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = &Vma> {
        self.descending(self.highest)
    }

    fn descending(&self, mut cursor: Link) -> impl Iterator<Item = &Vma> {
        core::iter::from_fn(move || {
            let id = cursor?;
            step();
            cursor = self.node(id).lower;
            Some(self.get(id))
        })
    }

    pub(crate) fn overlapping(&self, start: u64, end: u64) -> impl Iterator<Item = &Vma> {
        let last = if start < end {
            self.floor(end - 1)
        } else {
            None
        };
        self.descending(last)
            .take_while(move |vma| start < vma.end.as_u64())
    }

    pub(crate) fn covered_bytes(&self, start: u64, end: u64) -> (u64, u64) {
        let mut covered = (0, 0);
        for vma in self.overlapping(start, end) {
            let bytes = end.min(vma.end.as_u64()) - start.max(vma.start.as_u64());
            covered.0 += bytes;
            if counts_as_data(vma) {
                covered.1 += bytes;
            }
        }
        covered
    }

    /// Surviving bounds outside the range, for empty-table reclamation.
    pub(crate) fn hole_bounds(&self, start: u64, end: u64, user_end: u64) -> core::ops::Range<u64> {
        let lower = start.checked_sub(1).and_then(|address| self.floor(address));
        let upper = self.at_or_above(|vma| vma.start.as_u64() >= end);
        lower.map_or(0, |id| self.get(id).end.as_u64())..upper.map_or(user_end, |id| self.start(id))
    }

    /// Publish a disjoint VMA into previously reserved storage.
    pub(crate) fn insert(&mut self, vma: Vma) -> VmaId {
        let id = self.store(vma);
        self.root = Some(self.insert_at(self.root, id, None, None));
        id
    }

    /// Copy in address order, keeping fork's index construction linear.
    /// The closure may skip a VMA or refuse its copy before publication.
    pub(crate) fn try_copy(
        &self,
        mut copy: impl FnMut(&Vma) -> Result<Option<Vma>, &'static str>,
    ) -> Result<Self, &'static str> {
        let mut result = Self::new();
        result
            .try_reserve(self.len())
            .map_err(|_| "Out of memory for child VMAs")?;
        let mut higher = None;
        for parent in self.iter() {
            if let Some(vma) = copy(parent)? {
                let id = result.store(vma);
                result.link(Some(id), higher);
                higher = Some(id);
            }
        }
        result.root = result.build_sorted(0, result.len());
        Ok(result)
    }

    fn build_sorted(&mut self, first: usize, end: usize) -> Link {
        if first == end {
            return None;
        }
        let middle = first + (end - first) / 2;
        let id = VmaId(NonZeroUsize::new(middle + 1).unwrap());
        // Slots were appended in descending address order.
        self.node_mut(id).left = self.build_sorted(middle + 1, end);
        self.node_mut(id).right = self.build_sorted(first, middle);
        self.update_height(id);
        Some(id)
    }

    fn store(&mut self, vma: Vma) -> VmaId {
        let (bytes, data_bytes) = usage(&vma);
        self.bytes += bytes;
        self.data_bytes += data_bytes;
        self.len += 1;
        let node = Node {
            vma: Some(vma),
            left: None,
            right: None,
            lower: None,
            higher: None,
            height: 1,
        };
        if let Some(id) = self.free {
            self.free = self.node(id).lower;
            *self.node_mut(id) = node;
            id
        } else {
            assert!(
                self.nodes.len() < self.nodes.capacity(),
                "reserve before publishing a VMA"
            );
            self.nodes.push(node);
            VmaId(NonZeroUsize::new(self.nodes.len()).unwrap())
        }
    }

    fn insert_at(&mut self, root: Link, id: VmaId, lower: Link, higher: Link) -> VmaId {
        let Some(root) = root else {
            debug_assert!(lower.is_none_or(|lower| self.get(lower).end.as_u64() <= self.start(id)));
            debug_assert!(higher.is_none_or(|higher| self.get(id).end.as_u64() <= self.start(higher)));
            self.node_mut(id).lower = lower;
            self.node_mut(id).higher = higher;
            self.link(lower, Some(id));
            self.link(Some(id), higher);
            return id;
        };
        step();
        if self.start(id) < self.start(root) {
            let left = self.insert_at(self.node(root).left, id, lower, Some(root));
            self.node_mut(root).left = Some(left);
        } else {
            let right = self.insert_at(self.node(root).right, id, Some(root), higher);
            self.node_mut(root).right = Some(right);
        }
        self.balance(root)
    }

    fn link(&mut self, lower: Link, higher: Link) {
        if let Some(id) = lower {
            self.node_mut(id).higher = higher;
        }
        if let Some(id) = higher {
            self.node_mut(id).lower = lower;
        } else {
            self.highest = lower;
        }
    }

    fn edit(&mut self, id: VmaId, edit: impl FnOnce(&mut Vma)) {
        let vma = self.node_mut(id).vma.as_mut().expect("live VMA slot");
        let old = usage(vma);
        edit(vma);
        let new = usage(vma);
        self.bytes = self.bytes - old.0 + new.0;
        self.data_bytes = self.data_bytes - old.1 + new.1;
    }

    pub(crate) fn set_end(&mut self, id: VmaId, end: u64) {
        self.edit(id, |vma| vma.end = RangeEnd::new(end));
    }

    /// The file side of a VMA, which no figure kept here depends on.
    pub(crate) fn backing_mut(&mut self, id: VmaId) -> Option<&mut super::file_map::Binding> {
        self.node_mut(id).vma.as_mut().and_then(|vma| vma.backing.as_mut())
    }

    pub(crate) fn set_prot(&mut self, id: VmaId, prot: Protection) {
        self.edit(id, |vma| vma.prot = prot);
    }

    pub(crate) fn clear_reservation(&mut self, id: VmaId) {
        self.node_mut(id)
            .vma
            .as_mut()
            .expect("live VMA slot")
            .reservation = 0;
    }

    pub(crate) fn detach_shm(&mut self, id: VmaId) {
        self.node_mut(id).vma.as_mut().expect("live VMA slot").shm = None;
    }

    pub(crate) fn detach_all_shm(&mut self) {
        let mut cursor = self.highest;
        while let Some(id) = cursor {
            cursor = self.node(id).lower;
            self.detach_shm(id);
        }
    }

    /// Change an anonymous part, keeping its ID and attachment. Moving the
    /// start within the old VMA preserves its order in the search tree.
    pub(crate) fn protect_anon(&mut self, id: VmaId, start: u64, end: u64, prot: Protection) {
        step();
        let old = self.get(id);
        let prefix = (old.start.as_u64() < start).then(|| old.piece(old.start, RangeEnd::new(start)));
        let suffix = (end < old.end.as_u64()).then(|| old.piece(addr(end), old.end));
        self.edit(id, |vma| {
            *vma = vma.replacement_piece(addr(start), RangeEnd::new(end));
            vma.prot = prot;
        });
        for piece in prefix.into_iter().chain(suffix) {
            self.insert(piece);
        }
    }

    /// Remove overlapping VMAs after their pages and file bindings have been
    /// dealt with. A trimmed edge can only be anonymous (file edges were
    /// isolated by the caller). Report the removed coverage to mmap placement.
    pub(crate) fn unmap(&mut self, start: u64, end: u64, mut removed: impl FnMut(u64, u64)) {
        if start >= end {
            return;
        }
        let first = self.first_overlap(start).filter(|&id| self.start(id) < end);
        let Some(first) = first else { return };
        let last = self.floor(end - 1).expect("nonempty run of VMAs");
        let first_key = self.start(first);
        let (left, tail) = self.split(self.root, first_key);
        let (cut, right) = self.split(tail, end);
        debug_assert!(cut.is_some());

        let lower = self.node(first).lower;
        let higher = self.node(last).higher;
        self.link(lower, higher);
        self.root = self.concat(left, right);

        let mut cursor = Some(last);
        while let Some(id) = cursor {
            step();
            cursor = if id == first {
                None
            } else {
                self.node(id).lower
            };
            let vma = self.release(id);
            let (vstart, vend) = (vma.start.as_u64(), vma.end.as_u64());
            let prefix = (vstart < start).then(|| vma.piece(vma.start, RangeEnd::new(start)));
            let suffix = (end < vend).then(|| vma.piece(addr(end), vma.end));
            drop(vma);
            for piece in suffix.into_iter().chain(prefix) {
                self.insert(piece);
            }
            removed(vstart.max(start), vend.min(end));
        }
    }

    pub(crate) fn remove(&mut self, id: VmaId) -> Vma {
        let start = self.start(id);
        let (left, tail) = self.split(self.root, start);
        let (_, right) = self.split(tail, start + 1);
        self.link(self.node(id).lower, self.node(id).higher);
        self.root = self.concat(left, right);
        self.release(id)
    }

    fn release(&mut self, id: VmaId) -> Vma {
        let free = self.free;
        let node = self.node_mut(id);
        let vma = node.vma.take().expect("live VMA slot");
        node.lower = free;
        self.free = Some(id);
        let (bytes, data_bytes) = usage(&vma);
        self.bytes -= bytes;
        self.data_bytes -= data_bytes;
        self.len -= 1;
        vma
    }

    fn height(&self, id: Link) -> u8 {
        id.map_or(0, |id| self.node(id).height)
    }

    fn update_height(&mut self, root: VmaId) {
        let node = self.node(root);
        self.node_mut(root).height = 1 + self.height(node.left).max(self.height(node.right));
    }

    fn slope(&self, root: VmaId) -> i16 {
        let node = self.node(root);
        i16::from(self.height(node.left)) - i16::from(self.height(node.right))
    }

    fn rotate_left(&mut self, root: VmaId) -> VmaId {
        let right = self.node(root).right.unwrap();
        self.node_mut(root).right = self.node(right).left;
        self.node_mut(right).left = Some(root);
        self.update_height(root);
        self.update_height(right);
        right
    }

    fn rotate_right(&mut self, root: VmaId) -> VmaId {
        let left = self.node(root).left.unwrap();
        self.node_mut(root).left = self.node(left).right;
        self.node_mut(left).right = Some(root);
        self.update_height(root);
        self.update_height(left);
        left
    }

    fn balance(&mut self, root: VmaId) -> VmaId {
        if self.slope(root) > 1 {
            let left = self.node(root).left.unwrap();
            if self.slope(left) < 0 {
                self.node_mut(root).left = Some(self.rotate_left(left));
            }
            self.rotate_right(root)
        } else if self.slope(root) < -1 {
            let right = self.node(root).right.unwrap();
            if self.slope(right) > 0 {
                self.node_mut(root).right = Some(self.rotate_right(right));
            }
            self.rotate_left(root)
        } else {
            self.update_height(root);
            root
        }
    }

    /// Join trees around a slot between their keys. Descend the taller side
    /// until the heights agree within one, then balance the returning path.
    fn join(&mut self, left: Link, pivot: VmaId, right: Link) -> VmaId {
        if self.height(left) > self.height(right) + 1 {
            let head = left.unwrap();
            step();
            self.node_mut(head).right = Some(self.join(self.node(head).right, pivot, right));
            self.balance(head)
        } else if self.height(right) > self.height(left) + 1 {
            let head = right.unwrap();
            step();
            self.node_mut(head).left = Some(self.join(left, pivot, self.node(head).left));
            self.balance(head)
        } else {
            self.node_mut(pivot).left = left;
            self.node_mut(pivot).right = right;
            self.update_height(pivot);
            pivot
        }
    }

    /// Partition at `key`, leaving linked neighbours alone. The joins'
    /// height differences telescope along the search path.
    fn split(&mut self, root: Link, key: u64) -> (Link, Link) {
        let Some(root) = root else {
            return (None, None);
        };
        step();
        let (left, right) = (self.node(root).left, self.node(root).right);
        if self.start(root) < key {
            let (lower, upper) = self.split(right, key);
            (Some(self.join(left, root, lower)), upper)
        } else {
            let (lower, upper) = self.split(left, key);
            (lower, Some(self.join(upper, root, right)))
        }
    }

    fn concat(&mut self, left: Link, right: Link) -> Link {
        let (Some(_), Some(mut first)) = (left, right) else {
            return left.or(right);
        };
        while let Some(id) = self.node(first).left {
            step();
            first = id;
        }
        let (_, rest) = self.split(right, self.start(first) + 1);
        Some(self.join(left, first, rest))
    }
}

fn addr(address: u64) -> VirtAddr {
    VirtAddr::new(address)
}

fn counts_as_data(vma: &Vma) -> bool {
    vma.flags.contains(MmapFlags::PRIVATE) && vma.prot.contains(Protection::WRITE)
}

fn usage(vma: &Vma) -> (u64, u64) {
    let bytes = vma.size();
    (bytes, if counts_as_data(vma) { bytes } else { 0 })
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
mod tests {
    use super::*;

    const PAGE: u64 = 4096;
    const MAPPINGS: usize = 10_000;
    const BASE: u64 = 0x10_0000;

    fn measured<T>(run: impl FnOnce() -> T) -> (T, usize) {
        STEPS.with(|steps| {
            steps.set(0);
            let result = run();
            (result, steps.get())
        })
    }

    fn private(start: u64, end: u64, prot: Protection) -> Vma {
        Vma::new(addr(start), RangeEnd::new(end), prot, MmapFlags::PRIVATE)
    }

    /// The last pages of user memory, on x86-64 up to an end that is no
    /// address: what exec, mmap, munmap, and mprotect do with each range of
    /// them, for an address type that refuses such an end.
    #[test]
    fn the_last_pages_of_user_memory_are_mapped_split_and_removed() {
        use crate::memory::layout::USER_STACK_REGION_END as END;
        use crate::memory::vma::user_pages;
        assert!(VirtAddr::try_new(END).is_err() && VirtAddr::try_new(END - 1).is_ok());
        let pages = [END - 4 * PAGE, END - 3 * PAGE, END - 2 * PAGE, END - PAGE, END];
        let ranges = || (0..4).flat_map(|from| (from + 1..5).map(move |to| (pages[from], pages[to])));
        for (start, end) in ranges() {
            assert_eq!(user_pages(start, end - start), Some(start..end));
            assert_eq!(user_pages(start, end - start - PAGE + 1), Some(start..end), "part of a page");
            for (from, to) in ranges().filter(|&(from, to)| from < end && start < to) {
                let (from, to) = (from.max(start), to.min(end));
                let whole = || {
                    let mut vmas = VmaIndex::new();
                    vmas.try_reserve(4).unwrap();
                    let id = vmas.insert(private(start, end, Protection::WRITE));
                    (vmas, id)
                };
                let (mut vmas, _) = whole();
                assert!(vmas.find(end - 1).is_some_and(|vma| vma.contains(addr(end - 1)) && vma.size() == end - start));
                vmas.unmap(from, to, |_, _| {});
                assert_eq!(vmas.bytes(), end - start - (to - from));
                let mut at = start;
                while at < end {
                    assert_eq!(vmas.find(at).is_none(), (from..to).contains(&at), "{at:#x}");
                    at += PAGE;
                }
                let (mut vmas, id) = whole();
                vmas.protect_anon(id, from, to, Protection::READ);
                assert_eq!((vmas.bytes(), vmas.data_bytes()), (end - start, end - start - (to - from)));
                let (mut vmas, id) = whole();
                vmas.set_end(id, to);
                assert_eq!(vmas.get(id).end.as_u64(), to);
            }
        }
        for (start, length) in [
            (END - PAGE, PAGE + 1),
            (END - PAGE, 2 * PAGE),
            (END, 1),
            (END + PAGE, PAGE),
            (0, END + 1),
            (PAGE, u64::MAX),
            (u64::MAX - PAGE + 1, PAGE),
        ] {
            assert_eq!(user_pages(start, length), None, "{start:#x} + {length:#x}");
        }
        assert_eq!(user_pages(0, END), Some(0..END));
    }

    fn sparse_mappings() -> VmaIndex {
        let mut vmas = VmaIndex::new();
        vmas.try_reserve(MAPPINGS + 3).unwrap();
        for i in (0..MAPPINGS).rev() {
            let start = BASE + i as u64 * 4 * PAGE;
            vmas.insert(private(start, start + 2 * PAGE, Protection::WRITE));
        }
        vmas
    }

    #[test]
    fn mapping_queries_visit_only_the_range() {
        let vmas = sparse_mappings();
        let address = BASE + 20 * PAGE;
        let ((overlap, data), mmap) = measured(|| vmas.covered_bytes(address, address + PAGE));
        let (parts, munmap) = measured(|| vmas.overlapping(address, address + PAGE).count());
        let (found, mprotect) = measured(|| vmas.find(address).unwrap().start.as_u64());
        assert_eq!((overlap, data, parts, found), (PAGE, PAGE, 1, address));
        println!("VMA query steps over {MAPPINGS} mappings: mmap {mmap}, munmap {munmap}, mprotect {mprotect}");
        assert!(mmap <= 64 && munmap <= 64 && mprotect <= 64);
    }

    #[test]
    fn contiguous_edits_visit_the_range_with_one_tree_descent() {
        let mut vmas = sparse_mappings();
        let start = BASE + 20 * PAGE;
        let count = 400;
        let end = start + count * 4 * PAGE;
        let (_, protect) = measured(|| {
            let mut id = vmas.first_overlap(start);
            while let Some(current) = id {
                let vma = vmas.get(current);
                let (from, to) = (vma.start.as_u64(), vma.end.as_u64());
                if from >= end {
                    break;
                }
                id = vmas.higher(current);
                vmas.protect_anon(current, from, to, Protection::READ);
            }
        });
        assert_eq!(vmas.data_bytes(), (MAPPINGS as u64 - count) * 2 * PAGE);
        let (_, unmap) = measured(|| vmas.unmap(start, end, |_, _| {}));
        assert_eq!(vmas.len(), MAPPINGS - count as usize);
        assert_eq!(vmas.bytes(), vmas.data_bytes());
        println!(
            "VMA edit steps for {count} of {MAPPINGS} mappings: mprotect {protect}, munmap {unmap}"
        );
        assert!(protect <= 2 * count as usize + 64);
        assert!(unmap <= count as usize + 128);
    }

    #[test]
    fn split_replace_and_reuse_slots_keep_order_and_charges() {
        use crate::ipc::shmem::ShmMapping;

        let mut vmas = VmaIndex::new();
        vmas.try_reserve(8).unwrap();
        let a = BASE;
        let b = a + 10 * PAGE;
        let c = b + 10 * PAGE;
        vmas.insert(private(c, c + PAGE, Protection::READ));
        let mut original = private(a, a + 4 * PAGE, Protection::WRITE);
        original.shm = Some(ShmMapping);
        original.shm_offset = 8 * PAGE;
        original.reservation = 42;
        let original_id = vmas.insert(original);
        let file_head = vmas.insert(private(b, b + 2 * PAGE, Protection::READ));
        vmas.protect_anon(original_id, a + PAGE, a + 3 * PAGE, Protection::READ);

        // The file split/rollback uses these primitives. File bindings are
        // independent of slot position, even across inserting another tail.
        vmas.set_end(file_head, b + PAGE);
        let tail = vmas.insert(private(b + PAGE, b + 2 * PAGE, Protection::READ));
        assert_eq!(vmas.higher(file_head), Some(tail));
        vmas.set_prot(tail, Protection::WRITE);
        assert_eq!(vmas.data_bytes(), 3 * PAGE);
        let end = vmas.remove(tail).end.as_u64();
        vmas.set_end(file_head, end);
        assert_eq!(vmas.data_bytes(), 2 * PAGE);

        // Fixed replacement cuts the far end of the protected middle and
        // the beginning of a different VMA, with a hole between them.
        let mut removed = Vec::new();
        vmas.unmap(a + 2 * PAGE, b + PAGE, |from, to| removed.push((from, to)));
        assert_eq!(
            removed,
            vec![
                (b, b + PAGE),
                (a + 3 * PAGE, a + 4 * PAGE),
                (a + 2 * PAGE, a + 3 * PAGE)
            ]
        );
        assert_eq!(
            vmas.hole_bounds(a + 2 * PAGE, b + PAGE, u64::MAX),
            a + 2 * PAGE..b + PAGE
        );
        let replacement = Vma::new(
            addr(a + 2 * PAGE),
            RangeEnd::new(b + PAGE),
            Protection::WRITE,
            MmapFlags::SHARED,
        );
        vmas.insert(replacement);
        assert_eq!(vmas.bytes(), 13 * PAGE);
        assert_eq!(vmas.data_bytes(), PAGE);
        let starts: Vec<_> = vmas.iter().map(|vma| vma.start.as_u64()).collect();
        assert_eq!(starts, [c, b + PAGE, a + 2 * PAGE, a + PAGE, a]);
        let copy = vmas
            .try_copy(|vma| {
                Ok(vma
                    .flags
                    .contains(MmapFlags::PRIVATE)
                    .then(|| private(vma.start.as_u64(), vma.end.as_u64(), vma.prot)))
            })
            .unwrap();
        assert_eq!((copy.bytes(), copy.data_bytes()), (4 * PAGE, PAGE));
        assert_eq!(
            copy.iter()
                .map(|vma| vma.start.as_u64())
                .collect::<Vec<_>>(),
            [c, b + PAGE, a + PAGE, a]
        );
        assert!(copy.find(a + 2 * PAGE).is_none());
        assert!(copy.find(b + PAGE).is_some());
        let piece = vmas.find(a + PAGE).unwrap();
        assert_eq!((piece.shm_offset, piece.reservation), (9 * PAGE, 42));
        assert!(piece.shm.is_some());
        let piece = vmas.containing(a + PAGE).unwrap();
        vmas.clear_reservation(piece);
        vmas.detach_all_shm();
        assert_eq!(vmas.get(piece).reservation, 0);
        assert!(vmas.get(piece).shm.is_none());
        vmas.clear();
        assert!(vmas.is_empty());
        assert_eq!((vmas.bytes(), vmas.data_bytes()), (0, 0));
    }
}
