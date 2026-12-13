//! A cold BreenFS image as a mount reads it (DEV-357(3d)): the newest
//! checkpoint with its journal's committed entries replayed onto it in memory
//! by the kernel's own replay (journal_apply::replay, as a read-only mount
//! replays them), so the cold readback and the kernel's next mount read the
//! same records. The replay writes into a MemoryOverlay, not the image.
//! The includer's `deps` module names the BreenFS sources, so the
//! breenfs-extract binary and the host tests share this file.
use super::deps::{journal_apply, recover, Arc, BlockDevice, Superblock};

/// The device to read through and the superblock to read: the checkpoint
/// itself when its journal has no committed entry.
pub struct Readback {
    pub device: Arc<dyn BlockDevice>,
    pub superblock: Superblock,
}

pub fn readback(device: Arc<dyn BlockDevice>) -> Result<Readback, String> {
    let chosen = recover::recover(device.as_ref(), false).map_err(|error| format!("recover: {error:?}"))?;
    let overlay = Arc::new(journal_apply::MemoryOverlay::new(device.clone()));
    let (replayed, done) = journal_apply::replay(overlay.as_ref(), chosen.clone())
        .map_err(|error| format!("journal replay: {error:?}"))?;
    if done.entries == 0 {
        return Ok(Readback { device, superblock: chosen });
    }
    Ok(Readback { device: overlay, superblock: replayed })
}
