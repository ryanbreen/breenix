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

/// `f_bavail` with no grant outstanding: what two commits bring back counts,
/// and FREE blocks that hold no unit do not.
pub fn single_root_bavail(image: Vec<u8>) -> u64 {
    let device = Image(image);
    let (free, _, units, hold) = space(&device);
    let sb = recover::recover(&device, false).unwrap();
    let pending: u64 = recover::space_items(&DeviceStore(&device), &sb).unwrap().into_iter()
        .filter(|(key, _)| key.item_type == format::PENDING)
        .map(|(_, bytes)| Pending::decode(&bytes).unwrap().length)
        .sum();
    (free + pending).saturating_sub(4 * hold).saturating_sub(free - 4 * units)
}
