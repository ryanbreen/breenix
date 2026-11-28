//! The stage's version-2 readback and the boundary-notice verdict.
use crate::{
    gpu::{self, abi::record},
    window::{self as win, abi},
};
use abi::Plain;

/// What the stage reads from one scanout observation: core record version 2 (contract
/// section 20.1).
#[derive(Clone, Copy)]
pub(super) struct Seen {
    pub(super) backend: u32,
    pub(super) flags: u32,
    pub(super) boundary: u32,
    pub(super) width: usize,
    pub(super) height: usize,
    pub(super) present_fence: u64,
}
fn word(rec: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([rec[at], rec[at + 1], rec[at + 2], rec[at + 3]])
}
fn quad(rec: &[u8], at: usize) -> u64 {
    u64::from(word(rec, at)) | u64::from(word(rec, at + 4)) << 32
}
/// The display's current mode, which sizes the stage's screen buffers (ruling B8).
pub(super) fn mode() -> Result<gpu::abi::Mode, String> {
    gpu::current_mode().map_err(|r| std::format!("stage CURRENT_MODE: errno {}", -r))
}
/// Observe the whole scanout into `pixels` by the 48-byte SCANOUT_READBACK.
pub(super) fn observe(pixels: &mut Vec<u8>) -> Result<Seen, String> {
    let m = mode()?;
    pixels.resize(m.width as usize * m.height as usize * 4, 0);
    let mut rec = [0u8; record::SIZE];
    let mut rb = abi::Readback::ZERO;
    rb.dst = pixels.as_mut_ptr() as u64;
    rb.dst_len = pixels.len() as u64;
    rb.record = rec.as_mut_ptr() as u64;
    rb.record_len = rec.len() as u32;
    if let Err(e) = win::readback(&mut rb) {
        return Err(std::format!("stage readback: {e}, reason {}", rb.reason));
    }
    let (width, height) = (
        word(&rec, record::WIDTH) as usize,
        word(&rec, record::HEIGHT) as usize,
    );
    if word(&rec, record::VERSION_OFF) != record::VERSION
        || word(&rec, record::SIZE_OFF) as usize != record::SIZE
        || quad(&rec, record::TARGET) != 0
        || word(&rec, record::FLAGS) & 1 == 0
        || word(&rec, record::UNWRITTEN) != 0
        || (width, height) != (m.width as usize, m.height as usize)
    {
        return Err(String::from(
            "stage readback: not a version 2 record of the whole scanout",
        ));
    }
    Ok(Seen {
        backend: word(&rec, record::BACKEND),
        flags: word(&rec, record::FLAGS),
        boundary: word(&rec, record::BOUNDARY),
        width,
        height,
        present_fence: quad(&rec, record::PRESENT_FENCE),
    })
}
impl Seen {
    pub(super) fn check_boundary(&self) -> Result<(), String> {
        // Sections 20.2 and 23.8 define these version-2 backend rows.
        match (self.backend, self.flags, self.boundary) {
            (4 | 5, 1 | 3, 4) | (6, 1 | 3, 5) => Ok(()),
            _ => Err("invalid observation boundary combination".into()),
        }
    }
}
