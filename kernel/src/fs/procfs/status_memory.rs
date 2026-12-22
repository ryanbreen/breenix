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
