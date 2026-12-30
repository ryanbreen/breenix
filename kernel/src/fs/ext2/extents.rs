//! Files whose blocks are in a tree of extents (Linux kernel documentation, "ext4
//! Data Structures and Algorithms", "Extent Tree"), as ext4 has them.
//!
//! An extent is a run of blocks of the file that is one run on the disk too. The
//! root of the tree is in the inode and has four entries. A full node is split, and
//! a full root moves to a block of its own, which makes the tree one level deeper.
//! An entry above the leaves has the first block of the node that it leads to, as
//! e2fsck wants it, so a node that gets a new first entry changes those above it.
//!
//! An extent can be reserved: it has its place on the disk and reads as zeros,
//! whatever is there, until it is written (`mark_written`).
//!
//! Each change is one node, but for a split. There the new node comes first, then
//! what leads to it, and the old one loses its entries last. So also without a
//! journal a loss of power leaves each block of the file where it is found.

use super::ext4::{long, sum, word};
use super::file::{allocation_error, read_ext2_block, write_ext2_block_as, Seen, TailBatch};
use super::{block_group, Ext2BlockGroupDesc, Ext2Inode, Ext2Superblock};
use crate::block::{write_behind::Role, BlockDevice, BlockError};
use alloc::vec::Vec;

/// What a tree that is not whole is told by. The device has it for nothing that a
/// sound tree asks for.
pub(super) const DAMAGED: BlockError = BlockError::OutOfBounds;

const MAGIC: u32 = 0xf30a;
/// The header of a node, and each entry.
const ENTRY: usize = 12;
/// The root in an inode.
const ROOT: usize = 60;
/// "The extent tree can be at most 5 levels deep."
const DEEPEST: usize = 5;
/// The most blocks of an extent. The length of a reserved one is so much more, and
/// it has one block less at most.
const MOST: u32 = 32_768;
/// Behind the last block that a file can have.
const END: u64 = 1 << 32;

/// What a file has at a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Place {
    Hole,
    /// It has its place, and reads as zeros.
    Reserved(u32),
    Written(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Extent {
    pub logical: u32,
    pub start: u32,
    pub count: u32,
    pub written: bool,
}

impl Extent {
    /// Entry `number` of a leaf, counted from 1. An error if it is none of this
    /// filesystem.
    fn read(node: &[u8], number: usize, superblock: &Ext2Superblock) -> Result<Self, BlockError> {
        let entry = &node[ENTRY * number..][..ENTRY];
        let (count, written) = match word(entry, 4) {
            0 => return Err(DAMAGED),
            count @ ..=MOST => (count, true),
            count => (count - MOST, false),
        };
        let (logical, start) = (long(entry, 0), u64::from(long(entry, 8)) | u64::from(word(entry, 6)) << 32);
        if start <= u64::from(superblock.s_first_data_block) || start + u64::from(count) > u64::from(superblock.s_blocks_count) {
            return Err(DAMAGED);
        }
        Ok(Self { logical, start: start as u32, count, written })
    }

    fn write(&self, node: &mut [u8], number: usize) {
        let entry = &mut node[ENTRY * number..][..ENTRY];
        entry[..4].copy_from_slice(&self.logical.to_le_bytes());
        let count = self.count + if self.written { 0 } else { MOST };
        entry[4..6].copy_from_slice(&(count as u16).to_le_bytes());
        entry[6..8].fill(0);
        entry[8..].copy_from_slice(&self.start.to_le_bytes());
    }

    /// The two as one, if `next` goes on where this ends.
    fn with(&self, next: &Self) -> Option<Self> {
        let count = self.count + next.count;
        let is_one = self.written == next.written
            && u64::from(self.logical) + u64::from(self.count) == u64::from(next.logical)
            && self.start + self.count == next.start
            && count <= if self.written { MOST } else { MOST - 1 };
        is_one.then_some(Self { count, ..*self })
    }

    /// Its first `count` blocks, and the others.
    fn split(&self, count: u32) -> (Self, Self) {
        let rest = Self { logical: self.logical + count, start: self.start + count, count: self.count - count, ..*self };
        (Self { count, ..*self }, rest)
    }
}

fn set_word(node: &mut [u8], at: usize, value: usize) {
    node[at..at + 2].copy_from_slice(&(value as u16).to_le_bytes());
}

fn entries(node: &[u8]) -> usize { word(node, 2) as usize }

fn most(node: &[u8]) -> usize { word(node, 4) as usize }

fn key(node: &[u8], number: usize) -> u32 { long(node, ENTRY * number) }

/// Whether `node`, all bytes of one, is one of `depth`.
fn check(node: &[u8], depth: usize) -> Result<(), BlockError> {
    let is_one = word(node, 0) == MAGIC
        && word(node, 6) as usize == depth
        && entries(node) <= most(node)
        && ENTRY * (most(node) + 1) <= node.len();
    if is_one { Ok(()) } else { Err(DAMAGED) }
}

/// The block that entry `number` of an inner node leads to.
fn child(node: &[u8], number: usize, superblock: &Ext2Superblock) -> Result<u32, BlockError> {
    let entry = &node[ENTRY * number..][..ENTRY];
    let block = u64::from(long(entry, 4)) | u64::from(word(entry, 8)) << 32;
    if block <= u64::from(superblock.s_first_data_block) || block >= u64::from(superblock.s_blocks_count) {
        return Err(DAMAGED);
    }
    Ok(block as u32)
}

fn lead(node: &mut [u8], number: usize, logical: u32, block: u32) {
    let entry = &mut node[ENTRY * number..][..ENTRY];
    entry[..4].copy_from_slice(&logical.to_le_bytes());
    entry[4..8].copy_from_slice(&block.to_le_bytes());
    entry[8..].fill(0);
}

/// Make room for entry `number`.
fn open(node: &mut [u8], number: usize) {
    let count = entries(node);
    node.copy_within(ENTRY * number..ENTRY * (count + 1), ENTRY * (number + 1));
    set_word(node, 2, count + 1);
}

/// Take entry `number` out.
fn close(node: &mut [u8], number: usize) {
    let count = entries(node);
    node.copy_within(ENTRY * (number + 1)..ENTRY * (count + 1), ENTRY * number);
    node[ENTRY * count..ENTRY * (count + 1)].fill(0);
    set_word(node, 2, count - 1);
}

/// The last entry whose first block is not behind `logical`, or 0.
fn last_before(node: &[u8], logical: u32) -> usize {
    let (mut low, mut high) = (0, entries(node));
    while low < high {
        let middle = (low + high).div_ceil(2);
        if key(node, middle) <= logical { low = middle } else { high = middle - 1 }
    }
    low
}

/// The root of a file without a block.
const EMPTY: [u32; 15] = {
    let mut root = [0; 15];
    root[0] = MAGIC;
    root[1] = 4;
    root
};

impl Ext2Inode {
    /// Have the blocks of a new file in a tree of extents, which has none yet.
    pub(super) fn begin_extents(&mut self) {
        self.i_flags |= super::ext4::EXTENTS;
        self.i_block = EMPTY;
    }

    /// Give a new file that has no block its first one.
    pub(super) fn first_extent(&mut self, start: u32) {
        let mut root = self.root();
        set_word(&mut root, 2, 1);
        Extent { logical: 0, start, count: 1, written: true }.write(&mut root, 1);
        self.put_root(&root);
    }

    fn root(&self) -> [u8; ROOT] {
        let mut root = [0; ROOT];
        for (bytes, word) in root.chunks_exact_mut(4).zip(self.i_block) {
            bytes.copy_from_slice(&word.to_le_bytes());
        }
        root
    }

    fn put_root(&mut self, root: &[u8]) {
        let mut words = [0; 15];
        for (word, bytes) in words.iter_mut().zip(root.chunks_exact(4)) {
            *word = long(bytes, 0);
        }
        self.i_block = words;
    }
}

fn read_node<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, block: u32, depth: usize, node: &mut [u8],
) -> Result<(), BlockError> {
    read_ext2_block(device, block, node.len(), node)?;
    check(node, depth)?;
    if let Some(seed) = inode.seed(superblock) {
        let tail = ENTRY * (most(node) + 1);
        if tail + 4 > node.len() || sum(seed, &[&node[..tail]]) != long(node, tail) {
            return Err(DAMAGED);
        }
    }
    Ok(())
}

fn finish(inode: &Ext2Inode, superblock: &Ext2Superblock, node: &mut [u8]) {
    if let Some(seed) = inode.seed(superblock) {
        let tail = ENTRY * (most(node) + 1);
        let sum = sum(seed, &[&node[..tail]]);
        node[tail..tail + 4].copy_from_slice(&sum.to_le_bytes());
    }
}

/// Write a node: into the inode if `block` is 0.
fn write_node<B: BlockDevice + ?Sized>(
    device: &B, inode: &mut Ext2Inode, superblock: &Ext2Superblock, role: Role, block: u32, node: &mut [u8],
) -> Result<(), BlockError> {
    if block == 0 {
        inode.put_root(&node[..ROOT]);
        return Ok(());
    }
    finish(inode, superblock, node);
    write_ext2_block_as(device, role, block, node.len(), node)
}

/// The way from the root to a leaf.
struct Path {
    depth: usize,
    /// The node of each level, 0 for the root.
    blocks: [u32; DEEPEST + 1],
    /// Its entry that the way goes by, and in the leaf the last one that does not
    /// begin behind the block that was looked for, or 0.
    at: [usize; DEEPEST + 1],
    /// Whether it has room for one more.
    room: [bool; DEEPEST + 1],
    /// The first block that belongs to the next leaf.
    end: u64,
}

/// Go to the leaf for block `logical`, which then is the first `Path::size` bytes
/// of `node`.
fn descend<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, logical: u32, node: &mut [u8; 4096],
) -> Result<Path, BlockError> {
    let size = superblock.block_size();
    node[..ROOT].copy_from_slice(&inode.root());
    let depth = word(node, 6) as usize;
    if depth > DEEPEST {
        return Err(DAMAGED);
    }
    check(&node[..ROOT], depth)?;
    let mut path = Path { depth, blocks: [0; DEEPEST + 1], at: [0; DEEPEST + 1], room: [false; DEEPEST + 1], end: END };
    for level in 0..=depth {
        let at = last_before(&node[..], logical);
        path.room[level] = entries(&node[..]) < most(&node[..]);
        if at < entries(&node[..]) && key(&node[..], at + 1) > logical {
            path.end = path.end.min(key(&node[..], at + 1).into());
        }
        path.at[level] = at;
        if level < depth {
            if entries(&node[..]) == 0 {
                return Err(DAMAGED);
            }
            path.at[level] = at.max(1);
            let next = child(&node[..], at.max(1), superblock)?;
            path.blocks[level + 1] = next;
            read_node(device, inode, superblock, next, depth - level - 1, &mut node[..size])?;
        }
    }
    Ok(path)
}

impl Path {
    /// The bytes of the node at `level`.
    fn size(&self, level: usize, superblock: &Ext2Superblock) -> usize {
        if level == 0 { ROOT } else { superblock.block_size() }
    }

    /// Read the node at `level` again.
    fn read<B: BlockDevice + ?Sized>(
        &self, device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, level: usize, node: &mut [u8],
    ) -> Result<(), BlockError> {
        if level == 0 {
            node[..ROOT].copy_from_slice(&inode.root());
            return Ok(());
        }
        read_node(device, inode, superblock, self.blocks[level], self.depth - level, &mut node[..superblock.block_size()])
    }
}

/// What the file has at block `logical`, and for how many blocks from there on the
/// same holds.
pub(super) fn find<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, logical: u32,
) -> Result<(Place, u32), BlockError> {
    let mut node = [0; 4096];
    let path = descend(device, inode, superblock, logical, &mut node)?;
    let left = (path.end - u64::from(logical)).min(u32::MAX.into()) as u32;
    let at = path.at[path.depth];
    if at == 0 {
        return Ok((Place::Hole, left));
    }
    let extent = Extent::read(&node, at, superblock)?;
    let within = logical - extent.logical;
    if within >= extent.count {
        return Ok((Place::Hole, left));
    }
    let place = if extent.written { Place::Written } else { Place::Reserved };
    Ok((place(extent.start + within), left.min(extent.count - within)))
}

/// `find` for one who reads: where the block is, or None for one that reads as
/// zeros.
pub(super) fn run<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, logical: u32,
) -> Result<(Option<u32>, u32), BlockError> {
    let (place, count) = find(device, inode, superblock, logical)?;
    Ok((if let Place::Written(block) = place { Some(block) } else { None }, count))
}

/// The block of the disk that is the best place for block `logical` of the file:
/// behind the one before it, or near the inode.
pub(super) fn goal<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, logical: u32,
) -> Result<u32, BlockError> {
    let mut node = [0; 4096];
    let path = descend(device, inode, superblock, logical, &mut node)?;
    if let at @ 1.. = path.at[path.depth] {
        let before = Extent::read(&node, at, superblock)?;
        // A hole that is filled later has its room there, too.
        return Ok(before.start.saturating_add(logical - before.logical));
    }
    let group = { inode.i_osd1 }.saturating_sub(1) / superblock.s_inodes_per_group;
    Ok(superblock.s_first_data_block + group.saturating_mul(superblock.s_blocks_per_group))
}

/// Give the file `new`, where it has a hole. When the disk is full, or memory is,
/// the file has none of it.
pub(super) fn insert<B: BlockDevice + ?Sized>(
    device: &B, inode: &mut Ext2Inode, superblock: &Ext2Superblock, groups: &mut [Ext2BlockGroupDesc], new: Extent,
) -> Result<(), BlockError> {
    let mut node = [0; 4096];
    loop {
        let path = descend(device, inode, superblock, new.logical, &mut node)?;
        let (level, at) = (path.depth, path.at[path.depth]);
        let leaf = &mut node[..path.size(level, superblock)];
        let left = if at > 0 { Extent::read(leaf, at, superblock)?.with(&new) } else { None };
        let right = if at < entries(leaf) { new.with(&Extent::read(leaf, at + 1, superblock)?) } else { None };
        if let Some(joined) = left {
            joined.write(leaf, at);
        } else if let Some(joined) = right {
            joined.write(leaf, at + 1);
        } else if path.room[level] {
            open(leaf, at + 1);
            new.write(leaf, at + 1);
        } else {
            split(device, inode, superblock, groups, &path, &mut node)?;
            continue;
        }
        write_node(device, inode, superblock, Role::Pointers, path.blocks[level], leaf)?;
        return if at == 0 { lower(device, inode, superblock, &path, new.logical, &mut node) } else { Ok(()) };
    }
}

/// The leaf of `path` begins with `logical` now: say so above it.
fn lower<B: BlockDevice + ?Sized>(
    device: &B, inode: &mut Ext2Inode, superblock: &Ext2Superblock, path: &Path, logical: u32, node: &mut [u8; 4096],
) -> Result<(), BlockError> {
    for level in (0..path.depth).rev() {
        path.read(device, inode, superblock, level, node)?;
        let node = &mut node[..path.size(level, superblock)];
        if key(node, path.at[level]) <= logical {
            break;
        }
        node[ENTRY * path.at[level]..][..4].copy_from_slice(&logical.to_le_bytes());
        write_node(device, inode, superblock, Role::Pointers, path.blocks[level], node)?;
        if path.at[level] != 1 {
            break;
        }
    }
    Ok(())
}

/// Make room on the way of `path`, whose leaf is full, at the lowest level where
/// that can be: half of a full node goes to a new one, or its last entry if the way
/// goes by the end, so that a file that grows has full nodes.
fn split<B: BlockDevice + ?Sized>(
    device: &B, inode: &mut Ext2Inode, superblock: &Ext2Superblock, groups: &mut [Ext2BlockGroupDesc], path: &Path,
    node: &mut [u8; 4096],
) -> Result<(), BlockError> {
    let size = superblock.block_size();
    let above = (0..path.depth).rev().find(|level| path.room[*level]);
    if above.is_none() && path.depth == DEEPEST {
        return Err(BlockError::NoSpace);
    }
    let beside = path.blocks[path.depth].max(1);
    let (new, _) = block_group::allocate_run(device, superblock, groups, beside, 1, false).map_err(allocation_error)?;
    inode.add_blocks(superblock, 1);
    let Some(above) = above else {
        // The root moves down.
        node[ROOT..].fill(0);
        path.read(device, inode, superblock, 0, node)?;
        let first = key(&node[..], 1);
        set_word(&mut node[..], 4, (size - ENTRY) / ENTRY);
        write_node(device, inode, superblock, Role::Data, new, &mut node[..size])?;
        let mut root = [0; ROOT];
        root[..2].copy_from_slice(&(MAGIC as u16).to_le_bytes());
        set_word(&mut root, 2, 1);
        set_word(&mut root, 4, 4);
        set_word(&mut root, 6, path.depth + 1);
        lead(&mut root, 1, first, new);
        inode.put_root(&root);
        return Ok(());
    };
    let level = above + 1;
    path.read(device, inode, superblock, level, node)?;
    let count = entries(&node[..]);
    let kept = if path.at[level] >= count { count - 1 } else { count / 2 };
    let first = key(&node[..], kept + 1);
    node.copy_within(ENTRY * (kept + 1)..ENTRY * (count + 1), ENTRY);
    node[ENTRY * (count - kept + 1)..].fill(0);
    set_word(&mut node[..], 2, count - kept);
    write_node(device, inode, superblock, Role::Data, new, &mut node[..size])?;

    path.read(device, inode, superblock, above, node)?;
    let upper = &mut node[..path.size(above, superblock)];
    open(upper, path.at[above] + 1);
    lead(upper, path.at[above] + 1, first, new);
    write_node(device, inode, superblock, Role::Pointers, path.blocks[above], upper)?;
    if above == 0 {
        // The old node goes on to have all until the root is on the disk.
        inode.write_to(device, inode.i_osd1, superblock, groups)?;
    }
    path.read(device, inode, superblock, level, node)?;
    node[ENTRY * (kept + 1)..].fill(0);
    set_word(&mut node[..], 2, kept);
    write_node(device, inode, superblock, Role::Alone, path.blocks[level], &mut node[..size])
}

/// `count` blocks from `logical` on, which are part of one reserved extent, have
/// their bytes now. When there is no room for what this needs, nothing has changed.
pub(super) fn mark_written<B: BlockDevice + ?Sized>(
    device: &B, inode: &mut Ext2Inode, superblock: &Ext2Superblock, groups: &mut [Ext2BlockGroupDesc], logical: u32, count: u32,
) -> Result<(), BlockError> {
    let mut node = [0; 4096];
    loop {
        let path = descend(device, inode, superblock, logical, &mut node)?;
        let (level, at) = (path.depth, path.at[path.depth]);
        let leaf = &mut node[..path.size(level, superblock)];
        if at == 0 {
            return Err(DAMAGED);
        }
        let all = Extent::read(leaf, at, superblock)?;
        let within = logical - all.logical;
        if all.written || within + count > all.count {
            return Err(DAMAGED);
        }
        let (before, rest) = all.split(within);
        let (mut now, after) = rest.split(count);
        now.written = true;
        // What is written joins what lies beside it.
        let left = if at > 1 && before.count == 0 { Extent::read(leaf, at - 1, superblock)?.with(&now) } else { None };
        let is_first = left.is_none();
        if let Some(joined) = left {
            now = joined;
        }
        let right = if at < entries(leaf) && after.count == 0 { now.with(&Extent::read(leaf, at + 1, superblock)?) } else { None };
        let is_last = right.is_none();
        if let Some(joined) = right {
            now = joined;
        }
        let parts = usize::from(before.count != 0) + 1 + usize::from(after.count != 0);
        let old = 1 + usize::from(!is_first) + usize::from(!is_last);
        if entries(leaf) + parts > most(leaf) + old {
            split(device, inode, superblock, groups, &path, &mut node)?;
            continue;
        }
        let first = if is_first { at } else { at - 1 };
        for _ in 0..old {
            close(leaf, first);
        }
        for part in [after, now, before].iter().filter(|part| part.count != 0) {
            open(leaf, first);
            part.write(leaf, first);
        }
        return write_node(device, inode, superblock, Role::Pointers, path.blocks[level], leaf);
    }
}

/// Go through a tree: `visit` gets each run of blocks, and each node, and
/// says whether to go on. A tree whose entries are in no order is damaged.
pub(super) fn walk<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, visit: &mut dyn FnMut(u32, u32) -> Result<bool, BlockError>,
) -> Result<(), BlockError> {
    fn go<B: BlockDevice + ?Sized>(
        device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, node: &[u8], depth: usize, mut from: u64, end: u64,
        visit: &mut dyn FnMut(u32, u32) -> Result<bool, BlockError>,
    ) -> Result<bool, BlockError> {
        let count = entries(node);
        for number in 1..=count {
            let first = u64::from(key(node, number));
            if first < from || first >= end {
                return Err(DAMAGED);
            }
            let next = if number < count { key(node, number + 1).into() } else { end };
            if depth == 0 {
                let extent = Extent::read(node, number, superblock)?;
                from = first + u64::from(extent.count);
                if from > end {
                    return Err(DAMAGED);
                }
                if !visit(extent.start, extent.count)? {
                    return Ok(false);
                }
                continue;
            }
            from = first + 1;
            let block = child(node, number, superblock)?;
            if !visit(block, 1)? {
                return Ok(false);
            }
            let mut below = Vec::new();
            below.try_reserve_exact(superblock.block_size()).map_err(|_| BlockError::OutOfMemory)?;
            below.resize(superblock.block_size(), 0);
            read_node(device, inode, superblock, block, depth - 1, &mut below)?;
            if !go(device, inode, superblock, &below, depth - 1, first, next, visit)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
    let root = inode.root();
    let depth = word(&root, 6) as usize;
    if depth > DEEPEST {
        return Err(DAMAGED);
    }
    check(&root, depth)?;
    go(device, inode, superblock, &root, depth, 0, END, visit).map(|_| ())
}

/// How many blocks the file has, its nodes among them, but no more than the disk.
pub(super) fn count<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock,
) -> Result<u32, BlockError> {
    let mut total = 0u32;
    walk(device, inode, superblock, &mut |_, count| {
        total = total.saturating_add(count);
        Ok(total < superblock.s_blocks_count)
    })?;
    Ok(total)
}

/// `file::tree_names` for a tree of extents.
pub(super) fn names<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock,
) -> Result<Result<usize, u32>, BlockError> {
    let attributes = inode.i_file_acl;
    let mut names = 0;
    let mut twice = None;
    if inode.root()[6..8] == [0; 2] {
        // Most files, with no memory and no read.
        let mut seen = [(attributes, u32::from(attributes != 0)); 5];
        let mut at = 0;
        walk(device, inode, superblock, &mut |start, count| {
            twice = seen[..=at].iter().find(|(first, length)| start < first + length && *first < start + count).map(|(first, _)| start.max(*first));
            at += 1;
            seen[at.min(4)] = (start, count);
            names += count as usize;
            Ok(twice.is_none())
        })?;
        return Ok(twice.map_or(Ok(names), Err));
    }
    let mut seen = Seen::new(superblock)?;
    if attributes != 0 && attributes < superblock.s_blocks_count {
        seen.first(attributes)?;
    }
    walk(device, inode, superblock, &mut |start, count| {
        for block in start..start + count {
            if !seen.first(block)? {
                twice = Some(block);
                return Ok(false);
            }
        }
        names += count as usize;
        Ok(true)
    })?;
    Ok(twice.map_or(Ok(names), Err))
}

/// The least limit with which `take_tail` surely takes something: a block, and each node
/// above it.
pub(super) const LEAST: usize = 1 + DEEPEST;

/// `file::take_tail_blocks` for a tree of extents: at most `limit` blocks from its
/// end, none of them before block `keep` of the file, and among them the nodes that
/// these leave empty.
pub(super) fn take_tail<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, limit: usize, keep: u64, batch: &mut TailBatch,
) -> Result<(), BlockError> {
    batch.blocks.try_reserve_exact(limit).map_err(|_| BlockError::OutOfMemory)?;
    batch.edits.try_reserve_exact(DEEPEST).map_err(|_| BlockError::OutOfMemory)?;
    let mut root = inode.root();
    let depth = word(&root, 6) as usize;
    if depth > DEEPEST {
        return Err(DAMAGED);
    }
    check(&root, depth)?;
    let mut budget = limit;
    batch.complete = true;
    trim(device, inode, superblock, &mut root, depth, keep, &mut budget, batch)?;
    if entries(&root) == 0 {
        set_word(&mut root, 6, 0);
    }
    let mut after = *inode;
    after.put_root(&root);
    batch.pointers = after.i_block;
    Ok(())
}

/// Whether `node` is another now. The batch is not complete when `budget` ends this.
#[allow(clippy::too_many_arguments)]
fn trim<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, node: &mut [u8], depth: usize, keep: u64, budget: &mut usize,
    batch: &mut TailBatch,
) -> Result<bool, BlockError> {
    let mut changed = false;
    while let number @ 1.. = entries(node) {
        // A node counts before what is in it, so it can always go with its last block.
        if *budget < 1 + usize::from(depth != 0) {
            batch.complete = false;
            break;
        }
        if depth == 0 {
            let extent = Extent::read(node, number, superblock)?;
            let kept = keep.saturating_sub(extent.logical.into()).min(extent.count.into()) as u32;
            let taken = (extent.count - kept).min((*budget).min(u32::MAX as usize) as u32);
            if taken == 0 {
                break;
            }
            let (left, tail) = extent.split(extent.count - taken);
            batch.blocks.extend((tail.start..tail.start + tail.count).rev());
            *budget -= taken as usize;
            changed = true;
            if left.count == 0 { close(node, number) } else { left.write(node, number) }
            continue;
        }
        let block = child(node, number, superblock)?;
        let mut below = Vec::new();
        below.try_reserve_exact(superblock.block_size()).map_err(|_| BlockError::OutOfMemory)?;
        below.resize(superblock.block_size(), 0);
        read_node(device, inode, superblock, block, depth - 1, &mut below)?;
        *budget -= 1;
        let is_other = trim(device, inode, superblock, &mut below, depth - 1, keep, budget, batch)?;
        if entries(&below) == 0 {
            batch.blocks.push(block);
            close(node, number);
            changed = true;
            continue;
        }
        *budget += 1;
        if is_other {
            finish(inode, superblock, &mut below);
            let mut words = Vec::new();
            words.try_reserve_exact(below.len() / 4).map_err(|_| BlockError::OutOfMemory)?;
            words.extend(below.chunks_exact(4).map(|bytes| long(bytes, 0)));
            batch.edits.push((block, words));
        }
        // What is left of it is kept, or there is no budget for more.
        break;
    }
    Ok(changed)
}

/// The nodes on the way to block `logical`, from the root down.
pub(super) fn way<B: BlockDevice + ?Sized>(
    device: &B, inode: &Ext2Inode, superblock: &Ext2Superblock, logical: u32,
) -> Result<[u32; DEEPEST], BlockError> {
    let path = descend(device, inode, superblock, logical, &mut [0; 4096])?;
    let mut nodes = [0; DEEPEST];
    nodes.copy_from_slice(&path.blocks[1..]);
    Ok(nodes)
}
