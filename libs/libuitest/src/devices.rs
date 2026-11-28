//! Session input state and the shared /dev/uinput backend.
use std::collections::BTreeSet;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawInput { pub kind: u16, pub code: u16, pub value: i32 }
impl RawInput {
    pub fn validate(self) -> Result<(), String> {
        let valid = match self.kind {
            1 => ((1..=255).contains(&self.code) || (272..=274).contains(&self.code)) && matches!(self.value, 0 | 1),
            2 => matches!(self.code, 0 | 1 | 6 | 8),
            _ => false,
        };
        if valid { Ok(()) } else { Err("invalid raw session input".into()) }
    }
}

/// A write updates held state only after the backend accepted the complete batch.
#[derive(Default)]
pub struct InputState { owner: Option<u64>, held: BTreeSet<u16> }
impl InputState {
    pub fn pause(&mut self) { self.owner = None; }
    pub fn owner(&self) -> Option<u64> { self.owner }
    pub fn regrab(&mut self, owner: u64, grab: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
        self.pause();
        if owner <= 1 { return Err("invalid input owner".into()); }
        grab()?;
        self.owner = Some(owner);
        Ok(())
    }
    pub fn send(&mut self, event: RawInput, observed: Option<u64>, write: impl FnOnce(RawInput) -> Result<(), String>) -> Result<bool, String> {
        event.validate()?;
        if self.owner.is_none() || self.owner != observed { self.pause(); return Ok(false); }
        write(event)?;
        if event.kind == 1 {
            if event.value == 1 { self.held.insert(event.code); } else { self.held.remove(&event.code); }
        }
        Ok(true)
    }
    /// Continue past a failed release, retaining that edge for an explicit retry.
    pub fn release_all(&mut self, mut write: impl FnMut(RawInput) -> Result<(), String>) -> Result<(), String> {
        self.pause();
        let mut error = None;
        for code in self.held.iter().copied().collect::<Vec<_>>() {
            match write(RawInput { kind: 1, code, value: 0 }) {
                Ok(()) => { self.held.remove(&code); }
                Err(e) => if error.is_none() { error = Some(e); },
            }
        }
        error.map_or(Ok(()), Err)
    }
}

#[cfg(all(target_os = "breenix", feature = "suite-artifacts"))]
#[path = "devices_runtime.rs"]
pub(crate) mod runtime;
