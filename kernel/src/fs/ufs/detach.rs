//! UFS detach, after pathname resolution and the native-filesystem dispatch.
use super::*;

pub(super) fn validate_flags(flags: u64) -> Result<(), u64> {
    // MNT_FORCE and MNT_DETACH explicitly invalidate held handles.
    if flags & !3 != 0 {
        return Err(EINVAL as u64);
    }
    Ok(())
}

pub(super) fn mounted(target: crate::fs::namei::Target, flags: u64) -> Result<(), u64> {
    let mount = {
        let mut mounts = MOUNTS.lock();
        let index = mounts
            .iter()
            .position(|m| matches!(target, crate::fs::namei::Target::User { mount, node: ufs_abi::payload::ROOT, .. } if mount == m.id))
            .ok_or(EINVAL as u64)?;
        let mut state = mounts[index].state.lock();
        if flags == 0 && !state.dead && state.open_files != 0 {
            return Err(EBUSY as u64);
        }
        crate::fs::vfs::mount::unmount(mounts[index].id as usize, flags != 0 || state.dead)
            .map_err(|e| e.0 as u64)?;
        // Detach invalidates existing handles as well as pathname access.
        // FileLease keeps their mount storage alive until the final close.
        state.detached = true;
        state.disconnect();
        drop(state);
        mounts.remove(index)
    };
    mount.wake();
    Ok(())
}
