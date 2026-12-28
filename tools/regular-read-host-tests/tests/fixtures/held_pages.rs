// `memory::user_source` over the test's own memory, whose pages are always there.
use super::address_space::AddressSpace;
use crate::fs::vfs::VNode;

/// What the kernel's holds on a machine of 32 MiB.
pub fn most_held() -> usize { 8 << 20 }

pub struct HeldPages(Vec<&'static [u8]>);

impl HeldPages {
    pub fn new(buffers: usize) -> Result<Self, u64> { Ok(Self(Vec::with_capacity(buffers))) }

    pub fn len(&self) -> usize { self.0.iter().map(|piece| piece.len()).sum() }

    pub fn hold(&mut self, _: &AddressSpace, _: &VNode, address: u64, len: usize) -> Result<(), u64> {
        // The test keeps the buffers it passes until the call returns.
        self.0.push(unsafe { std::slice::from_raw_parts(address as *const u8, len) });
        Ok(())
    }
}

impl crate::fs::vfs::WriteSource for HeldPages {
    fn copy_to(&self, at: usize, out: &mut [u8]) {
        let bytes = self.0.iter().flat_map(|piece| piece.iter()).skip(at);
        out.iter_mut().zip(bytes).for_each(|(out, byte)| *out = *byte);
    }
}
