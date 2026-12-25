extern crate alloc;

#[allow(dead_code)]
#[path = "../../../kernel/src/memory/fault_ahead.rs"]
mod fault_ahead;
#[allow(dead_code, unused_imports)]
#[path = "../../../kernel/src/memory/vma.rs"]
mod vma;
#[path = "../../../kernel/src/memory/vma_index.rs"]
mod vma_index;

mod file_map {
    #[derive(Debug)]
    pub struct Binding;
}

mod fs {
    pub mod vfs {
        pub mod held_names {
            /// These cases map no file.
            #[derive(Debug)]
            pub struct HeldName;
        }
    }
}

mod ipc {
    pub mod shmem {
        #[derive(Clone, Debug)]
        pub struct ShmMapping;

        impl ShmMapping {
            pub fn replacement(&mut self) -> Self {
                self.clone()
            }
        }
    }
}

mod memory {
    pub(crate) use super::vma;

    #[cfg(not(target_arch = "x86_64"))]
    pub mod arch_stub {
        pub use x86_64::VirtAddr;
    }

    #[allow(dead_code)]
    pub mod layout {
        pub const MMAP_REGION_START: u64 = 0x10_0000;
        pub const MMAP_REGION_END: u64 = 0x1000_0000;
        pub const USER_STACK_REGION_END: u64 = 1 << 47;
    }
}
