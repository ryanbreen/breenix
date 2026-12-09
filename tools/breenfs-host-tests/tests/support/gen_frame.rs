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
        pub fn copy_to(&self, out: &mut [u8]) {
            let length = out.len();
            out.copy_from_slice(&self.0[..length]);
        }
        pub fn copy_to_uninit(&self, out: &mut [core::mem::MaybeUninit<u8>]) {
            for (slot, &byte) in out.iter_mut().zip(self.0.iter()) {
                slot.write(byte);
            }
        }
    }
}
