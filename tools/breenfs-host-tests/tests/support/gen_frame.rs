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
    }
}
