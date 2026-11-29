//! The two DMA buffers whose ownership follows a command buffer to retirement.
use super::DmaBox;

pub(super) fn allocate(bytes: usize, header_bytes: usize) -> Option<(DmaBox, DmaBox)> {
    let payload = DmaBox::try_new(bytes)?;
    let header = DmaBox::try_new(header_bytes)?;
    Some((header, payload))
}
