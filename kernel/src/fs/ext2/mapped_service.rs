//! The writeback service's mapped-data pass, split out so host checks can
//! build it against the real service loop in `writeback.rs`.

use super::*;

/// Select bounded pinned identities, then leave the namespace for data I/O.
pub(super) fn service_mapped_writeback(slot: &'static MountSlot) -> Result<bool, &'static str> {
    let handles = {
        let guard = fs_write_raw(slot)?;
        match guard.as_ref() {
            Some(fs) => fs.mapped_writeback_handles()?,
            None => return Ok(false),
        }
    };
    let mut budget = crate::memory::file_map::EVICT_BUDGET;
    let mut more = false;
    for handle in &handles {
        more |= handle.object.map.service_writeback(handle, &mut budget)?;
    }
    Ok(more)
}
