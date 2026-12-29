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

/// How many bytes `ranges`, each a start and an end, cover together: a page
/// that two of them share is mapped once and counts once. They ascend by start,
/// as the ELF specification has a program's loadable segments do; one that does
/// not counts whole.
pub(crate) fn covered(ranges: impl Iterator<Item = (u64, u64)>) -> u64 {
    let (mut bytes, mut last, mut done) = (0, 0, 0);
    for (start, end) in ranges {
        if start < last {
            done = 0;
        }
        bytes += end.saturating_sub(start.max(done));
        (last, done) = (start, end.max(done));
    }
    bytes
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
