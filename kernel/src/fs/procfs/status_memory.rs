use core::fmt;

pub(super) fn vm_pte(table_frames: usize) -> impl fmt::Display {
    struct VmPte(usize);

    impl fmt::Display for VmPte {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            writeln!(f, "VmPTE:\t{} kB", self.0 * 4)
        }
    }

    VmPte(table_frames)
}

/// proc_pid_status(5): "Swapped-out virtual memory size by anonymous private
/// pages".
pub(super) fn vm_swap(pages: u64) -> impl fmt::Display {
    struct VmSwap(u64);

    impl fmt::Display for VmSwap {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            writeln!(f, "VmSwap:\t{} kB", self.0 * 4)
        }
    }

    VmSwap(pages)
}
