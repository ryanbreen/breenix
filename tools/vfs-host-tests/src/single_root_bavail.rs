//! The D10-1R ordinary allowance of a one-ROOT BreenFS image, read from the
//! image's own FREE index and geometry, independently of a mount
//! (DEV-225(4e), DEV-240(2)).
use crate::{
    block::{BlockDevice, BlockError},
    breenfs::{commit::DeviceStore, format::BLOCK_SIZE, ops::Files, recover},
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

/// The ordinary block bound and unit hold for the newest valid
/// generation of `image`, with `outstanding` blocks granted (`s`).
pub fn single_root_available(image: Vec<u8>, outstanding: u64) -> u64 {
    let device = Image(image);
    let sb = recover::recover(&device, false).unwrap();
    let files = Files::new(DeviceStore(&device), &sb, 1, false).unwrap();
    let (_, units) = files.free_capacity();
    let floor = files.single_root_floor().unwrap();
    // DEV-250(2a): main's formula and one unit guard at H = max(G/4, R).
    let hold = (sb.global_reserve / 4).max(floor.units);
    let unit_blocks = units.saturating_sub(hold).saturating_mul(4).saturating_sub(outstanding);
    sb.free_blocks.saturating_sub(sb.global_reserve).saturating_sub(outstanding).min(unit_blocks)
}
