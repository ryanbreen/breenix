//! Text-console SET_MODE policy (docs/console/contract.md §1.5).
use gpu_abi::{
    errno::{EINVAL, EPERM},
    Mode,
};

pub fn select(modes: &[Mode], index: u32, root: bool, console: bool) -> Result<Mode, i64> {
    if !root || !console {
        return Err(EPERM);
    }
    modes.get(index as usize).copied().ok_or(EINVAL)
}
