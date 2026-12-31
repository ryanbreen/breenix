//! What new data can have on a one-ROOT BreenFS image, read from the image's
//! own FREE index, PENDING ranges, and geometry, independently of a mount
//! (DEV-225(4e), DEV-240(2), docs/fs/breenfs-design.md 2.8).
use crate::{
    block::{BlockDevice, BlockError},
    breenfs::{commit::DeviceStore, format::{self, Pending, BLOCK_SIZE}, ops::Files, recover, reserve},
};

struct Image(Vec<u8>);

impl BlockDevice for Image {
    fn read_block(&self, block: u64, buf: &mut [u8]) -> Result<(), BlockError> {
        let start = usize::try_from(block).ok().and_then(|b| b.checked_mul(BLOCK_SIZE)).ok_or(BlockError::OutOfBounds)?;
        buf.copy_from_slice(self.0.get(start..start + BLOCK_SIZE).ok_or(BlockError::OutOfBounds)?);
        Ok(())
    }
    fn write_block(&self, _: u64, _: &[u8]) -> Result<(), BlockError> {
        panic!("the allowance check only reads the image")
    }
    fn flush(&self) -> Result<(), BlockError> {
        panic!("the allowance check only reads the image")
    }
    fn block_size(&self) -> usize {
        BLOCK_SIZE
    }
    fn num_blocks(&self) -> u64 {
        (self.0.len() / BLOCK_SIZE) as u64
    }
}

/// FREE of the newest valid generation of `image`, G, the FREE units, and the
/// room kept back as a hold in units, max(G/4, 2R), where R is that of both
/// trees with a level below the root once SPACE has one.
fn space(device: &Image) -> (u64, u64, u64, u64) {
    let sb = recover::recover(device, false).unwrap();
    let files = Files::new(DeviceStore(device), &sb, 1, false).unwrap();
    let (fs, space) = (u64::from(files.root_pointer().level), u64::from(sb.space_root.level));
    let floor = reserve::single_root_floor(fs.max(space.min(1)), space).unwrap();
    (sb.free_blocks, sb.global_reserve, files.free_capacity().1, (sb.global_reserve / 4).max(2 * floor.units))
}

/// The largest grant for new data at once, with `outstanding` blocks granted.
pub fn single_root_available(image: Vec<u8>, outstanding: u64) -> u64 {
    let (free, reserve, units, hold) = space(&Image(image));
    let unit_blocks = units.saturating_sub(hold).saturating_mul(4).saturating_sub(outstanding);
    free.saturating_sub(reserve).saturating_sub(outstanding).min(unit_blocks)
}

/// The blocks that the next small change reserves beside its data (2.8): in
/// both trees, for the first bytes of an empty file or for a new name.
pub fn small_change(image: Vec<u8>) -> u64 {
    let device = Image(image);
    let sb = recover::recover(&device, false).unwrap();
    let files = Files::new(DeviceStore(&device), &sb, 1, false).unwrap();
    let height = u64::from(files.root_pointer().level);
    let (space_height, space_nodes) = files.space_geometry();
    let (bytes, name) = (6 * height + 10, 10 * height + 3);
    4 * (bytes.max(name) + 2 * space_nodes + space_height)
}

/// The PENDING blocks of `image`, and those of them that are not offered (2.8): what
/// is left of each range beside its whole nodes, and what the two commits which bring
/// them back take for their own copies of SPACE.
pub fn pending(image: Vec<u8>) -> (u64, u64) {
    let device = Image(image);
    let sb = recover::recover(&device, false).unwrap();
    let (height, nodes) = Files::new(DeviceStore(&device), &sb, 1, false).unwrap().space_geometry();
    let ranges: Vec<u64> = recover::space_items(&DeviceStore(&device), &sb).unwrap().into_iter()
        .filter(|(key, _)| key.item_type == format::PENDING)
        .map(|(_, bytes)| Pending::decode(&bytes).unwrap().length)
        .collect();
    let changes = 4 * ranges.len() as u64 + 2 * 4;
    let copies = (changes * (height + 1)).min(2 * (2 * nodes + height));
    let blocks: u64 = ranges.iter().sum();
    let in_nodes: u64 = ranges.iter().map(|length| length / 4 * 4).sum();
    (blocks, blocks - in_nodes + in_nodes.min(4 * copies))
}

/// `f_bavail` with no grant outstanding.
pub fn single_root_bavail(image: Vec<u8>) -> u64 {
    let taken = pending(image.clone()).1;
    single_root_room(image.clone()).saturating_sub(small_change(image) + taken)
}

/// The room for data and what it needs beside it: what two commits bring back
/// counts, and FREE blocks that hold no unit do not.
pub fn single_root_room(image: Vec<u8>) -> u64 {
    let pending = pending(image.clone()).0;
    let (free, _, units, hold) = space(&Image(image));
    (free + pending).saturating_sub(4 * hold).saturating_sub(free - 4 * units)
}
