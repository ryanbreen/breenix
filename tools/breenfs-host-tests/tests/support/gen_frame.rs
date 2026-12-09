//! A heap page standing for the kernel's `file_map::GenFrame` (E3-8), for
//! the test crates that compile `dirty.rs` without the page cache.
pub mod file_map {
    use crate::fs::errno::Errno;

    pub struct GenFrame(Box<[u8; 4096]>);

    impl GenFrame {
        pub fn zeroed() -> Result<Self, Errno> {
            Ok(Self(Box::new([0; 4096])))
        }
        pub fn bytes(&self) -> &[u8] {
            &self.0[..]
        }
        pub fn bytes_mut(&mut self) -> &mut [u8] {
            &mut self.0[..]
        }
        pub fn copy_to_uninit<'o>(&self, out: &'o mut [core::mem::MaybeUninit<u8>]) -> &'o mut [u8] {
            let length = out.len().min(self.0.len());
            for (slot, &byte) in out[..length].iter_mut().zip(self.0.iter()) {
                slot.write(byte);
            }
            // SAFETY: the loop above initialized the first `length` bytes.
            unsafe { core::slice::from_raw_parts_mut(out.as_mut_ptr().cast::<u8>(), length) }
        }
    }
}
