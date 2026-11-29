//! A PRESENT result belongs to its waiting caller, independently of queue depth.
use alloc::collections::TryReserveError;
use super::rows::Rows;

pub struct Answers(Rows<u32, Option<u32>>);
impl Answers {
    pub const fn new() -> Self { Self(Rows::new()) }
    pub fn try_reserve(&mut self) -> Result<(), TryReserveError> { self.0.try_reserve(1) }
    pub fn register(&mut self, fence: u32) { self.0.insert_reserved(fence, None); }
    pub fn complete(&mut self, fence: u32, answer: u32) {
        // Interrupted or faulted callers unregister, so late completion has no registered destination.
        if let Some(slot) = self.0.get_mut(&fence) { *slot = Some(answer); }
    }
    /// Leave a pending answer registered while GET acceptance is awaited.
    #[cfg(any(target_arch = "x86_64", test))]
    pub fn take_ready(&mut self, fence: u32) -> Option<u32> {
        self.0.get(&fence).copied().flatten()?;
        self.take(fence)
    }
    pub fn take(&mut self, fence: u32) -> Option<u32> { self.0.remove(&fence).flatten() }
}
