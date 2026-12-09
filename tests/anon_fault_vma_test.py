"""Count VMA probes in the kernel's private anonymous first-touch lookup."""

from pathlib import Path
import subprocess
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[1]

FIXTURE = """
use std::cell::Cell;
use std::cmp::Ordering;

const PAGE: u64 = 4096;

thread_local! { static PROBES: Cell<usize> = const { Cell::new(0) }; }

fn probe() {
    PROBES.with(|count| count.set(count.get() + 1));
}

mod memory {
    pub mod vma {
        use super::super::{probe, Ordering, PAGE};

        #[derive(Clone, Copy, PartialEq, Eq)]
        pub struct VirtAddr(u64);

        impl VirtAddr {
            pub fn new(value: u64) -> Self { Self(value) }
            pub fn as_u64(self) -> u64 {
                probe();
                self.0
            }
        }

        impl Ord for VirtAddr {
            fn cmp(&self, other: &Self) -> Ordering {
                self.as_u64().cmp(&other.0)
            }
        }

        impl PartialOrd for VirtAddr {
            fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
                Some(self.cmp(other))
            }
        }

        #[derive(PartialEq, Eq)]
        pub struct Page(VirtAddr);

        impl Page {
            pub fn containing_address(addr: VirtAddr) -> Self {
                Self(VirtAddr::new(addr.0 & !(PAGE - 1)))
            }
        }

        pub struct Reservation(pub u64);

        impl PartialEq<u64> for Reservation {
            fn eq(&self, other: &u64) -> bool {
                probe();
                self.0 == *other
            }
        }

        #[derive(Clone, Copy)]
        pub struct MmapFlags(pub u8);

        impl MmapFlags {
            pub const ANONYMOUS: Self = Self(1);
            pub const PRIVATE: Self = Self(2);

            pub fn contains(self, other: Self) -> bool {
                self.0 & other.0 == other.0
            }
        }

        #[derive(Clone, Copy, Debug, PartialEq, Eq)]
        pub enum Protection { ReadWrite }

        pub struct Vma {
            pub start: VirtAddr,
            pub end: VirtAddr,
            pub reservation: Reservation,
            pub prot: Protection,
            pub flags: MmapFlags,
        }

        impl Vma {
            pub fn contains(&self, addr: VirtAddr) -> bool {
                self.start <= addr && addr < self.end
            }
        }
    }

    pub mod process_memory {
        use super::vma::Page;

        pub struct ProcessPageTable(pub Option<Page>);

        impl ProcessPageTable {
            pub fn leaf_under_mapping_lock(&self, page: Page) -> Option<()> {
                (self.0 == Some(page)).then_some(())
            }
        }
    }

    mod anon_map {
        use super::process_memory::ProcessPageTable;
        use super::vma::{MmapFlags, Page, Protection, Reservation, VirtAddr, Vma};
        use crate::{PAGE, PROBES};

        // Model the index's point lookup over disjoint VMAs in descending order.
        struct VmaIndex(Vec<Vma>);

        impl VmaIndex {
            fn find(&self, address: u64) -> Option<&Vma> {
                let index = self.0.partition_point(|vma| vma.start.as_u64() > address);
                self.0.get(index).filter(|vma| vma.contains(VirtAddr::new(address)))
            }
        }

        struct Mapping {
            vmas: VmaIndex,
        }

        fn lookup_vma(mapping: &Mapping, address: u64) -> Option<&Vma> {
            FAULT_LOOKUP
            Some(vma)
        }

        FAULT_HELPERS

        fn lookup_probes(count: u64) -> [usize; 3] {
            let vmas = (0..count).rev().map(|index| {
                let start = (index * 2 + 1) * PAGE;
                Vma {
                    start: VirtAddr::new(start),
                    end: VirtAddr::new(start + PAGE),
                    reservation: Reservation(0),
                    prot: Protection::ReadWrite,
                    flags: MmapFlags(MmapFlags::ANONYMOUS.0 | MmapFlags::PRIVATE.0),
                }
            }).collect();
            let mut mapping = Mapping { vmas: VmaIndex(vmas) };
            let table = ProcessPageTable(None);

            PROBES.with(|probes| probes.set(0));
            let vma = lookup_vma(&mapping, PAGE).unwrap();
            let lookup = PROBES.with(|probes| probes.replace(0));
            assert!(!reserved_and_absent(&table, Some(vma), PAGE));
            let reservation = PROBES.with(|probes| probes.replace(0));
            assert_eq!(anonymous_protection(vma), Some(Protection::ReadWrite));
            let protection = PROBES.with(|probes| probes.get());

            assert!(lookup_vma(&mapping, PAGE * 2).is_none());
            mapping.vmas.0.last_mut().unwrap().reservation = Reservation(1);
            let vma = lookup_vma(&mapping, PAGE);
            assert!(reserved_and_absent(&table, vma, PAGE));
            let present = ProcessPageTable(Some(Page::containing_address(VirtAddr::new(PAGE))));
            assert!(!reserved_and_absent(&present, vma, PAGE));
            [lookup, reservation, protection]
        }

        #[test]
        fn a_private_first_touch_does_not_scan_unrelated_mappings() {
            let small = lookup_probes(64);
            let large = lookup_probes(4096);
            let probes = format!(
                "lookup, reservation and protection probes with 64 VMAs: {small:?}; with 4096: {large:?}",
            );
            assert!(
                large.iter().zip(small).all(|(&large, small)| large <= small + 32),
                "unrelated VMA scan: {probes}",
            );
            println!("{probes}");
        }
    }
}
"""


class AnonymousFaultVmas(unittest.TestCase):
    def run_fixture(self, *, full_scan=False):
        source = (ROOT / "kernel/src/memory/anon_map.rs").read_text()
        # Keep the fault handler's VMA selection while omitting later fault handling.
        handler = source.index("pub(crate) fn handle_fault(")
        body = ") -> FaultOutcome {\n"
        lookup_start = source.index(body, handler) + len(body)
        lookup_end = source.index("    let one =", lookup_start)
        lookup = source[lookup_start:lookup_end].replace("FaultOutcome::NotFile", "None")
        if full_scan:
            # The faulting VMA is last, so a linear lookup visits every VMA.
            lookup = (
                "let _ = mapping.vmas.0.iter().find(|vma| vma.contains(VirtAddr::new(address)));\n"
                + lookup
            )

        start = source.index("pub(crate) fn reserved_and_absent(")
        end = source.index("pub(crate) use crate::ipc::shmem::resolve_page", start)
        with tempfile.TemporaryDirectory(prefix="breenix-anon-fault-") as directory:
            fixture = Path(directory) / "anon_fault.rs"
            binary = fixture.with_suffix("")
            fixture.write_text(
                FIXTURE.replace("FAULT_LOOKUP", lookup).replace("FAULT_HELPERS", source[start:end])
            )
            subprocess.run(
                ["rustc", "--edition=2021", "-Dwarnings", "--test", str(fixture), "-o", str(binary)],
                check=True,
                timeout=30,
            )
            return subprocess.run(
                [binary, "--test-threads=1", "--nocapture"],
                capture_output=True,
                text=True,
                timeout=10,
            )

    def test_first_touch_lookup_cost(self):
        result = self.run_fixture()
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        print(result.stdout.strip())

    def test_first_touch_rejects_full_scan(self):
        result = self.run_fixture(full_scan=True)
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        diagnostic = "unrelated VMA scan: lookup, reservation and protection probes"
        self.assertIn(diagnostic, result.stderr)
        print("Rejected planted scan:", result.stderr.split("unrelated VMA scan: ", 1)[1].splitlines()[0])


if __name__ == "__main__":
    unittest.main()
