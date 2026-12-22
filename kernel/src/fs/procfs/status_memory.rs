use core::fmt;

pub(super) fn vm_pte(table_frames: usize) -> impl fmt::Display {
    struct VmPte(usize);

    impl fmt::Display for VmPte {
        fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            writeln!(f, "VmPTE:\t{} kB", self.0 * 4)?;
            // proc(5): memory in hugetlb mappings. There is no huge-page
            // pool, so no process has any (K70).
            writeln!(f, "HugetlbPages:\t0 kB")
        }
    }

    VmPte(table_frames)
}
