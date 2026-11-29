//! The two DMA buffers whose ownership follows a command buffer to retirement.
use super::DmaBox;

pub(super) fn allocate(bytes: usize, header_bytes: usize) -> Option<(DmaBox, DmaBox)> {
    let payload = DmaBox::new(bytes);
    let header = DmaBox::new(header_bytes);
    Some((header, payload))
}
